//! 私有读共用的 FROM 链、卖家筛选、Admin 运营说明与碰撞读取，以及本人原命令与匿名登记回执。

use auction_application::consignment::{
    AnonymousRegistrationReceipt, ConsignmentError, ConsignmentFuture, ListingAuctionConflict,
    OwnedListingCommandReceipt, OwnedListingDecision, OwnedListingRead, StoredListingDecision,
};
use auction_domain::consignment::ListingReason;
use auction_domain::{CommandId, LotId, UserId};
use auction_time::Timestamp;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::consignment::eligibility::predicates::listing_sql;
use crate::database::consignment::reads::commands;
use crate::database::consignment::reads::projection::{
    EQUIPMENT_JOIN, PRIVATE_COLUMNS, WORK_JOIN, private,
};
use crate::database::consignment::reads::{snapshot, storage_error};

pub(super) const ADMIN_COLUMNS: &str =
    ", l.seller_user_id, COALESCE(l.seller_game_name, s.username) AS seller_name,
    a.metadata->>'admin_delist_reason' AS admin_delist_reason";

// 只从实际终结事件指向的成功审计读取说明。拒绝审计与其他挂单不能覆盖它。
pub(super) const ADMIN_JOIN: &str = " LEFT JOIN LATERAL (
    SELECT a.metadata FROM public.audit_records a
    JOIN public.consignment_events e ON a.metadata->>'command_id' = e.command_id::text
    WHERE l.reason_code = 'admin_delisted' AND e.listing_id = l.id
        AND e.state_version = l.state_version AND e.reason_code = 'admin_delisted'
        AND a.entity_id = l.id::text AND a.entity_type = 'consignment_listing'
        AND a.actor_type = 'admin' AND a.action = 'consignment.admin_delist' AND a.result = 'success'
    ORDER BY a.occurred_at DESC, a.id DESC LIMIT 1
) a ON true";
const MAX_CONFLICTS: usize = 50;

/// 免登录登记回执的旧 DTO 能表达的存储态；其余新态只由 v2 读模型返回。
const V1_STATES: [&str; 6] =
    ["resolving", "displayed", "awaiting_deposit", "rejected", "expired", "closed"];

/// 领域有、旧 DTO 原因闭集没有的终态原因，由两个闭集相减得出，不手写名字。
/// 单元测试比对旧 DTO 的闭集；任一侧新增原因时测试失败。
/// 这三种只从代管态（sale_pending、withdrawal_pending、available/held_off_market）关闭，
/// 免登录挂单只能是非寄售、到不了代管态，隐藏它们对免登录回执只是失败关闭的兜底。
const V1_INEXPRESSIBLE_REASONS: [ListingReason; 3] =
    [ListingReason::Sold, ListingReason::WithdrawnDelivered, ListingReason::LossConfirmed];

/// 免登录登记回执的可表达性谓词：回执沿用旧 DTO 的状态与原因闭集，失败关闭，不让旧解码器遇到新态报错。
/// 判断存储态 `l.state` 在旧状态集合内、有效原因不在被排除集合内，且该挂单从未有过代管 position。
/// 按存储态而非有效态判断与后者等价：强制原因只会把有效态推到 closed/rejected/expired，
/// 这些都在旧集合内；代管态的存储态仍被挡住，因此不会漏放，新增状态默认被隐藏（失败关闭）。
/// 有过 position 的挂单即使以旧原因关闭，实物可能仍在平台代管，回执不能显示成普通“已关闭”。
fn v1_expressible(sql: &mut QueryBuilder<Postgres>) {
    let reasons: Vec<&str> =
        V1_INEXPRESSIBLE_REASONS.iter().map(|reason| reason.as_str()).collect();
    sql.push(" AND l.state = ANY(")
        .push_bind(V1_STATES.to_vec())
        .push(") AND COALESCE(effective.forced_reason, l.reason_code, '') <> ALL(")
        .push_bind(reasons)
        .push(
            ") AND NOT EXISTS (SELECT 1 FROM public.consignment_custody_positions v1_position
                WHERE v1_position.listing_id = l.id)",
        );
}

/// 挂单、卖家、准入与有效原因的共用 FROM 链；可表达性谓词读取有效原因，计数查询也需要这些连接。
pub(super) fn push_listing_from(sql: &mut QueryBuilder<Postgres>, as_of: Timestamp) {
    sql.push(" FROM public.consignment_listings l")
        .push(listing_sql!(eligibility_joins))
        .push(" CROSS JOIN (SELECT ")
        .push_bind(as_of)
        .push("::timestamptz AS at) db_clock CROSS JOIN LATERAL (SELECT ")
        .push(listing_sql!(forced_reason, "db_clock.at"))
        .push(" AS forced_reason) effective");
}

pub(super) fn seller_filter(sql: &mut QueryBuilder<Postgres>, seller: Option<UserId>) {
    if let Some(seller) = seller {
        sql.push(" AND l.seller_user_id = ").push_bind(seller.as_uuid());
    }
}

/// 免登录登记回执附带的挂单当前事实：与 v2 读侧同一 FROM 链，只放行旧 DTO 能表达的挂单。
fn anonymous_listing_query(as_of: Timestamp, listing_id: Uuid) -> QueryBuilder<Postgres> {
    let mut sql = QueryBuilder::new(PRIVATE_COLUMNS);
    push_listing_from(&mut sql, as_of);
    sql.push(EQUIPMENT_JOIN).push(WORK_JOIN).push(" WHERE true");
    v1_expressible(&mut sql);
    sql.push(" AND l.id = ").push_bind(listing_id);
    sql
}

/// v2 Admin 详情的最近拍卖碰撞及是否截断，保证固定排序与上限。
pub(super) async fn read_conflicts(
    tx: &mut sqlx::PgConnection,
    listing_id: Uuid,
) -> Result<(Vec<ListingAuctionConflict>, bool), ConsignmentError> {
    let rows: Vec<(Uuid, Timestamp)> = sqlx::query_as(
        "SELECT lot_id, detected_at FROM public.consignment_listing_auction_conflicts
         WHERE listing_id = $1 ORDER BY detected_at DESC, lot_id DESC LIMIT $2",
    )
    .bind(listing_id)
    .bind(MAX_CONFLICTS as i64 + 1)
    .fetch_all(tx)
    .await
    .map_err(storage_error)?;
    let truncated = rows.len() > MAX_CONFLICTS;
    let conflicts = rows
        .into_iter()
        .take(MAX_CONFLICTS)
        .map(|(lot_id, detected_at)| ListingAuctionConflict {
            lot_id: LotId::from_uuid(lot_id),
            detected_at,
        })
        .collect();
    Ok((conflicts, truncated))
}

/// 匿名登记的原决定；受理时附带挂单当前事实（旧私有视图投影）。
pub(super) async fn anonymous_registration(
    store: &DatabaseStore,
    command_id: CommandId,
) -> Result<Option<AnonymousRegistrationReceipt>, ConsignmentError> {
    let Some(command) = commands::anonymous_command(store, command_id).await? else {
        return Ok(None);
    };
    let OwnedListingDecision::Register(StoredListingDecision::Accepted(registered)) =
        command.decision
    else {
        return Ok(Some(AnonymousRegistrationReceipt { command, listing: None }));
    };
    let (mut tx, as_of) = snapshot(store, false).await?;
    let row = anonymous_listing_query(as_of, registered.listing_id())
        .build()
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage_error)?;
    tx.commit().await.map_err(storage_error)?;
    let paused = store.runtime_switches().external_access_paused();
    let listing = row.as_ref().map(|row| private(row, paused)).transpose()?;
    Ok(Some(AnonymousRegistrationReceipt { command, listing }))
}

impl OwnedListingRead for DatabaseStore {
    fn owned_command(
        &self,
        seller_user_id: UserId,
        command_id: CommandId,
    ) -> ConsignmentFuture<'_, Option<OwnedListingCommandReceipt>> {
        Box::pin(commands::owned_command(self, seller_user_id, command_id))
    }
}

#[cfg(test)]
mod tests {
    use auction_contracts as dto;
    use auction_domain::consignment::ListingReason;
    use serde::Deserialize;
    use serde::de::value::{Error, StrDeserializer};

    use super::{V1_INEXPRESSIBLE_REASONS, V1_STATES};

    fn parses<T: for<'de> Deserialize<'de>>(code: &str) -> bool {
        T::deserialize(StrDeserializer::<Error>::new(code)).is_ok()
    }

    #[test]
    fn inexpressible_reasons_are_domain_minus_v1_dto() {
        let derived: Vec<ListingReason> = ListingReason::ALL
            .into_iter()
            .filter(|reason| !parses::<dto::ListingReason>(reason.as_str()))
            .collect();
        assert_eq!(derived, V1_INEXPRESSIBLE_REASONS);
    }

    #[test]
    fn v1_states_are_the_v1_dto_states() {
        assert!(V1_STATES.iter().all(|state| parses::<dto::ListingState>(state)));
        assert_eq!(V1_STATES.len(), 6);
    }
}
