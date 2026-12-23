//! 原付款履约已被人工判为失败之后才到退件的 COD 退回候选：重寄与退回卖家都接不上这条履约，系统
//! 不替人改判。未达退回上限且未违约的记录写阻断码 `cod_delivery_admin_failed` 退出候选；已达上限或
//! 已违约的记录保留 Admin 确认 `reclaimed` 的出口，带着 `send_unattributed` 的先按归属判定解除或
//! 推迟复核。

use auction_application::recovery::RecoveryCommandError;
use auction_domain::{SettlementObligationId, SettlementRecoveryId};
use auction_time::Timestamp;
use serde_json::json;
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::recovery::commands::binding::{
    SendAttribution, defer_unattributed_recheck, release_attributed_recovery, send_attribution,
};
use crate::database::recovery::commands::confirm::insert_worker_recovery_audit;
use crate::database::recovery::commands::mapping::map_sql_error;

/// 原 COD 被人工判为失败之后又收到退件时写下的阻断码；属于动作重算时原样保留的阻断码。
const COD_DELIVERY_ADMIN_FAILED_CODE: &str = "cod_delivery_admin_failed";

/// 已锁定的 COD 退回候选中，判定人工判失败处理所需的事实。
pub(super) struct AdminFailedCandidate {
    pub(super) recovery_id: Uuid,
    pub(super) state_version: i64,
    pub(super) payment_obligation_id: Uuid,
    /// 已达退回上限或已违约：本应退回卖家收口。
    pub(super) returns_to_seller: bool,
    /// 记录当前带着 `send_unattributed`（候选条件只放行无阻断或这一个阻断码）。
    pub(super) blocked: bool,
}

/// 原付款履约未被人工判失败时返回 `None`，调用方照常推进。已判失败时本轮到此为止：返回
/// `Some(状态版本)` 表示写入已完成，调用方提交并按“仍在回收”返回；返回 `InvalidStoredResult` 表示
/// 什么都没写，由调用方把记录轮到队尾。
///
/// - 未达上限且未违约：写阻断码 `cod_delivery_admin_failed`，记录退出候选。
/// - 已达上限或已违约、无阻断：不写阻断（Admin 确认 `reclaimed` 接受已失败的付款履约，但拒绝带
///   阻断码的记录），返回 `InvalidStoredResult`。
/// - 已达上限或已违约、带 `send_unattributed`：按与 Admin 确认相同的归属判定复核。成立就只解除阻断
///   （之后由 Admin 确认收口，不在这里退回卖家）；不成立就只推迟下一次复核，不每轮报错。
///
/// 不变量 4、6、8：外部结果已由人判定，三支都不重寄、不退回卖家、不改履约与投递；解除阻断只凭
/// 持久事实上成立的归属，并与审计同事务。
pub(super) async fn settle_admin_failed_payment(
    transaction: &mut Transaction<'_, Postgres>,
    candidate: AdminFailedCandidate,
    now: Timestamp,
) -> Result<Option<i64>, RecoveryCommandError> {
    let AdminFailedCandidate {
        recovery_id,
        state_version,
        payment_obligation_id,
        returns_to_seller,
        blocked,
    } = candidate;
    let Some(failure_code) = admin_failed_payment_code(transaction, payment_obligation_id).await?
    else {
        return Ok(None);
    };
    if !returns_to_seller {
        return block_admin_failed_payment(
            transaction,
            recovery_id,
            state_version,
            payment_obligation_id,
            failure_code.as_deref(),
            now,
        )
        .await
        .map(Some);
    }
    if !blocked {
        return Err(RecoveryCommandError::InvalidStoredResult);
    }
    match send_attribution(
        transaction,
        SettlementObligationId::from_uuid(payment_obligation_id),
        SettlementRecoveryId::from_uuid(recovery_id),
    )
    .await?
    {
        SendAttribution::Attributed(rule) => {
            release_attributed_recovery(transaction, recovery_id, state_version, rule, now)
                .await
                .map(Some)
        }
        SendAttribution::Blocked(_) => {
            defer_unattributed_recheck(transaction, recovery_id, state_version, now).await?;
            Ok(Some(state_version))
        }
    }
}

/// 原付款履约已被判为失败、且失败码不是恢复流程自己写的终态码（退回卖家收口的
/// `cod_returned_three_times` / `equipment_returned_to_seller`）时返回该失败码（可为空）：重寄要求
/// 履约仍在排队或人工核对，退回卖家只认自己的终态码，两条路径都接不上。调用方已持有恢复记录行锁
/// （锁序：恢复记录先于履约，这里只读履约）。
async fn admin_failed_payment_code(
    transaction: &mut Transaction<'_, Postgres>,
    payment_obligation_id: Uuid,
) -> Result<Option<Option<String>>, RecoveryCommandError> {
    sqlx::query_scalar::<_, Option<String>>(
        r#"SELECT last_error_code
           FROM public.settlement_obligation_fulfillments
           WHERE obligation_id = $1
             AND execution_state = 'failed'
             AND COALESCE(last_error_code, '')
                 NOT IN ('cod_returned_three_times', 'equipment_returned_to_seller')"#,
    )
    .bind(payment_obligation_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(map_sql_error)
}

/// 未达退回上限、原付款履约已被人工判为失败的记录：同事务写阻断码并追加审计，返回新的状态版本。
/// 候选条件只放行无阻断或 `send_unattributed`，记录随之退出候选，后面的恢复记录照常推进。
///
/// 不变量 3、4、6、8：外部结果已由人判定，系统不替人改判——不重寄、不退回卖家、不改履约与投递；
/// 阻断码与审计同事务；已有的 `send_unattributed` 被替换时原码写进审计。
async fn block_admin_failed_payment(
    transaction: &mut Transaction<'_, Postgres>,
    recovery_id: Uuid,
    state_version: i64,
    payment_obligation_id: Uuid,
    failure_code: Option<&str>,
    now: Timestamp,
) -> Result<i64, RecoveryCommandError> {
    let (next_state_version, previous_code, return_mail_id): (i64, Option<String>, Option<Uuid>) =
        sqlx::query_as(
            r#"UPDATE public.settlement_recoveries
               SET blocking_code = $4, next_attempt_at = NULL,
                   state_version = state_version + 1, updated_at = $2
               WHERE id = $1 AND stage = 'reclaiming' AND state_version = $3
               RETURNING new.state_version, old.blocking_code, new.return_mail_id"#,
        )
        .bind(recovery_id)
        .bind(now)
        .bind(state_version)
        .bind(COD_DELIVERY_ADMIN_FAILED_CODE)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(map_sql_error)?
        .ok_or(RecoveryCommandError::StaleState)?;
    insert_worker_recovery_audit(
        transaction,
        recovery_id,
        "recovery.cod_delivery_admin_failed_blocked",
        now,
        json!({
            "blocking_code": COD_DELIVERY_ADMIN_FAILED_CODE,
            "previous_blocking_code": previous_code,
            "payment_obligation_id": payment_obligation_id,
            "payment_failure_code": failure_code,
            "return_mail_id": return_mail_id,
            "state_version": next_state_version,
        }),
    )
    .await?;
    Ok(next_state_version)
}
