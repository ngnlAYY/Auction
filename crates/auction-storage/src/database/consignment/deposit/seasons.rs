//! 季前撤回通知与旧季关闭的 PostgreSQL 写入。

use std::collections::BTreeSet;

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, DepositActor, DepositBusinessRejection, DepositOperation,
    SeasonCloseCommand, SeasonCloseReceipt, SeasonCloseTarget, SeasonNoticeCommand,
    SeasonNoticeReceipt, SeasonStore,
};
use auction_domain::consignment::{FrozenSeason, ListingReason, ListingState, OfferCancelReason};
use auction_domain::{CommandId, ConsignmentListingId, ConsignmentPositionId, World};
use sqlx::Row;
use uuid::Uuid;

use super::outcome::{DepositStep, conflict, reject};
use super::primitives::{database_now, transition};
use super::repository::DepositRepository;
use super::residual_close::{sale_pending_closable, season_close_listing_ids};
use super::season_end::end_season_positions;
use super::take_season_close::{close_unstarted_take_work, has_sibling_unstarted_take};
use super::transaction::{deposit_command, no_children};
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::DepositTarget;
use crate::database::consignment::commands::{DepositWriter, close_resources};
use crate::database::consignment::eligibility::claims::cancel_active_reservations;
use crate::database::consignment::interaction::cancel_pending_offers_in_tx;
use crate::database::consignment::listings::projection::{
    LockedListing, anonymous_seller_lock_key, lock_listings,
};

impl SeasonStore for DepositRepository {
    fn queue_season_notice(
        &self,
        command: SeasonNoticeCommand,
    ) -> ConsignmentFuture<'_, SeasonNoticeReceipt> {
        Box::pin(async move {
            if command.command_id.as_uuid().is_nil() {
                return Err(ConsignmentError::InvalidCommandId);
            }
            let sellers = [command.seller_user_id.as_uuid()];
            deposit_command!(
                self,
                command,
                sellers,
                [],
                actor: DepositActor::Worker,
                op: DepositOperation::SeasonNotice,
                target: DepositTarget::Season {
                    season_id: command.season.season_id.clone(),
                    calendar_version: command.season.calendar_version.as_bytes(),
                },
                request_id: None,
                stage: |repository, writer| notice_stage(repository, command, writer),
                children: notice_children,
            )
        })
    }

    fn close_season(
        &self,
        command: SeasonCloseCommand,
    ) -> ConsignmentFuture<'_, SeasonCloseReceipt> {
        Box::pin(self.run_close(command, None))
    }
}

impl DepositRepository {
    /// 关闭旧季。`at` 只由测试固定锁后时刻；生产入口传 `None`，取数据库时钟。
    async fn run_close(
        &self,
        command: SeasonCloseCommand,
        at: Option<auction_time::Timestamp>,
    ) -> Result<SeasonCloseReceipt, ConsignmentError> {
        if command.command_id.as_uuid().is_nil() {
            return Err(ConsignmentError::InvalidCommandId);
        }
        let (sellers, equipment) =
            close_lock_keys(self.store(), &command).await.map_err(WriteError::into_application)?;
        deposit_command!(
            self, command, sellers, equipment,
            actor: DepositActor::Worker,
            op: DepositOperation::SeasonClose,
            target: DepositTarget::Season {
                season_id: command.season.season_id.clone(),
                calendar_version: command.season.calendar_version.as_bytes(),
            },
            request_id: None,
            stage: |repository, mut writer| {
                let now = match at {
                    Some(at) => at,
                    None => database_now(writer.connection()).await?,
                };
                close_stage(repository, command, writer, now)
            },
            children: no_children,
        )
    }
}

struct SeasonWindow {
    id: Uuid,
    end_utc: auction_time::Timestamp,
}

struct NoticeChildren {
    notice_id: Uuid,
    window_id: Uuid,
    position_id: Uuid,
    seller_user_id: Uuid,
    kind: &'static str,
    command_id: Uuid,
    now: auction_time::Timestamp,
}

async fn notice_stage(
    _repository: &DepositRepository,
    command: &SeasonNoticeCommand,
    mut writer: DepositWriter<'_, '_, '_>,
) -> Result<DepositStep<(SeasonNoticeReceipt, NoticeChildren)>, WriteError> {
    let now = database_now(writer.connection()).await?;
    let Some(window) = window_for(writer.connection(), &command.season).await? else {
        return reject(writer, DepositBusinessRejection::SourceMismatch, now).await;
    };
    let position = sqlx::query(
        "SELECT seller_user_id, season_window_id FROM public.consignment_custody_positions
         WHERE id = $1 FOR UPDATE",
    )
    .bind(command.position_id)
    .fetch_optional(writer.connection())
    .await?;
    let Some(position) = position else {
        return reject(writer, DepositBusinessRejection::SourceMismatch, now).await;
    };
    let seller: Uuid = position.try_get("seller_user_id")?;
    let season_window_id: Option<Uuid> = position.try_get("season_window_id")?;
    if seller != command.seller_user_id.as_uuid() || season_window_id != Some(window.id) {
        return reject(writer, DepositBusinessRejection::SourceMismatch, now).await;
    }
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM public.consignment_season_notices
         WHERE position_id = $1 AND seller_user_id = $2 AND kind = $3",
    )
    .bind(command.position_id)
    .bind(command.seller_user_id.as_uuid())
    .bind(command.notice_kind.as_str())
    .fetch_optional(writer.connection())
    .await?;
    let notice_id = existing.unwrap_or_else(Uuid::new_v4);
    let receipt = SeasonNoticeReceipt::queued(
        command.command_id,
        command.season.season_id.clone(),
        ConsignmentPositionId::from_uuid(command.position_id),
        command.seller_user_id,
        notice_id,
    );
    writer.finish(receipt.clone(), now).await?;
    Ok(DepositStep::Done((
        receipt,
        NoticeChildren {
            notice_id,
            window_id: window.id,
            position_id: command.position_id,
            seller_user_id: command.seller_user_id.as_uuid(),
            kind: command.notice_kind.as_str(),
            command_id: command.command_id.as_uuid(),
            now,
        },
    )))
}

async fn notice_children(
    connection: &mut sqlx::PgConnection,
    children: NoticeChildren,
) -> Result<(), WriteError> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.consignment_season_notices WHERE id = $1)",
    )
    .bind(children.notice_id)
    .fetch_one(&mut *connection)
    .await?;
    if !exists {
        sqlx::query(
            "INSERT INTO public.consignment_season_notices
                (id, season_window_id, position_id, seller_user_id, kind, command_id,
                 created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(children.notice_id)
        .bind(children.window_id)
        .bind(children.position_id)
        .bind(children.seller_user_id)
        .bind(children.kind)
        .bind(children.command_id)
        .bind(children.now)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}

async fn close_stage(
    _repository: &DepositRepository,
    command: &SeasonCloseCommand,
    mut writer: DepositWriter<'_, '_, '_>,
    now: auction_time::Timestamp,
) -> Result<DepositStep<(SeasonCloseReceipt, ())>, WriteError> {
    let Some(window) = window_for(writer.connection(), &command.season).await? else {
        return reject(writer, DepositBusinessRejection::SourceMismatch, now).await;
    };
    // 冻结尾界不因任务迟到而延长；未到界不得提前关闭。
    if now < window.end_utc {
        return reject(writer, DepositBusinessRejection::ActionNotAllowed, now).await;
    }
    if has_sibling_unstarted_take(writer.connection(), command, window.id).await? {
        return reject(writer, DepositBusinessRejection::ActionNotAllowed, now).await;
    }
    let listing_ids = close_targets(writer.connection(), command, &window).await?;
    let listings: Vec<LockedListing> = if listing_ids.is_empty() {
        Vec::new()
    } else {
        lock_listings(writer.connection(), &listing_ids).await?
    };
    let mut closed = Vec::new();
    for listing in &listings {
        if !listing.snapshot.state.is_active() {
            continue;
        }
        // 不变量 2、6：sale_pending 只在锁内事实成立时关闭——本季窗的 position 已季末终结，且没有
        // 仍持有买家付款的成交。不写任何封闭事实：迟到付款仍可被认证，再由 refund_season 退回。
        // 已收款未退款的留在 sale_pending，等退款封闭后由下一遍残留关闭收口。
        if listing.snapshot.state == ListingState::SalePending
            && !sale_pending_closable(writer.connection(), listing.listing_id, window.id).await?
        {
            continue;
        }
        let projection =
            transition(listing.snapshot, ListingState::Closed, Some(ListingReason::SeasonClosed))?;
        writer
            .stage_listing_update(
                listing,
                projection,
                listing.current_snapshot_id,
                "season_closed",
                Some("season_closed"),
                now,
            )
            .await?;
        // 不变量 3：挂单转非活跃与其待决砍价的取消（listing_inactive）同事务提交。对每个被关闭的
        // 挂单都执行（全服、残留遍与定向关闭共用本循环）：可售挂单不经 `close_resources`，下面三态
        // 再经它取消一次是幂等空操作。挂单行已锁，再更新砍价行，与 `close_resources` 同序。
        cancel_pending_offers_in_tx(
            writer.connection(),
            listing.listing_id,
            OfferCancelReason::ListingInactive,
            now,
        )
        .await?;
        if matches!(
            listing.snapshot.state,
            ListingState::Resolving | ListingState::Displayed | ListingState::AwaitingDeposit
        ) {
            close_resources(writer.connection(), listing.listing_id, now).await?;
        }
        // 不变量 2、3：待寄挂单关闭的同一事务里取消它仍有效的预约并释放装备强占用，否则同一装备
        // 之后一直被判为占用中。退休事实由数据库守卫绑定到本命令回执的 closed_listing_ids（延迟到
        // 提交时核对，回执在本阶段末尾写入）。
        if listing.snapshot.state == ListingState::AwaitingDeposit {
            let command_id = CommandId::from_uuid(writer.command_id());
            cancel_active_reservations(
                writer.connection(),
                ConsignmentListingId::from_uuid(listing.listing_id),
                command_id,
                now,
            )
            .await?;
        }
        closed.push(listing.listing_id);
    }
    end_season_positions(&mut writer, command, window.id, now).await?;
    close_unstarted_take_work(&mut writer, command, window.id, now).await?;
    let receipt = SeasonCloseReceipt::closed(
        command.command_id,
        command.season.season_id.clone(),
        command.target,
        closed,
    );
    writer.finish(receipt.clone(), now).await?;
    Ok(DepositStep::Done((receipt, ())))
}

/// 关闭命令的锁键预读行：挂单 ID 与卖家、实物身份。
type LockRow = (Uuid, Option<Uuid>, Option<String>, String, String);

/// 锁外预读要锁定的挂单。`World` 与 `Residual` 目标和锁内的 [`close_targets`] 取自同一份集合
/// 定义（不变量 2）；季窗查不到时返回空集，由关闭阶段确定拒绝。
async fn close_lock_rows(
    store: &crate::database::DatabaseStore,
    command: &SeasonCloseCommand,
) -> Result<Vec<LockRow>, WriteError> {
    let rows = match command.target {
        SeasonCloseTarget::World(_) | SeasonCloseTarget::Residual { .. } => {
            let Some(window) = window_for(store.pool(), &command.season).await? else {
                return Ok(Vec::new());
            };
            let listing_ids =
                season_close_listing_ids(store.pool(), command.target, window.id).await?;
            sqlx::query_as(
                "SELECT id, seller_user_id, seller_game_name, world_id, external_equipment_id
                 FROM public.consignment_listings WHERE id = ANY($1) ORDER BY id",
            )
            .bind(listing_ids)
            .fetch_all(store.pool())
            .await?
        }
        SeasonCloseTarget::Listing(listing_id) => {
            sqlx::query_as(
                "SELECT id, seller_user_id, seller_game_name, world_id, external_equipment_id
                 FROM public.consignment_listings WHERE id = $1",
            )
            .bind(listing_id)
            .fetch_all(store.pool())
            .await?
        }
        SeasonCloseTarget::Position(position_id) => {
            sqlx::query_as(
                "SELECT listing.id, listing.seller_user_id, listing.seller_game_name,
                        listing.world_id, listing.external_equipment_id
                 FROM public.consignment_custody_positions position
                 JOIN public.consignment_listings listing ON listing.id = position.listing_id
                 WHERE position.id = $1",
            )
            .bind(position_id)
            .fetch_all(store.pool())
            .await?
        }
    };
    Ok(rows)
}

async fn close_lock_keys(
    store: &crate::database::DatabaseStore,
    command: &SeasonCloseCommand,
) -> Result<(Vec<Uuid>, Vec<auction_domain::consignment::ListingEquipmentIdentity>), WriteError> {
    let mut sellers = Vec::new();
    let mut equipment = Vec::new();
    for (_, seller_user_id, seller_game_name, world, eid) in close_lock_rows(store, command).await?
    {
        sellers.push(seller_lock_key(seller_user_id, seller_game_name)?);
        equipment.push(auction_domain::consignment::ListingEquipmentIdentity::new(&world, &eid)?);
    }
    Ok((sellers, equipment))
}

/// 卖家会话锁键：账户挂单用账户 ID，匿名非寄售挂单（000138）用与预读相同的派生锁键。
/// 卖家二选一的约束保证恰有一个；读到其他组合是投影损坏，失败关闭。
fn seller_lock_key(
    seller_user_id: Option<Uuid>,
    seller_game_name: Option<String>,
) -> Result<Uuid, WriteError> {
    match (seller_user_id, seller_game_name) {
        (Some(seller_user_id), None) => Ok(seller_user_id),
        (None, Some(name)) => Ok(anonymous_seller_lock_key(&name)),
        _ => Err(WriteError::invariant("consignment_season_close_seller")),
    }
}

/// 按命令里冻结的季历逐项查季窗；非 isekai 世界没有季窗。
async fn window_for(
    executor: impl sqlx::PgExecutor<'_>,
    season: &FrozenSeason,
) -> Result<Option<SeasonWindow>, WriteError> {
    if season.world != World::Isekai {
        return Ok(None);
    }
    let row = sqlx::query(
        "SELECT id, start_utc, end_utc, admission_cutoff_utc
         FROM public.consignment_season_windows
         WHERE world_id = 'isekai' AND season_id = $1 AND calendar_version = $2
           AND start_utc = $3 AND end_utc = $4 AND admission_cutoff_utc = $5",
    )
    .bind(&season.season_id)
    .bind(season.calendar_version.as_bytes().as_slice())
    .bind(season.start_utc)
    .bind(season.end_utc)
    .bind(season.admission_cutoff_utc)
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|row| SeasonWindow { id: row.get("id"), end_utc: row.get("end_utc") }))
}

async fn close_targets(
    connection: &mut sqlx::PgConnection,
    command: &SeasonCloseCommand,
    window: &SeasonWindow,
) -> Result<Vec<Uuid>, WriteError> {
    let ids: Vec<Uuid> = match command.target {
        SeasonCloseTarget::World(world) | SeasonCloseTarget::Residual { world, .. } => {
            if world != World::Isekai {
                return Err(conflict(DepositBusinessRejection::SourceMismatch));
            }
            // 裁定：首次全服关闭关上登记早于冻结季末的全部非终态挂单，并纳入本季窗仍有未终结仓位的
            // 挂单；残留遍只取之后才进入可关闭状态的行。两者都以锁内读到的当前集合为准，登记于季末
            // 及以后的新季挂单不受迟跑任务影响；残留遍命令里的摘要只是幂等键，不与当前集合比对。
            season_close_listing_ids(&mut *connection, command.target, window.id).await?
        }
        SeasonCloseTarget::Listing(listing_id) => {
            let belongs: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1 FROM public.consignment_custody_positions
                    WHERE listing_id = $1 AND season_window_id = $2
                    UNION ALL
                    SELECT 1 FROM public.consignment_deposit_reservations
                    WHERE listing_id = $1 AND season_window_id = $2)",
            )
            .bind(listing_id)
            .bind(window.id)
            .fetch_one(&mut *connection)
            .await?;
            if belongs {
                vec![listing_id]
            } else {
                return Err(conflict(DepositBusinessRejection::SourceMismatch));
            }
        }
        SeasonCloseTarget::Position(position_id) => {
            let listing_id: Option<Uuid> = sqlx::query_scalar(
                "SELECT listing_id FROM public.consignment_custody_positions
                 WHERE id = $1 AND season_window_id = $2",
            )
            .bind(position_id)
            .bind(window.id)
            .fetch_optional(&mut *connection)
            .await?;
            let Some(listing_id) = listing_id else {
                return Err(conflict(DepositBusinessRejection::SourceMismatch));
            };
            vec![listing_id]
        }
    };
    Ok(ids.into_iter().collect::<BTreeSet<_>>().into_iter().collect())
}

#[cfg(feature = "test-db")]
impl DepositRepository {
    /// 关闭命令锁外预读的挂单与锁内目标挂单（都按 ID 升序），供测试核对两者同源。
    pub async fn test_season_close_scope(
        &self,
        command: &SeasonCloseCommand,
    ) -> Result<(Vec<Uuid>, Vec<Uuid>), ConsignmentError> {
        let scope = async {
            let locked = close_lock_rows(self.store(), command)
                .await?
                .into_iter()
                .map(|row| row.0)
                .collect();
            let mut connection = self.store().pool().acquire().await?;
            let Some(window) = window_for(&mut *connection, &command.season).await? else {
                return Err(conflict(DepositBusinessRejection::SourceMismatch));
            };
            let targets = close_targets(&mut connection, command, &window).await?;
            Ok((locked, targets))
        };
        scope.await.map_err(WriteError::into_application)
    }

    /// 在测试事务内用固定锁后时刻关闭季，用于冻结界的等号边界。
    pub async fn test_close_season_at(
        &self,
        command: SeasonCloseCommand,
        at: auction_time::Timestamp,
    ) -> Result<SeasonCloseReceipt, ConsignmentError> {
        self.run_close(command, Some(at)).await
    }
}
