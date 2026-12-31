//! 挂单锁键预读、版本校验与持久投影。

use std::time::Duration;

use auction_application::consignment::ConsignmentError;
use auction_domain::consignment::{
    FeeBps, HeldOffMarketReason, ListingEquipmentIdentity, ListingPrice, ListingReason,
    ListingSnapshot, ListingState, ListingVersion,
};
use auction_time::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use tokio::time::error::Elapsed;
use tokio::time::timeout;
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::{WriteError, invalid_projection};
use crate::database::consignment::eligibility::predicates::listing_sql;

/// 匿名卖家锁键的 UUIDv5 命名空间；派生值的版本位是 5，不会等于本站账户的 UUIDv4。
const ANONYMOUS_SELLER_LOCK_NAMESPACE: Uuid =
    Uuid::from_u128(0x6f1c_2b7e_94d3_4a51_8c0e_5d2f_a937_1b46);

/// 只由不可变字段组成的锁键。读取结果没有授权、资格或状态含义。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListingLockIdentity {
    /// 卖家会话锁键：账户挂单是本站 UUID，匿名挂单是 [`anonymous_seller_lock_key`]。
    pub(crate) seller_user_id: Uuid,
    /// 匿名挂单的原样自填游戏名；账户挂单为空。
    pub(crate) seller_game_name: Option<String>,
    /// 固定的规范世界与 EID。
    pub(crate) equipment: ListingEquipmentIdentity,
}

impl ListingLockIdentity {
    /// 匿名挂单的锁键与身份。
    pub(crate) fn anonymous(seller_game_name: &str, equipment: ListingEquipmentIdentity) -> Self {
        Self {
            seller_user_id: anonymous_seller_lock_key(seller_game_name),
            seller_game_name: Some(seller_game_name.to_owned()),
            equipment,
        }
    }

    /// 账户挂单的卖家 ID；匿名挂单没有账户。
    pub(crate) fn account_id(&self) -> Option<Uuid> {
        self.seller_game_name.is_none().then_some(self.seller_user_id)
    }

    fn from_row(row: &PgRow) -> Result<Self, WriteError> {
        let equipment = ListingEquipmentIdentity::new(
            row.try_get("world_id")?,
            row.try_get("external_equipment_id")?,
        )
        .map_err(invalid_projection)?;
        // 不变量 6：数据库约束保证二者恰有一个；读到其他组合视为投影损坏。
        match (
            row.try_get::<Option<Uuid>, _>("seller_user_id")?,
            row.try_get::<Option<String>, _>("seller_game_name")?,
        ) {
            (Some(seller_user_id), None) => {
                Ok(Self { seller_user_id, seller_game_name: None, equipment })
            }
            (None, Some(name)) => Ok(Self::anonymous(&name, equipment)),
            _ => Err(WriteError::invariant("consignment_listing_seller")),
        }
    }
}

/// 同名匿名登记的卖家会话锁键，按 Rust `to_lowercase` 折叠大小写。
///
/// 它与 SQL `lower` 在少数 Unicode 字符（如希腊词尾 Σ）上可能不同，只会让本应共用的锁
/// 分成两把，影响锁粒度而不影响正确性：同件重复、按名额度与唯一性仍由装备锁、Serializable
/// 冲突重试与数据库 `lower` 唯一索引裁定。
pub(crate) fn anonymous_seller_lock_key(seller_game_name: &str) -> Uuid {
    Uuid::new_v5(&ANONYMOUS_SELLER_LOCK_NAMESPACE, seller_game_name.to_lowercase().as_bytes())
}

/// 锁内读取的挂单，领域迁移所需数据在 `snapshot`。
#[derive(Debug)]
pub(crate) struct LockedListing {
    pub(crate) listing_id: Uuid,
    /// 不可变卖家及装备锁键。
    pub(crate) identity: ListingLockIdentity,
    /// 用于领域迁移的当前投影。
    pub(crate) snapshot: ListingSnapshot,
    /// 本单所关联的安全装备快照。
    pub(crate) current_snapshot_id: Option<Uuid>,
    /// 当前冻结的服务代次（`registered_epoch`）。
    pub(crate) service_epoch: i64,
    /// 当前冻结的拉黑历史事实数（`registered_blacklist_count`）。
    pub(crate) blacklist_count_at_register: i64,
    /// 数据库持久 `reason_code` 原值（`held_off_market` 同态改备注时沿用）。
    pub(crate) raw_reason_code: Option<String>,
    pub(crate) seller_note: Option<String>,
    pub(crate) allow_offers: bool,
}

impl LockedListing {
    fn from_row(row: PgRow) -> Result<Self, WriteError> {
        let state: &str = row.try_get("state")?;
        let mode: &str = row.try_get("mode")?;
        let reason: Option<&str> = row.try_get("reason_code")?;
        let state = state.parse().map_err(invalid_projection)?;
        // `held_off_market` 的 reason_code 属于独立的 HeldOffMarketReason 闭集；挂单投影
        // 的终态原因只承载 rejected/expired/closed，不能把止售原因误解析为终态原因。
        let terminal_reason = match state {
            ListingState::HeldOffMarket => {
                reason.map(HeldOffMarketReason::parse).transpose()?;
                None
            }
            state if !state.is_active() => reason.map(ListingReason::parse).transpose()?,
            _ if reason.is_some() => {
                return Err(WriteError::invariant("consignment_listing_reason"));
            }
            _ => None,
        };
        let raw_reason_code = reason.map(ToOwned::to_owned);
        Ok(Self {
            listing_id: row.try_get("id")?,
            identity: ListingLockIdentity::from_row(&row)?,
            snapshot: ListingSnapshot {
                mode: mode.parse().map_err(invalid_projection)?,
                state,
                state_version: ListingVersion::new(
                    row.try_get::<i64, _>("state_version")?.cast_unsigned(),
                )
                .map_err(invalid_projection)?,
                price: ListingPrice::new(row.try_get("price")?).map_err(invalid_projection)?,
                expires_at: row.try_get("expires_at")?,
                reason: terminal_reason,
            },
            current_snapshot_id: row.try_get("current_snapshot_id")?,
            service_epoch: row.try_get("service_epoch")?,
            blacklist_count_at_register: row.try_get("blacklist_count_at_register")?,
            raw_reason_code,
            seller_note: row.try_get("seller_note")?,
            allow_offers: row.try_get("allow_offers")?,
        })
    }
}

/// 在取会话锁前预读锁键。即使目标不存在，调用方也须拿命令锁并完成仲裁；
/// 但挂单目标不存在时的确定拒绝不入账（回执外键无法引用它）。
pub(crate) async fn pre_read_listing_identity(
    store: &DatabaseStore,
    listing_id: Uuid,
) -> Result<Option<ListingLockIdentity>, WriteError> {
    let row = timeout(
        Duration::from_secs(5),
        sqlx::query(
            "SELECT seller_user_id, seller_game_name, world_id, external_equipment_id
             FROM public.consignment_listings WHERE id = $1",
        )
        .bind(listing_id)
        .fetch_optional(store.pool()),
    )
    .await
    .map_err(|Elapsed { .. }| ConsignmentError::Unavailable)??;
    row.as_ref().map(ListingLockIdentity::from_row).transpose()
}

/// 在已取得相应会话锁、锁定当前资格行后，一次按 UUID 升序获取涉及的挂单行锁。
pub(crate) async fn lock_listings(
    connection: &mut PgConnection,
    listing_ids: &[Uuid],
) -> Result<Vec<LockedListing>, WriteError> {
    let rows = sqlx::query(concat!(
        "SELECT l.id, l.seller_user_id, l.seller_game_name, l.world_id, l.external_equipment_id,
                l.mode, l.state, l.state_version, l.price, l.current_snapshot_id, l.expires_at,
                l.reason_code, l.seller_note, l.allow_offers, ",
        listing_sql!(registered_epoch),
        " AS service_epoch, ",
        listing_sql!(registered_blacklist_count),
        " AS blacklist_count_at_register
         FROM public.consignment_listings l WHERE l.id = ANY($1) ORDER BY l.id FOR UPDATE OF l"
    ))
    .bind(listing_ids)
    .fetch_all(connection)
    .await?;
    rows.into_iter().map(LockedListing::from_row).collect()
}

/// 登记首次写入的不可变身份和冻结策略。
pub(crate) struct NewListing<'a> {
    pub(crate) listing_id: Uuid,
    /// 不可变卖家及装备锁键。
    pub(crate) identity: &'a ListingLockIdentity,
    pub(crate) fee_bps: FeeBps,
    /// 登记时固定的服务代次。
    pub(crate) service_epoch: i64,
    pub(crate) seller_note: Option<&'a str>,
    pub(crate) allow_offers: bool,
}

pub(in crate::database::consignment) async fn insert(
    connection: &mut PgConnection,
    new: NewListing<'_>,
    snapshot: ListingSnapshot,
    now: Timestamp,
) -> Result<(), WriteError> {
    // 不变量 2、3、10：持卖家锁从同一快照冻结拉黑事实集合与计数，命令和事件同提交。
    // 匿名挂单冻结同名账户（lower 等值，至多一个）的拉黑历史；没有同名账户时基线为空。
    sqlx::query(
        "INSERT INTO public.consignment_listings
            (id, seller_user_id, seller_game_name, world_id, external_equipment_id, mode, state,
             price, pricing_version, fee_bps, state_version, service_epoch,
             blacklist_count_at_register, blacklist_baseline_ids, created_at, updated_at,
             expires_at, seller_note, allow_offers)
         SELECT $1, $2, $13, $3, $4, $5, $6, $7, 1, $8, $9, $10, count(*),
                coalesce(array_agg(h.id ORDER BY h.id), '{}'::uuid[]), $11, $11, $12, $14, $15
         FROM public.user_blacklist_history AS h
         WHERE h.user_id = COALESCE($2, (SELECT u.id FROM public.users AS u
                                         WHERE lower(u.username) = lower($13)))",
    )
    .bind(new.listing_id)
    .bind(new.identity.account_id())
    .bind(new.identity.equipment.world_id())
    .bind(new.identity.equipment.external_equipment_id())
    .bind(snapshot.mode.as_str())
    .bind(snapshot.state.as_str())
    .bind(snapshot.price.value())
    .bind(new.fee_bps.value().cast_signed())
    .bind(snapshot.state_version.value().cast_signed())
    .bind(new.service_epoch)
    .bind(now)
    .bind(snapshot.expires_at)
    .bind(new.identity.seller_game_name.as_deref())
    .bind(new.seller_note)
    .bind(new.allow_offers)
    .execute(connection)
    .await?;
    Ok(())
}

/// 更新已锁定的挂单投影；`reason_code` 是原始原因码（v2 允许 `held_off_market` 原因），值由 000134
/// 触发器与 CHECK 复核。
pub(in crate::database::consignment) async fn update(
    connection: &mut PgConnection,
    current: &LockedListing,
    snapshot: ListingSnapshot,
    current_snapshot_id: Option<Uuid>,
    reason_code: Option<&str>,
    now: Timestamp,
) -> Result<(), WriteError> {
    // 不变量 2、3、6：仅更新已经锁定的旧版本，版本连续性及冻结字段由触发器复核。
    let result = sqlx::query(
        "UPDATE public.consignment_listings
         SET state = $3, state_version = $4, price = $5, current_snapshot_id = $6,
             reason_code = $7, updated_at = $8, expires_at = $9
         WHERE id = $1 AND state_version = $2",
    )
    .bind(current.listing_id)
    .bind(current.snapshot.state_version.value().cast_signed())
    .bind(snapshot.state.as_str())
    .bind(snapshot.state_version.value().cast_signed())
    .bind(snapshot.price.value())
    .bind(current_snapshot_id)
    .bind(reason_code)
    .bind(now)
    .bind(snapshot.expires_at)
    .execute(connection)
    .await?;
    if result.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_locked_listing_version"));
    }
    Ok(())
}
