//! 寄售处置工作的领取写入：寄售处置与退件 Take 两条领取共用同一判据与同一写法。
//!
//! 两条领取各自只负责“选哪一行”（互不重叠）；选中并以 `FOR UPDATE OF d SKIP LOCKED` 锁住投递后，
//! 推进 fence 与租约、绑定当前世界就绪会话登记 attempt 的写法只在这里实现一次。
//!
//! 保护不变量 4、5：领取只写持久租约与 attempt，不起写、不外写；POST 许可只由起写首次提交铸造。
//! 世界未就绪时失败关闭，整笔回滚，不推进任何持久状态；选行已按就绪过滤，这里的复核只兜底
//! 选行与领取之间就绪行变化的情形。

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, DispositionAction,
};
use auction_application::mail::DispositionWorkClaim;
use auction_time::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::disposition::manifest_from_payload;
use super::identity::parse_world;
use super::invariant_decoding;
use crate::database::consignment::commands::errors::WriteError;

/// 可领取判据：处置投递已备妥且没有有效租约（或租约已过期），持久退避时刻已到。
///
/// 只用于以 `d` 为投递别名、并在外层物化了 `sql_clock` 的领取语句。
macro_rules! disposition_claimable {
    () => {
        "d.origin_kind = 'consignment_disposition'
           AND (
               (d.status = 'prepared'
                AND (d.lease_expires_at IS NULL
                     OR d.lease_expires_at <= (SELECT at FROM sql_clock)))
               OR (d.status = 'claimed'
                   AND d.lease_expires_at <= (SELECT at FROM sql_clock))
           )
           AND COALESCE(
                 CASE WHEN pg_input_is_valid(d.payload->>'retry_at', 'timestamptz')
                      THEN (d.payload->>'retry_at')::timestamptz END,
                 '-infinity'::timestamptz) <= (SELECT at FROM sql_clock)"
    };
}
pub(crate) use disposition_claimable;

/// 世界就绪判据：与 [`claim_selected_in_tx`] 里的就绪查询必须同口径（世界、有效期、按动作取
/// `take_ready` / `return_ready`）。选行前置过滤，使未就绪世界的最老工作不占队头（不变量 6）。
///
/// 只用于以 `w` 为处置工作别名、并在外层物化了 `sql_clock` 的领取语句；`w.world_id` 只可能是
/// `main` 或 `isekai`，与 `parse_world(..).as_str()` 对合法值恒等。
macro_rules! disposition_world_ready {
    () => {
        "EXISTS (
             SELECT 1
             FROM public.consignment_mail_readiness AS r
             JOIN public.mail_evidence_sessions AS s ON s.id = r.session_id
             WHERE r.world_id = w.world_id
               AND r.valid_until > (SELECT at FROM sql_clock)
               AND CASE WHEN w.action = 'take' THEN r.take_ready ELSE r.return_ready END
           )"
    };
}
pub(crate) use disposition_world_ready;

/// 领取语句选出的列：两条领取必须原样选出这些列名，[`claim_selected_in_tx`] 按名读取。
///
/// `$1` 是租约时长（微秒，见 [`claim_lease_micros`]）。调用方须以别名 `o` 经
/// [`disposition_observation_join`] 连出工作所引的观察行，冻结主题摘要取自该行。
macro_rules! disposition_claim_columns {
    () => {
        "w.id, w.decision_id, w.delivery_id, w.action, w.expected_observation_id,
         w.manifest_digest, o.subject_digest, d.payload, d.fencing_version, d.attempt_count,
         (SELECT at FROM sql_clock) AS claimed_at,
         (SELECT at FROM sql_clock) + ($1 * interval '1 microsecond') AS lease_until"
    };
}
pub(crate) use disposition_claim_columns;

/// 工作所引观察行的内连接：按原信键与 `expected_observation_id` 定位（复合外键
/// `c4_work_observation_fk` 保证存在）。观察只追加、只读不锁；连不出时该工作不入选（失败关闭）。
///
/// 只用于以 `w` 为处置工作别名的语句，连出的观察别名为 `o`。
macro_rules! disposition_observation_join {
    () => {
        "JOIN public.mail_envelope_observations AS o
           ON o.bot_uid = w.bot_uid AND o.world_id = w.world_id
          AND o.external_mid = w.external_mid AND o.id = w.expected_observation_id"
    };
}
pub(crate) use disposition_observation_join;

/// 读出领取行里的观察主题摘要；长度不是 32 字节按不变量错误处理。
pub(crate) fn claimed_subject_digest(row: &PgRow) -> Result<[u8; 32], WriteError> {
    let subject_digest: &[u8] = row.try_get("subject_digest")?;
    <[u8; 32]>::try_from(subject_digest)
        .map_err(invariant_decoding("consignment_work_subject_digest"))
}

/// 校验领取入参并换算租约时长（微秒）；时长非正或 Worker 名为空都是调用方错误。
pub(crate) fn claim_lease_micros(
    worker_id: &str,
    now: Timestamp,
    lease_until: Timestamp,
) -> Result<i64, WriteError> {
    if worker_id.is_empty() {
        return Err(WriteError::invariant("consignment_work_claim_input"));
    }
    lease_until
        .signed_duration_since(now)
        .num_microseconds()
        .filter(|value| *value > 0)
        .ok_or_else(|| WriteError::invariant("consignment_work_claim_input"))
}

/// 在调用方事务内领取已选中并锁住的一行工作：推进 fence、租约与尝试次数，按当前世界就绪会话
/// 登记 attempt。选行已按 [`disposition_world_ready`] 过滤，此处就绪复核是失败关闭的兜底；
/// 世界未就绪时返回 `MailUnavailable`，调用方丢弃事务即整笔回滚。
pub(crate) async fn claim_selected_in_tx(
    connection: &mut PgConnection,
    row: &PgRow,
) -> Result<DispositionWorkClaim, WriteError> {
    let work_id: Uuid = row.try_get("id")?;
    let decision_id: Uuid = row.try_get("decision_id")?;
    let delivery_id: Uuid = row.try_get("delivery_id")?;
    let expected_observation_id: Uuid = row.try_get("expected_observation_id")?;
    let action = DispositionAction::parse(row.try_get("action")?)
        .ok_or_else(|| WriteError::invariant("consignment_work_action"))?;
    let manifest_digest: &[u8] = row.try_get("manifest_digest")?;
    let manifest_digest = <[u8; 32]>::try_from(manifest_digest)
        .map_err(invariant_decoding("consignment_work_manifest_digest"))?;
    let payload: serde_json::Value = row.try_get("payload")?;
    let manifest = manifest_from_payload(&payload, manifest_digest, claimed_subject_digest(row)?)?;
    let claim_token = Uuid::new_v4();
    let fencing: i64 = row.try_get("fencing_version")?;
    let attempt_count: i32 = row.try_get("attempt_count")?;
    let claimed_at: Timestamp = row.try_get("claimed_at")?;
    let lease_until: Timestamp = row.try_get("lease_until")?;
    let next_fence = fencing
        .checked_add(1)
        .ok_or_else(|| WriteError::invariant("consignment_work_fence_overflow"))?;
    let next_attempt = attempt_count
        .checked_add(1)
        .ok_or_else(|| WriteError::invariant("consignment_work_attempt_overflow"))?;
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'claimed', lease_token = $2, lease_expires_at = $3,
             fencing_version = $4, attempt_count = $5, claimed_at = $6, updated_at = $6,
             payload = payload - 'retry_at'
         WHERE id = $1
           AND (status = 'prepared'
                OR (status = 'claimed' AND lease_expires_at <= $6))",
    )
    .bind(delivery_id)
    .bind(claim_token)
    .bind(lease_until)
    .bind(next_fence)
    .bind(next_attempt)
    .bind(claimed_at)
    .execute(&mut *connection)
    .await?;
    let world = parse_world(
        &sqlx::query_scalar::<_, String>(
            "SELECT world_id FROM public.mail_disposition_work WHERE id = $1",
        )
        .bind(work_id)
        .fetch_one(&mut *connection)
        .await?,
    )?;
    let session = sqlx::query(
        "SELECT r.session_id, s.credential_id, s.credential_version, s.runtime_generation
         FROM public.consignment_mail_readiness AS r
         JOIN public.mail_evidence_sessions AS s ON s.id = r.session_id
         WHERE r.world_id = $1 AND r.valid_until > $2
           AND CASE WHEN $3 = 'take' THEN r.take_ready ELSE r.return_ready END",
    )
    .bind(world.as_str())
    .bind(claimed_at)
    .bind(action.as_str())
    .fetch_optional(&mut *connection)
    .await?;
    let Some(session) = session else {
        return Err(WriteError::Application(ConsignmentError::Deposit(
            DepositBusinessRejection::MailUnavailable,
        )));
    };
    let attempt_id = Uuid::new_v4();
    let session_id: Uuid = session.try_get("session_id")?;
    sqlx::query(
        "INSERT INTO public.mail_disposition_attempts
            (id, work_id, delivery_id, fence, credential_id, credential_version,
             runtime_generation, session_id, expected_digest, prepared_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(attempt_id)
    .bind(work_id)
    .bind(delivery_id)
    .bind(next_fence)
    .bind(session.try_get::<Uuid, _>("credential_id")?)
    .bind(session.try_get::<i64, _>("credential_version")?)
    .bind(session.try_get::<i64, _>("runtime_generation")?)
    .bind(session_id)
    .bind(manifest_digest.as_slice())
    .bind(claimed_at)
    .execute(&mut *connection)
    .await?;
    Ok(DispositionWorkClaim {
        work_id,
        final_decision_id: decision_id,
        delivery_id,
        action,
        attempt_id,
        fence: u64::try_from(next_fence).map_err(invariant_decoding("consignment_work_fence"))?,
        claim_token,
        attempt_count: u32::try_from(next_attempt)
            .map_err(invariant_decoding("consignment_work_attempt"))?,
        lease_until,
        manifest,
        expected_observation_id,
    })
}
