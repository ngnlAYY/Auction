//! 寄售派发轮的残留草稿：候选读口、按 fence 的一次性丢弃围栏，以及丢弃确认后的记录与作废分流。
//!
//! 保护不变量 4、5、6：停在 `sending` 的寄售轮只参加“草稿匹配与丢弃”，不进入通用 Sent 恢复、重排或
//! 重发；状态变化只经派发作废写端（原件腿作废这次起写，现金腿只记观察）。候选与围栏都要求投递租约
//! 已过期超过旧写请求的最长在途时间、当前 fence 没有 Sent 绑定也未作废、起写不早于作废表迁移的登记
//! 时刻（存量行不参加自动动作）。围栏按 fence 计一次：提交后的任何超时、取消或崩溃都不重新授权。

use auction_application::consignment::COMPOSE_DISCARD_VOID_GRACE_SECONDS;
use auction_application::core::ApplicationError;
use auction_application::delivery::DeliverySendExpectation;
use auction_application::mail::MoogleMailboxUnprovenSend;
use auction_time::Timestamp;
use serde_json::Value;
use sqlx::Postgres;
use uuid::Uuid;

use super::error::RecoveryError;
use super::recovery::ambiguous_attempt;
use crate::database::DatabaseStore;
use crate::database::SqlContext;
use crate::database::TrackedPool;
use crate::database::consignment::dispatch::{
    ComposeDiscardRecord, DISPATCH_VOID_SCHEMA_VERSION, void_after_compose_discard,
};
use crate::database::delivery::scheduler::attempts;
use crate::database::storage_error;

/// 候选与围栏共用的条件（别名 `d` 为投递、`attempt` 为当前 fence 的寄售尝试）：`$3` 为过租余量秒数，
/// `$4` 为作废表迁移版本。迁移登记行不存在时闸门比较为 NULL，结果为空集（失败关闭）。
macro_rules! stuck_sending_round {
    () => {
        "d.status = 'sending' AND d.payload_operation = 'send'
           AND d.external_reference IS NULL AND d.sending_at IS NOT NULL
           AND d.lease_expires_at <= clock_timestamp() - make_interval(secs => $3)
           AND attempt.started_at >= (
               SELECT gate.recorded_at FROM public.schema_migration_compatibility AS gate
               WHERE gate.version = $4)
           AND NOT EXISTS (
               SELECT 1 FROM public.delivery_sent_bindings AS sent
               WHERE sent.delivery_id = d.id AND sent.fencing_version = d.fencing_version)
           AND NOT EXISTS (
               SELECT 1 FROM public.consignment_dispatch_voids AS void
               WHERE void.delivery_id = d.id AND void.fence = d.fencing_version)
           AND COALESCE(
                   (d.result_metadata -> 'compose_discard_attempt' ->> 'fencing_version')::bigint,
                   0) <> d.fencing_version "
    };
}

/// 该 `(投递, fence)` 是否归寄售草稿路径处理：有寄售派发尝试，且投递不在通用巡检负责的
/// `manual_reconcile`。围栏与记录按它分流；两条路径各自在行锁下复核准入，分流读取不构成授权。
pub(super) async fn is_dispatch_round(
    pool: &TrackedPool<Postgres>,
    delivery_id: Uuid,
    fencing_version: i64,
) -> Result<bool, ApplicationError> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.consignment_dispatch_attempts AS attempt
             JOIN public.deliveries AS d ON d.id = attempt.delivery_id
             WHERE attempt.delivery_id = $1 AND attempt.fence = $2
               AND d.status <> 'manual_reconcile')",
    )
    .bind(delivery_id)
    .bind(fencing_version)
    .fetch_one(pool)
    .await
    .sql_context("寄售草稿分流查询失败")
}

#[derive(sqlx::FromRow)]
struct DraftCandidateRow {
    delivery_id: Uuid,
    origin_kind: String,
    recipient: String,
    fencing_version: i64,
    sending_at: Timestamp,
    expectation: Value,
}

/// 可参加草稿匹配的寄售派发轮，按起写时刻排序。只给出冻结身份，其余字段取保守值：没有业务
/// reference、没有附件清单，不能被通用匹配或 Sent 恢复使用。
pub(super) async fn candidates(
    pool: &TrackedPool<Postgres>,
    world_id: &str,
    limit: i64,
) -> Result<Vec<MoogleMailboxUnprovenSend>, ApplicationError> {
    let rows: Vec<DraftCandidateRow> = sqlx::query_as(concat!(
        "SELECT d.id AS delivery_id, d.origin_kind, d.recipient, d.fencing_version, d.sending_at,
                send.expectation
         FROM public.deliveries AS d
         JOIN public.consignment_dispatch_attempts AS attempt
           ON attempt.delivery_id = d.id AND attempt.fence = d.fencing_version
         JOIN public.delivery_send_attempts AS send
           ON send.delivery_id = d.id AND send.fencing_version = d.fencing_version
         WHERE COALESCE(d.payload_world, 'main') = $1 AND ",
        stuck_sending_round!(),
        "ORDER BY d.sending_at, d.id LIMIT $2",
    ))
    .bind(world_id)
    .bind(limit)
    .bind(COMPOSE_DISCARD_VOID_GRACE_SECONDS as f64)
    .bind(DISPATCH_VOID_SCHEMA_VERSION)
    .fetch_all(pool)
    .await
    .sql_context("寄售草稿候选查询失败")?;
    Ok(rows.into_iter().filter_map(|row| decode(world_id, row)).collect())
}

/// 冻结身份不可解析、不合规或与投递行不一致的行不是候选（失败关闭，不阻断其余候选）。
fn decode(world_id: &str, row: DraftCandidateRow) -> Option<MoogleMailboxUnprovenSend> {
    let frozen: DeliverySendExpectation = serde_json::from_value(row.expectation).ok()?;
    if !frozen.validate()
        || frozen.world_id != world_id
        || frozen.recipient != row.recipient
        || frozen.credential.is_none()
    {
        return None;
    }
    Some(MoogleMailboxUnprovenSend {
        delivery_id: row.delivery_id,
        fencing_version: row.fencing_version,
        sending_fencing_version: row.fencing_version,
        origin_kind: row.origin_kind,
        world_id: world_id.to_owned(),
        recipient: row.recipient,
        cod: frozen.cod,
        credits: frozen.credits,
        inbound_mail_id: String::new(),
        result_code: None,
        user_key_user_id: None,
        sending_at: row.sending_at,
        // 结果未知的寄售轮没有终态时刻；本候选不参加按时窗的 Sent 恢复。
        outcome_recorded_at: row.sending_at,
        operation: "send".to_owned(),
        attachment_ids: Vec::new(),
        sweep_retries: 0,
        reference: String::new(),
        template: String::new(),
        send_expectation: Some(frozen),
        take_expectation: None,
        return_take: None,
    })
}

/// 寄售轮的一次性丢弃围栏；仅明确中止的序列化冲突重试，提交未知不重放。
pub(super) async fn begin_discard(
    pool: &TrackedPool<Postgres>,
    delivery_id: Uuid,
    fencing_version: i64,
    expectation: Option<&DeliverySendExpectation>,
) -> Result<bool, ApplicationError> {
    // 寄售起写必带冻结身份；没有身份就没有可核对的草稿归属。
    let Some(expectation) = expectation else {
        return Ok(false);
    };
    crate::database::retry_serializable(
        pool,
        auction_observability::DatabaseTransactionOwner::MailboxSweep,
        RecoveryError::retryable,
        || begin_discard_once(pool, delivery_id, fencing_version, expectation),
    )
    .await
    .map_err(|error| error.into_application_error("寄售草稿丢弃围栏提交未确认"))
}

/// 先锁投递行，核对冻结身份仍是当前 fence 的这次起写、带持久凭据，且全库没有同身份的其他未绑定
/// 未作废尝试（草稿没有发送时间可消歧）；再以单条 UPDATE 复核候选条件并写入本 fence 的标记。
/// 标记直接覆盖旧 fence 的值：投递只能经作废离开一个 fence，被覆盖标记的结果已在作废行与投递审计里。
async fn begin_discard_once(
    pool: &TrackedPool<Postgres>,
    delivery_id: Uuid,
    fencing_version: i64,
    expected: &DeliverySendExpectation,
) -> Result<bool, RecoveryError> {
    let mut tx = pool.begin_serializable().await?;
    sqlx::query("SELECT id FROM public.deliveries WHERE id=$1 FOR UPDATE")
        .bind(delivery_id)
        .fetch_optional(&mut *tx)
        .await?;
    let current = attempts::load_current(&mut tx, delivery_id, fencing_version).await?;
    let identity_holds = matches!(
        &current,
        Some((sending_fencing_version, Some(frozen)))
            if *sending_fencing_version == fencing_version && frozen == expected
    );
    if !identity_holds
        || expected.credential.is_none()
        || ambiguous_attempt(&mut tx, delivery_id, fencing_version, expected, None).await?
    {
        tx.rollback().await?;
        return Ok(false);
    }
    let result = sqlx::query(concat!(
        "UPDATE public.deliveries AS d
         SET result_metadata = COALESCE(d.result_metadata, '{}'::jsonb)
             || jsonb_build_object('compose_discard_attempt',
                 jsonb_build_object('started_at', clock_timestamp(),
                                    'fencing_version', $2::bigint))
         FROM public.consignment_dispatch_attempts AS attempt
         WHERE d.id = $1 AND d.fencing_version = $2
           AND attempt.delivery_id = d.id AND attempt.fence = d.fencing_version
           AND ",
        stuck_sending_round!(),
    ))
    .bind(delivery_id)
    .bind(fencing_version)
    .bind(COMPOSE_DISCARD_VOID_GRACE_SECONDS as f64)
    .bind(DISPATCH_VOID_SCHEMA_VERSION)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(result.rows_affected() == 1)
}

/// 本次 POST 确认丢弃之后：同一事务记录观察，并作废原件腿的这次起写（现金腿只记观察）。
/// 同一 `(投递, fence)` 的重复调用落在同一条作废命令上，返回原事实（不变量 1）；准入不成立是确定
/// 拒绝，这里一律报错，由调用方有界重试后转人工，不静默当作已记录（不变量 6）。
pub(super) async fn record_discard(
    store: &DatabaseStore,
    delivery_id: Uuid,
    fencing_version: i64,
    observation: &Value,
) -> Result<(), ApplicationError> {
    match void_after_compose_discard(store, delivery_id, fencing_version, observation).await {
        Ok(ComposeDiscardRecord::Voided { escalated }) => {
            tracing::info!(
                code = "compose_discard_voided",
                %delivery_id,
                fencing_version,
                escalated,
                "寄售原件腿的残留草稿已确认丢弃，这次起写已作废"
            );
            Ok(())
        }
        Ok(ComposeDiscardRecord::ObservedOnly) => Ok(()),
        Err(error) => {
            tracing::warn!(
                code = "compose_discard_record_rejected",
                %delivery_id,
                fencing_version,
                reason = %error,
                "寄售草稿丢弃记录未写入"
            );
            Err(storage_error("寄售草稿丢弃记录未确认"))
        }
    }
}
