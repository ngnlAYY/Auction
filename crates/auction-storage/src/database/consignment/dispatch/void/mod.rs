//! 寄售派发“已起写但系统证明未写信”的作废写端，以及起写判据用到的“未作废的起写”读口。
//!
//! 保护不变量 1、3、4、6、8：
//! - 作废只是一项很窄的事实：系统已证明这次起写没有往写信页写过东西（执行器零写），或写过的草稿已被
//!   本系统在一次 POST 中确认丢弃。它只授予同一轮、同一投递以新 fence 重新起写的资格；在重发取得 Sent
//!   绑定之前，恢复类判据（未知派发、原件在库、灭失路由、订单处置）继续把这条腿当作未收口。
//!   唯一例外是 Admin 季末退款：position 已季末终结、原件腿每次起写都已作废且没有任何寄出、领取或
//!   迟到证据痕迹时视为从未寄出（判据在 `recovery::carrier_facts::original_never_sent_past_season`）。
//! - 只作废原件腿（轮 Credits 为零）；现金腿只有 Sent 得证一个出口，资金占用与分录一概不动。
//! - 幂等不进寄售命令账本，由作废表自带的 `command_id` 唯一与 `request_digest` 承担：同命令同摘要返回
//!   原事实，异摘要冲突；同一尝试被另一条命令作废只有一行，后到者得到同一事实。
//! - 一个顶层 Serializable 事务，锁序同起写：会话锁（命令、卖家、规范实物）→ 挂单 → position → 投递 →
//!   履约行。作废行先于投递改写插入（库内守卫要求插入时投递仍在 `sending`）；投递退回 `pending`、
//!   作废事实、投递审计、履约退避（或累计到上限转人工）与订单阶段事件同事务提交、同回滚。
//! - 作废事实只追加；position 不动（仍是 `in_transit`）。

mod compose_discard;
mod write;

use auction_application::consignment::{ConsignmentError, VoidAttempt, VoidBasis, VoidReceipt};
use sqlx::PgConnection;
use uuid::Uuid;

pub(crate) use self::compose_discard::{ComposeDiscardRecord, void_after_compose_discard};
pub(crate) use self::write::VOID_LIMIT_CODE;

use self::write::{
    VoidInput, Voided, admit, existing_void, load_attempt, lock_delivery, lock_fulfillment,
    write_void,
};
use super::lock_order::{lock_listing_and_position, pre_read_by_delivery, read_by_delivery};
use super::round::load_by_delivery;
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::journal::{Rejection, Step};
use crate::database::consignment::commands::session::DepositTransaction;
use crate::database::consignment::commands::with_deposit_transaction;

/// 建立作废表的迁移版本。只读补证与草稿候选以该版本在 `schema_migration_compatibility` 的登记时刻
/// 作为存量闸门：早于它起写的寄售轮不参加任何自动动作；登记行不存在时闸门为空集（失败关闭）。
pub(crate) const DISPATCH_VOID_SCHEMA_VERSION: i64 = 172;

/// 未作废的最新起写 `(尝试 ID, fence)`；`Some` 即“已起写”，该投递不得再发 POST 许可。
///
/// 保护不变量 4：每个投递至多一条未作废的起写。存在 `delivery_send_attempts` 行却没有对应寄售尝试行
/// （不经寄售端口的起写）时无法给出原尝试，按数据损坏失败关闭，不发许可。
pub(super) async fn live_start(
    connection: &mut PgConnection,
    delivery_id: Uuid,
) -> Result<Option<(Uuid, i64)>, WriteError> {
    let orphan: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.delivery_send_attempts AS send
             WHERE send.delivery_id = $1
               AND NOT EXISTS (SELECT 1 FROM public.consignment_dispatch_attempts AS attempt
                               WHERE attempt.delivery_id = send.delivery_id
                                 AND attempt.fence = send.fencing_version))",
    )
    .bind(delivery_id)
    .fetch_one(&mut *connection)
    .await?;
    if orphan {
        return Err(WriteError::invariant("consignment_dispatch_attempt_missing"));
    }
    Ok(sqlx::query_as(
        "SELECT attempt.attempt_id, attempt.fence
         FROM public.consignment_dispatch_attempts AS attempt
         WHERE attempt.delivery_id = $1
           AND NOT EXISTS (SELECT 1 FROM public.consignment_dispatch_voids AS void
                           WHERE void.delivery_id = attempt.delivery_id
                             AND void.fence = attempt.fence)
         ORDER BY attempt.fence DESC LIMIT 1",
    )
    .bind(delivery_id)
    .fetch_optional(connection)
    .await?)
}

/// 该 `(投递, fence)` 的尝试是否已作废。
pub(super) async fn attempt_voided(
    connection: &mut PgConnection,
    delivery_id: Uuid,
    fence: i64,
) -> Result<bool, WriteError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.consignment_dispatch_voids
                        WHERE delivery_id = $1 AND fence = $2)",
    )
    .bind(delivery_id)
    .bind(fence)
    .fetch_one(connection)
    .await?)
}

/// 执行器零写证明的作废入口（`DispatchStore::void_attempt`）。
pub(super) async fn void_attempt(
    store: &DatabaseStore,
    command: VoidAttempt,
) -> Result<VoidReceipt, ConsignmentError> {
    let input = VoidInput { command, compose_discard: None };
    let identity = pre_read_by_delivery(store, input.command.attempt.delivery_id)
        .await
        .map_err(WriteError::into_application)?;
    let keys = identity.keys(input.command.command_id.as_uuid());
    with_deposit_transaction(store, keys, &[], &input, |input, tx| {
        Box::pin(async move {
            Ok(match void_in_tx(input, tx).await? {
                Step::Done(Voided { attempt_id, escalated, replayed }) => {
                    Step::Done(VoidReceipt::Voided { attempt_id, escalated, replayed })
                }
                Step::Rejected(rejection) => Step::Rejected(rejection),
            })
        })
    })
    .await
    .map_err(WriteError::into_application)?
    .into_result()
}

/// 作废事务体（执行器零写）。
async fn void_in_tx(
    input: &VoidInput<'_>,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<Step<Voided>, WriteError> {
    let command = &input.command;
    let delivery_id = command.attempt.delivery_id;
    let fence = i64::try_from(command.attempt.fence)?;
    // 锁集合与预读不同则退出重规划。
    let current = read_by_delivery(tx.connection(), delivery_id).await?;
    tx.ensure_lock_set(&current.sellers, &current.equipment, &[])?;
    // 幂等先于一切准入：重放时投递已是 `pending` 或更后的状态，不再复核准入（不变量 1）。
    if let Some(voided) = existing_void(tx.connection(), command).await? {
        return Ok(Step::Done(voided));
    }
    // 本入口只接受执行器零写证明；草稿丢弃只能经同事务入口，人工认定不在闭集内（不变量 6）。
    let Some(holder) =
        command.holder_claim_token.filter(|_| command.basis == VoidBasis::ExecutorNoWrite)
    else {
        return Ok(Step::Rejected(Rejection::ActionNotAllowed));
    };
    let Some(round) = load_by_delivery(tx.connection(), delivery_id).await? else {
        return Ok(Step::Rejected(Rejection::SourceMismatch));
    };
    if !lock_listing_and_position(tx.connection(), round.key.contract_id).await? {
        return Ok(Step::Rejected(Rejection::SourceMismatch));
    }
    let Some(delivery) = lock_delivery(tx.connection(), delivery_id, fence).await? else {
        return Ok(Step::Rejected(Rejection::SourceMismatch));
    };
    let fulfillment =
        lock_fulfillment(tx.connection(), round.key.obligation_id, delivery_id).await?;
    let attempt = load_attempt(tx.connection(), delivery_id, fence).await?;
    let Some(target) = admit(tx.connection(), command, &round, &delivery, attempt, fulfillment)
        .await?
        .into_target(&round, &delivery, fence)
    else {
        return Ok(Step::Rejected(Rejection::ActionNotAllowed));
    };
    // 持有者核对：只有这次起写的租约持有者能凭零写证明作废；不要求租约未过期（`sending` 期间别人
    // 拿不到新租约）。
    if delivery.lease_token != Some(holder) {
        return Ok(Step::Rejected(Rejection::LeaseLost));
    }
    let escalated = write_void(tx, command, &target, None).await?;
    Ok(Step::Done(Voided { attempt_id: target.attempt_id, escalated, replayed: false }))
}
