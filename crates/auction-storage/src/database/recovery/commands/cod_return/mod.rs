//! 未付款 COD 被退回后的重发，以及达到冻结上限或付款违约的收口。
//!
//! 未达 recovery 冻结的退回上限且未违约：把原 COD 投递重置为 pending 并重新排队履约，沿用原金额
//! 与装备，付款窗口按冻结的恢复策略版本重新起算；
//! 达到冻结上限，或付款已违约（原付款邮件被召回）：不再重寄，为卖家建立 withdrawn_return 义务把
//! 装备寄回，并把原 COD 与卖家收款按失败收口；成交随之撤销，同事务冲正补偿池。
//! 两条路径都以当前退件与 Take 为依据，先按与 Admin 确认同一谓词核对退件能否把原 COD 的每一次
//! 可能外达发送逐一归属；不成立时以阻断码 `send_unattributed` 停下，什么都不收口、不重寄。已阻断的
//! 记录按固定间隔由机器复核：新的持久事实（例如 Sent 观察到的远端 MID）让归属成立时解除阻断并在
//! 同一事务继续推进，仍不成立时只推迟下一次复核。
//!
//! 原付款履约已被人工判为失败（不是恢复流程自己写的终态码）之后才到的退件：重寄接不上这条履约，
//! 未达上限的记录写阻断码 `cod_delivery_admin_failed` 停下并退出候选，不替人改判；已达上限或已违约
//! 的记录不写阻断，留给 Admin 确认 `reclaimed` 收口（见 `admin_failed`）。其它持久事实不符或状态过期
//! 的记录每轮只把排序时间推到队尾；候选不分有无阻断、统一按排序时间取队头，坏记录不会一直占住它。

mod admin_failed;
mod resend;
mod seller;

use auction_application::recovery::{RecoveryCommandError, RecoveryResolutionAdvance};
use auction_domain::{RecoveryPolicy, RecoveryStage, SettlementObligationId, SettlementRecoveryId};
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use self::admin_failed::{AdminFailedCandidate, settle_admin_failed_payment};
use self::resend::resend_cod;
use self::seller::{SellerReturnContext, return_to_seller};
use super::binding::{
    SEND_UNATTRIBUTED_CODE, SendAttribution, block_unattributed_recovery,
    defer_unattributed_recheck, release_attributed_recovery, send_attribution,
};
use super::mapping::{is_conflict, map_reversal_error, map_sql_error};
use super::scope::{lock_auction, lock_world};
use crate::database::recovery::commands::confirm::insert_worker_recovery_audit;

/// 同一条恢复记录的“跳过”审计最短间隔（秒）：排序时间每轮都推后，审计不必每轮追加。
const SKIP_AUDIT_INTERVAL_SECONDS: i64 = 3_600;

/// 一次推进尝试的失败，带上本轮选中的候选，供跳过处理定位。
struct AdvanceFailure {
    recovery_id: Option<Uuid>,
    error: RecoveryCommandError,
}

/// 扫描与锁内复核共用的 COD 退回候选条件：查询须以 `recovery` 为恢复记录别名，`$1` 为当前时刻，
/// `$2` 为缺少发送归因的阻断码。
macro_rules! reclaim_candidate_predicate {
    () => {
        r#"recovery.stage = 'reclaiming'
             AND recovery.world_id = 'main'
             AND (recovery.blocking_code IS NULL
                  OR (recovery.blocking_code = $2
                      AND (recovery.next_attempt_at IS NULL OR recovery.next_attempt_at <= $1)))
             AND recovery.custody_proof_kind IS NOT NULL
             AND recovery.cod_return_count BETWEEN 1 AND recovery.cod_return_limit
             AND EXISTS (
                 SELECT 1
                 FROM public.settlement_recovery_actions AS reclaim
                 WHERE reclaim.recovery_id = recovery.id
                   AND reclaim.kind = 'reclaim_equipment_take'
                   AND reclaim.execution_state = 'satisfied'
             )
             AND (
                 (recovery.cod_return_count < recovery.cod_return_limit
                  AND recovery.payment_default_at IS NULL)
                 OR EXISTS (
                     SELECT 1
                     FROM public.settlement_recovery_actions AS blacklist
                     WHERE blacklist.recovery_id = recovery.id
                       AND blacklist.kind = 'buyer_blacklist'
                       AND blacklist.execution_state = 'satisfied'
                 )
             )"#
    };
}

pub(in crate::database::recovery::commands) async fn advance_cod_return_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
) -> Result<Option<RecoveryResolutionAdvance>, RecoveryCommandError> {
    // 退回卖家时要锁补偿池，可能与任一世界的结算发生序列化冲突；冲突有界重试。
    let failure = match crate::database::retry_serializable(
        pool,
        auction_observability::DatabaseTransactionOwner::Recovery,
        |failure: &AdvanceFailure| is_conflict(&failure.error),
        || async {
            let mut selected = None;
            advance_cod_return_postgres_once(pool, now, &mut selected)
                .await
                .map_err(|error| AdvanceFailure { recovery_id: selected, error })
        },
    )
    .await
    {
        Ok(advance) => return Ok(advance),
        Err(failure) => failure,
    };
    // 持久事实不符的候选原样留着会每轮排第一，后面的恢复记录全被堵住；把它轮到队尾后本轮仍
    // 返回原错误。退回卖家收口在锁内核对出的不符以 StaleState 返回，同样轮转：真正的版本竞争下一轮
    // 自然消失，推后一次排序时间无害。跳过自身失败只记日志，不掩盖原错误。
    let category = match &failure.error {
        RecoveryCommandError::InvalidStoredResult => Some("invalid_stored_result"),
        RecoveryCommandError::StaleState => Some("stale_state"),
        _ => None,
    };
    if let (Some(recovery_id), Some(category)) = (failure.recovery_id, category)
        && let Err(skip_error) = skip_invalid_candidate(pool, recovery_id, category, now).await
    {
        tracing::warn!(
            %recovery_id,
            error = %skip_error,
            "COD 退回候选持久事实不符，推后排序时间失败"
        );
    }
    Err(failure.error)
}

async fn advance_cod_return_postgres_once(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
    selected: &mut Option<Uuid>,
) -> Result<Option<RecoveryResolutionAdvance>, RecoveryCommandError> {
    let mut transaction = pool.begin_serializable().await.map_err(map_sql_error)?;

    // 无阻断与到期待复核（`send_unattributed`）的候选统一按排序时间取队头，不按有无阻断分层：
    // 分层时一条长期无阻断的坏记录（每轮报错、只被推后排序时间）会永远排在待复核记录之前。待复核
    // 记录复核后要么解除阻断继续推进，要么把 `next_attempt_at` 推后一个间隔退出候选，报错时同样
    // 被推后排序时间，不会反过来长期占住队头（不变量 5：顺序只取自持久化的时间）。
    let Some(candidate_scope) = sqlx::query(concat!(
        r#"SELECT recovery.id,
                  recovery.auction_id,
                  recovery.world_id,
                  recovery.cod_return_count,
                  recovery.cod_return_limit,
                  recovery.payment_default_at IS NOT NULL AS payment_defaulted
           FROM public.settlement_recoveries AS recovery
           WHERE "#,
        reclaim_candidate_predicate!(),
        r#"
           ORDER BY recovery.updated_at, recovery.id
           LIMIT 1"#
    ))
    .bind(now)
    .bind(SEND_UNATTRIBUTED_CODE)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(map_sql_error)?
    else {
        transaction.commit().await.map_err(map_sql_error)?;
        return Ok(None);
    };

    let candidate_id: Uuid = candidate_scope.try_get("id").map_err(map_sql_error)?;
    *selected = Some(candidate_id);
    let candidate_auction_id: Uuid =
        candidate_scope.try_get("auction_id").map_err(map_sql_error)?;
    let candidate_world_id: String = candidate_scope.try_get("world_id").map_err(map_sql_error)?;
    let candidate_return_count: i32 =
        candidate_scope.try_get("cod_return_count").map_err(map_sql_error)?;
    let candidate_return_limit: i32 =
        candidate_scope.try_get("cod_return_limit").map_err(map_sql_error)?;
    let candidate_defaulted: bool =
        candidate_scope.try_get("payment_defaulted").map_err(map_sql_error)?;
    if !(1..=10).contains(&candidate_return_limit)
        || candidate_return_count > candidate_return_limit
    {
        return Err(RecoveryCommandError::InvalidStoredResult);
    }

    // 与确认命令一致的全局锁序：先锁补偿池（需要退回卖家冲正时）、世界、拍卖，最后锁恢复记录本身。
    let pool_locked = if candidate_defaulted || candidate_return_count >= candidate_return_limit {
        crate::database::settlement::compensation_reversal::lock_pool(&mut transaction)
            .await
            .map_err(map_reversal_error)?;
        true
    } else {
        false
    };
    lock_world(&mut transaction, &candidate_world_id).await?;
    let _ = lock_auction(&mut transaction, candidate_auction_id).await?;

    let Some(candidate) = sqlx::query(concat!(
        r#"SELECT recovery.id,
                  recovery.auction_id,
                  recovery.lot_id,
                  recovery.equipment_id,
                  recovery.payment_obligation_id,
                  recovery.seller_payout_obligation_id,
                  recovery.cod_return_count,
                  recovery.cod_return_limit,
                  recovery.policy_version,
                  recovery.payment_default_at,
                  recovery.state_version,
                  recovery.blocking_code IS NOT NULL AS blocked
           FROM public.settlement_recoveries AS recovery
           WHERE recovery.id = $3
             AND "#,
        reclaim_candidate_predicate!(),
        r#"
           FOR UPDATE OF recovery"#
    ))
    .bind(now)
    .bind(SEND_UNATTRIBUTED_CODE)
    .bind(candidate_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(map_sql_error)?
    else {
        transaction.commit().await.map_err(map_sql_error)?;
        return Ok(None);
    };

    let recovery_id: Uuid = candidate.try_get("id").map_err(map_sql_error)?;
    let mut state_version: i64 = candidate.try_get("state_version").map_err(map_sql_error)?;
    let blocked: bool = candidate.try_get("blocked").map_err(map_sql_error)?;
    let payment_obligation_id: Uuid =
        candidate.try_get("payment_obligation_id").map_err(map_sql_error)?;
    let seller_payout_obligation_id: Uuid =
        candidate.try_get("seller_payout_obligation_id").map_err(map_sql_error)?;
    let cod_return_count: i32 = candidate.try_get("cod_return_count").map_err(map_sql_error)?;
    let cod_return_limit: i32 = candidate.try_get("cod_return_limit").map_err(map_sql_error)?;
    if !(1..=10).contains(&cod_return_limit) || cod_return_count > cod_return_limit {
        return Err(RecoveryCommandError::InvalidStoredResult);
    }
    // 违约的记录不再重寄：买家已错过提醒后的宽限期，原付款邮件由 Bot 召回，与达到退回上限同样
    // 收口。两次读取之间才出现的收口条件没有持有补偿池锁，按过期状态重试。
    let payment_default_at: Option<Timestamp> =
        candidate.try_get("payment_default_at").map_err(map_sql_error)?;
    let returns_to_seller = payment_default_at.is_some() || cod_return_count >= cod_return_limit;
    if returns_to_seller && !pool_locked {
        return Err(RecoveryCommandError::StaleState);
    }
    let policy_version: i32 = candidate.try_get("policy_version").map_err(map_sql_error)?;
    let auction_id: Uuid = candidate.try_get("auction_id").map_err(map_sql_error)?;
    let lot_id: Uuid = candidate.try_get("lot_id").map_err(map_sql_error)?;
    let equipment_id: Uuid = candidate.try_get("equipment_id").map_err(map_sql_error)?;

    // 原付款履约已被人工判失败的记录不进入重寄或退回卖家；各支的处理与不变量见 `admin_failed`。
    if let Some(state_version) = settle_admin_failed_payment(
        &mut transaction,
        AdminFailedCandidate {
            recovery_id,
            state_version,
            payment_obligation_id,
            returns_to_seller,
            blocked,
        },
        now,
    )
    .await?
    {
        transaction.commit().await.map_err(map_sql_error)?;
        return Ok(Some(still_reclaiming(recovery_id, state_version)));
    }

    // 重寄与退回卖家都以当前退件与 Take 为依据：原 COD 每一次可能已到达远端的发送都必须由已消费的
    // 系统退件逐一归属；与 Admin 确认同一谓词。不成立时不重寄、不撤销成交，以阻断码停下并提交；
    // 已阻断的记录归属成立时同事务解除阻断后继续，仍不成立时只推迟复核（不变量 2、4、6）。
    match (
        send_attribution(
            &mut transaction,
            SettlementObligationId::from_uuid(payment_obligation_id),
            SettlementRecoveryId::from_uuid(recovery_id),
        )
        .await?,
        blocked,
    ) {
        (SendAttribution::Attributed(_), false) => {}
        (SendAttribution::Attributed(rule), true) => {
            state_version = release_attributed_recovery(
                &mut transaction,
                recovery_id,
                state_version,
                rule,
                now,
            )
            .await?;
        }
        (SendAttribution::Blocked(blocker), false) => {
            let state_version = block_unattributed_recovery(
                &mut transaction,
                recovery_id,
                state_version,
                blocker,
                now,
            )
            .await?;
            transaction.commit().await.map_err(map_sql_error)?;
            return Ok(Some(still_reclaiming(recovery_id, state_version)));
        }
        (SendAttribution::Blocked(_), true) => {
            defer_unattributed_recheck(&mut transaction, recovery_id, state_version, now).await?;
            transaction.commit().await.map_err(map_sql_error)?;
            return Ok(Some(still_reclaiming(recovery_id, state_version)));
        }
    }

    let (stage, resolution, next_state_version) = if !returns_to_seller {
        // 冻结版本未知或截止溢出是持久事实无效：在任何写入前失败关闭，不能退化为 StaleState。
        let payment_deadline_at = recovery_payment_timeout(policy_version)
            .and_then(|timeout| now.checked_add_signed(timeout))
            .ok_or(RecoveryCommandError::InvalidStoredResult)?;
        resend_cod(
            &mut transaction,
            now,
            SettlementRecoveryId::from_uuid(recovery_id),
            SettlementObligationId::from_uuid(payment_obligation_id),
            state_version,
            payment_deadline_at,
        )
        .await?
    } else {
        return_to_seller(
            &mut transaction,
            now,
            SellerReturnContext {
                recovery_id,
                state_version,
                payment_obligation_id,
                seller_payout_obligation_id,
                auction_id,
                lot_id,
                equipment_id,
                cod_return_count,
                cod_return_limit,
                payment_default_at,
            },
        )
        .await?
    };

    transaction.commit().await.map_err(map_sql_error)?;
    Ok(Some(RecoveryResolutionAdvance {
        recovery_id: recovery_id.into(),
        stage,
        resolution,
        relisted_auction_id: None,
        relisted_lot_id: None,
        state_version: next_state_version,
        completed: stage == RecoveryStage::Completed,
    }))
}

/// 候选的持久事实不符或状态过期（推进返回 `InvalidStoredResult` / `StaleState`）时，在独立小事务里
/// 只把它的排序时间推到当前时刻：候选按 `updated_at` 升序取第一条，时间不变的坏记录会每轮排第一。
/// 阶段、阻断码与状态版本都不动（Admin 手里的期望版本仍然有效），记录下一轮排到队尾后还会被重新
/// 尝试。审计 `recovery.cod_return_skipped` 按 [`SKIP_AUDIT_INTERVAL_SECONDS`] 节流，只写错误类别
/// `category`，不含敏感值（不变量 6、8：不静默修正，只让出队头并留下可追查的事实）。
async fn skip_invalid_candidate(
    pool: &crate::database::TrackedPool<Postgres>,
    recovery_id: Uuid,
    category: &'static str,
    now: Timestamp,
) -> Result<(), RecoveryCommandError> {
    let mut transaction = pool.begin().await.map_err(map_sql_error)?;
    let touched: Option<Uuid> = sqlx::query_scalar(
        r#"UPDATE public.settlement_recoveries
           SET updated_at = GREATEST(updated_at, $2)
           WHERE id = $1 AND stage = 'reclaiming'
           RETURNING id"#,
    )
    .bind(recovery_id)
    .bind(now)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(map_sql_error)?;
    if touched.is_none() {
        transaction.commit().await.map_err(map_sql_error)?;
        return Ok(());
    }
    let recently_audited: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (
               SELECT 1
               FROM public.audit_records
               WHERE entity_type = 'settlement_recovery'
                 AND entity_id = $1
                 AND action = 'recovery.cod_return_skipped'
                 AND occurred_at > $2
           )"#,
    )
    .bind(recovery_id.to_string())
    .bind(now.checked_sub_signed(Duration::seconds(SKIP_AUDIT_INTERVAL_SECONDS)).unwrap_or(now))
    .fetch_one(&mut *transaction)
    .await
    .map_err(map_sql_error)?;
    if !recently_audited {
        insert_worker_recovery_audit(
            &mut transaction,
            recovery_id,
            "recovery.cod_return_skipped",
            now,
            json!({ "error": category }),
        )
        .await?;
    }
    transaction.commit().await.map_err(map_sql_error)
}

/// 本轮停在 `reclaiming` 的推进结果（阻断或复核后仍阻断）。
fn still_reclaiming(recovery_id: Uuid, state_version: i64) -> RecoveryResolutionAdvance {
    RecoveryResolutionAdvance {
        recovery_id: recovery_id.into(),
        stage: RecoveryStage::Reclaiming,
        resolution: None,
        relisted_auction_id: None,
        relisted_lot_id: None,
        state_version,
        completed: false,
    }
}

/// recovery 冻结的策略版本对应的付款窗口，版本表由领域持有；未知或非正版本返回 None，由调用方
/// 失败关闭。
fn recovery_payment_timeout(policy_version: i32) -> Option<Duration> {
    RecoveryPolicy::payment_timeout_for_version(u32::try_from(policy_version).ok()?)
}

#[cfg(test)]
mod tests {
    use auction_time::Duration;

    use super::recovery_payment_timeout;

    #[test]
    fn payment_window_follows_the_frozen_recovery_policy_version() {
        assert_eq!(recovery_payment_timeout(1), Some(Duration::days(7)));
        assert_eq!(recovery_payment_timeout(2), Some(Duration::hours(24)));
        for unknown in [-1, 0, 3] {
            assert_eq!(recovery_payment_timeout(unknown), None, "未知版本 {unknown} 必须失败关闭");
        }
    }
}
