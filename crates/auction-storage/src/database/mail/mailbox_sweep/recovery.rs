//! 冻结账号与精确恢复门；旧尝试、过期 owner 与重复 MID 都不能冒充当前事实。

use auction_application::delivery::{
    DeliverySendCredentialBinding, DeliverySendExpectation, DeliveryTakeExpectation,
};
use auction_application::mail::sent_list_minute_start;
use auction_domain::{DeliveryId, SettlementObligationId};
use auction_time::{TimeDelta, Timestamp};
use serde_json::Value;
use sqlx::Postgres;
use uuid::Uuid;

use super::error::RecoveryError;
use crate::database::TrackedPool;
use crate::database::TrackedTransaction as Transaction;
use crate::database::delivery::scheduler::attempts;

/// 观测 owner 先于资金和业务锁；历史发送 generation 不要求等于重启后的当前 generation。
pub(super) async fn lock_observation(
    tx: &mut Transaction<'_, Postgres>,
    expectation: &DeliverySendExpectation,
    metadata: &Value,
) -> Result<(), RecoveryError> {
    let original = expectation.credential.as_ref().ok_or(RecoveryError::Rejected)?;
    let observed: DeliverySendCredentialBinding = serde_json::from_value(
        metadata.get("observation_credential").cloned().ok_or(RecoveryError::Rejected)?,
    )
    .map_err(|_| RecoveryError::Rejected)?;
    if !expectation.validate()
        || !observed.validate()
        || observed.credential_id != original.credential_id
        || observed.credential_version != original.credential_version
    {
        return Err(RecoveryError::Rejected);
    }
    crate::lock_mail_runtime_generation(
        tx,
        &auction_application::settlement::MailRuntimeBinding {
            generation: observed.runtime_generation,
        },
    )
    .await?;
    Ok(())
}

/// Take 缺原绑定一律拒绝；同账号重启可换 generation，但本次观察必须属于当前 owner。
pub(super) async fn lock_take_observation(
    tx: &mut Transaction<'_, Postgres>,
    expectation: &DeliveryTakeExpectation,
    observed: &DeliverySendCredentialBinding,
) -> Result<(), RecoveryError> {
    let original = expectation.credential.as_ref().ok_or(RecoveryError::Rejected)?;
    if !expectation.validate()
        || !observed.validate()
        || observed.credential_id != original.credential_id
        || observed.credential_version != original.credential_version
    {
        return Err(RecoveryError::Rejected);
    }
    crate::lock_mail_runtime_generation(
        tx,
        &auction_application::settlement::MailRuntimeBinding {
            generation: observed.runtime_generation,
        },
    )
    .await?;
    Ok(())
}

/// 恢复收回 Take 的领取回执证明必须与恢复动作冻结的预期资产逐项一致：回执携带的 Credits、COD
/// 与附件、投递载荷里的同三项、以及领取前附件条目数（现金占一条）都等于动作的冻结事实。
/// 不只相信调用方的比对：任何一项不符都不写入证明（不变量 6）。调用方已锁定恢复动作与父记录。
pub(super) async fn recovery_take_assets_proven(
    tx: &mut Transaction<'_, Postgres>,
    delivery_id: Uuid,
    metadata: &Value,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.settlement_recovery_actions AS action
             JOIN public.deliveries AS delivery ON delivery.id=action.delivery_id
             WHERE action.delivery_id=$1
               AND $2::jsonb->'expected_credits'=to_jsonb(action.expected_credits)
               AND $2::jsonb->'expected_cod'=to_jsonb(action.expected_cod)
               AND $2::jsonb->'expected_attachment_ids'=to_jsonb(action.expected_attachment_ids)
               AND $2::jsonb->'receipt_attachment_count'=to_jsonb(
                   (action.expected_credits>0)::int+cardinality(action.expected_attachment_ids))
               AND COALESCE(delivery.payload->'credits','0'::jsonb)
                   =to_jsonb(action.expected_credits)
               AND COALESCE(delivery.payload->'cod','0'::jsonb)=to_jsonb(action.expected_cod)
               AND COALESCE(delivery.payload->'attachment_ids','[]'::jsonb)
                   =to_jsonb(action.expected_attachment_ids)
         )",
    )
    .bind(delivery_id)
    .bind(metadata)
    .fetch_one(&mut **tx)
    .await
}

#[derive(sqlx::FromRow)]
struct RecoveryDelivery {
    origin_kind: String,
    origin_id: String,
    recipient: String,
    world_id: String,
    payload: Value,
    fencing_version: i64,
    status: String,
    external_reference: Option<String>,
    sending_at: Option<Timestamp>,
    completed_at: Option<Timestamp>,
}

/// 调用者已经按 runtime→funding→credential→delivery 锁序持锁；None 不算新增恢复。
pub(super) async fn bind_send(
    tx: &mut Transaction<'_, Postgres>,
    delivery_id: Uuid,
    fencing_version: i64,
    mid: &str,
    metadata: &Value,
    expected: Option<&DeliverySendExpectation>,
) -> Result<Option<(String, String, Timestamp)>, RecoveryError> {
    let Some(delivery): Option<RecoveryDelivery> = sqlx::query_as(
        "SELECT origin_kind,origin_id,recipient,COALESCE(payload_world,'main') AS world_id,
                payload,fencing_version,status,external_reference,sending_at,completed_at
         FROM public.deliveries WHERE id=$1",
    )
    .bind(delivery_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    if delivery.fencing_version != fencing_version
        || delivery.payload.get("operation").and_then(Value::as_str) != Some("send")
        || metadata.get("operation").and_then(Value::as_str) != Some("send")
        || metadata.get("external_reference_proven").and_then(Value::as_bool) != Some(true)
        || metadata.get("sent_recovered").and_then(Value::as_bool) != Some(true)
        || metadata.get("recovered_mid").and_then(Value::as_str) != Some(mid)
        || metadata.get("recipient").and_then(Value::as_str) != Some(delivery.recipient.as_str())
    {
        return Ok(None);
    }
    let Some((sending_fencing_version, frozen)) =
        attempts::load_current(tx, delivery_id, fencing_version).await?
    else {
        return Ok(None);
    };
    if frozen.as_ref() != expected {
        return Ok(None);
    }
    if delivery.status != "manual_reconcile" || delivery.external_reference.is_some() {
        // 相同已提交绑定的重复观察是幂等无变化，不重复追加审计或扣款。
        return Ok(None);
    }
    let (Some(sending_at), Some(completed_at)) = (delivery.sending_at, delivery.completed_at)
    else {
        return Ok(None);
    };
    if let Some(expectation) = expected {
        if expectation.world_id != delivery.world_id
            || expectation.recipient != delivery.recipient
            || metadata.get("proof").and_then(Value::as_str) != Some("sent_recovered_frozen_v1")
            || metadata.get("sending_fencing_version").and_then(Value::as_i64)
                != Some(sending_fencing_version)
        {
            return Ok(None);
        }
        let sent_at = metadata
            .get("sent_at")
            .and_then(Value::as_str)
            .and_then(|value| Timestamp::parse_from_rfc3339(value).ok())
            .ok_or(RecoveryError::Rejected)?;
        let now: Timestamp =
            sqlx::query_scalar("SELECT clock_timestamp()").fetch_one(&mut **tx).await?;
        // 列表时间只到分钟：开始围栏按分钟起点比较，歧义检查覆盖整分钟；
        // 同内容、同凭据且时窗与该分钟重叠的任一未绑定尝试都使本次恢复失败关闭。
        let sent_minute = sent_list_minute_start(sent_at);
        if sent_minute < sent_list_minute_start(sending_at)
            || sent_at > completed_at
            || sent_at > now
            || ambiguous_attempt(
                tx,
                delivery_id,
                sending_fencing_version,
                expectation,
                Some((sent_minute, sent_minute + TimeDelta::minutes(1))),
            )
            .await?
        {
            return Ok(None);
        }
    } else {
        // 没有新身份的旧记录仅保留原安全证明；绝不把当前 key 重建成历史正文。
        let legacy_proof = match delivery.origin_kind.as_str() {
            "settlement" => Some("sent_recovered_reference_v1"),
            "mail_intake"
                if delivery.payload.get("user_key_user_id").is_none_or(Value::is_null) =>
            {
                Some("sent_recovered_notice_v1")
            }
            _ => None,
        };
        if legacy_proof.is_none() || metadata.get("proof").and_then(Value::as_str) != legacy_proof {
            return Ok(None);
        }
    }
    if !attempts::bind_sent(
        tx,
        delivery_id,
        sending_fencing_version,
        &delivery.world_id,
        mid,
        expected.is_some(),
    )
    .await?
    {
        return Ok(None);
    }
    let reference = format!("mooglemail:{}:send:{mid}", delivery.world_id);
    let completed_at = sqlx::query_scalar(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.deliveries
         SET external_reference=$2,status='succeeded',failure_code=NULL,
             completed_at=(SELECT at FROM sql_clock),updated_at=(SELECT at FROM sql_clock),
             lease_token=NULL,lease_expires_at=NULL,
             result_metadata=COALESCE(result_metadata,'{}'::jsonb)||$3::jsonb
                 || CASE WHEN $5::jsonb IS NULL THEN '{}'::jsonb
                         ELSE jsonb_build_object('send_expectation',$5::jsonb) END
         WHERE id=$1 AND fencing_version=$4 AND status='manual_reconcile'
           AND external_reference IS NULL AND payload_operation='send'
         RETURNING completed_at",
    )
    .bind(delivery_id)
    .bind(reference)
    .bind(metadata)
    .bind(fencing_version)
    .bind(expected.map(sqlx::types::Json))
    .fetch_one(&mut **tx)
    .await?;
    // 同一事务追加统一处置事实：自动恢复把原未知结果收口为成功。
    let proof = metadata.get("proof").and_then(Value::as_str).unwrap_or_default();
    crate::database::delivery::disposition::append(
        tx,
        crate::database::delivery::disposition::DeliveryDispositionFact {
            delivery_id,
            fencing_version,
            kind: auction_domain::DeliveryDispositionKind::AutoSentProof,
            source: auction_domain::DeliveryDispositionSource {
                sent_binding: Some((delivery.world_id.clone(), mid.to_owned())),
                ..Default::default()
            },
            actor_source: auction_domain::DeliveryDispositionActorSource::Worker,
            actor_id: "delivery-worker",
            reason: None,
            reason_code: Some(proof),
            detail: Some(&serde_json::json!({"proof": proof})),
            command_id: None,
            request_digest: None,
        },
    )
    .await?;
    Ok(Some((delivery.origin_kind, delivery.origin_id, completed_at)))
}

/// 全库排除相同内容、同凭据且时间重叠的未绑定尝试，不能让批次前缀抢占不唯一的 MID。
/// `sent_window` 为列表时间所在的半开分钟区间：开始于区间结束前、且在区间开始时仍未结束的尝试
/// 都可能产出该邮件。被管理员重试的旧尝试若已失去终态时窗，保守保留开放上界，不猜测远端未发送。
/// 已作废的寄售派发尝试已被系统证明没有产出邮件或草稿，不构成歧义。
pub(super) async fn ambiguous_attempt(
    tx: &mut Transaction<'_, Postgres>,
    delivery_id: Uuid,
    fencing_version: i64,
    expectation: &DeliverySendExpectation,
    sent_window: Option<(Timestamp, Timestamp)>,
) -> Result<bool, sqlx::Error> {
    // 与 Rust eq_ignore_ascii_case 同义，只折叠 ASCII；不能用受 locale 影响的 Unicode lower。
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.delivery_send_attempts other
             JOIN public.deliveries delivery ON delivery.id=other.delivery_id
             LEFT JOIN public.delivery_sent_bindings bound
                 ON bound.delivery_id=other.delivery_id AND bound.fencing_version=other.fencing_version
             WHERE (other.delivery_id,other.fencing_version)<>($1,$2)
               AND bound.delivery_id IS NULL AND other.world_id=$3
               AND NOT EXISTS (SELECT 1 FROM public.consignment_dispatch_voids void
                   WHERE void.delivery_id=other.delivery_id AND void.fence=other.fencing_version)
               AND translate(other.expectation->>'recipient','ABCDEFGHIJKLMNOPQRSTUVWXYZ','abcdefghijklmnopqrstuvwxyz') COLLATE \"C\"
                   = translate($4::jsonb->>'recipient','ABCDEFGHIJKLMNOPQRSTUVWXYZ','abcdefghijklmnopqrstuvwxyz') COLLATE \"C\"
               AND other.expectation->'body_digest'=$4::jsonb->'body_digest'
               AND other.expectation-ARRAY['credential','recipient']::text[]
                   = $4::jsonb-ARRAY['credential','recipient']::text[]
               AND other.expectation->'credential'->>'credential_id'
                   IS NOT DISTINCT FROM $4::jsonb->'credential'->>'credential_id'
               AND other.expectation->'credential'->>'credential_version'
                   IS NOT DISTINCT FROM $4::jsonb->'credential'->>'credential_version'
               AND ($5::timestamptz IS NULL OR (
                   other.sending_at<$6
                   AND (delivery.sending_at IS DISTINCT FROM other.sending_at
                        OR delivery.command_id<>other.command_id
                        OR delivery.request_digest<>other.request_digest
                        OR delivery.completed_at IS NULL OR delivery.completed_at>=$5)
               ))
         )",
    )
    .bind(delivery_id)
    .bind(fencing_version)
    .bind(&expectation.world_id)
    .bind(sqlx::types::Json(expectation))
    .bind(sent_window.map(|(start, _)| start))
    .bind(sent_window.map(|(_, end)| end))
    .fetch_one(&mut **tx)
    .await
}

/// 自动恢复和人工 Sent 证明共用原履约复位；仅恢复正常对账，不满足付款或重发资产。
/// `from_state` 由调用方按准入固定：结果未知恢复为 `manual_reconcile`，Admin 失败更正为 `failed`。
///
/// 原派发已被系统退件绑定时，邮件已经退回、收件人不会再领取：履约归退件案件所有（转人工对账、
/// 领回后代管或补寄），Sent 证明只收口投递与资金占用（unknown → spent），不再把履约改回等待
/// 领取，也不因履约已被案件推进而整体回滚——否则案件接管后原发送的未知占用再也无法收口。
pub(in crate::database) async fn resume_settlement_send(
    tx: &mut Transaction<'_, Postgres>,
    obligation_id: SettlementObligationId,
    delivery_id: DeliveryId,
    from_state: &'static str,
) -> Result<(), sqlx::Error> {
    if crate::database::settlement::returns::return_case_bound(tx, delivery_id.as_uuid()).await? {
        return Ok(());
    }
    let enqueued = sqlx::query(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.settlement_obligation_fulfillments
         SET execution_state='enqueued',state_version=state_version+1,delivery_id=$2,
             claim_token=NULL,claimed_at=NULL,claim_expires_at=NULL,
             next_attempt_at=(SELECT at FROM sql_clock),last_error_code=NULL,completed_at=NULL,
             updated_at=(SELECT at FROM sql_clock)
         WHERE obligation_id=$1 AND execution_state=$3
           AND delivery_operation='send' AND delivery_id=$2",
    )
    .bind(obligation_id.as_uuid())
    .bind(delivery_id.as_uuid())
    .bind(from_state)
    .execute(&mut **tx)
    .await?;
    if enqueued.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }
    Ok(())
}

/// 草稿没有发送时间可消歧；全库存在相同未绑定身份时保守拒绝一次性 discard 授权。
pub(super) async fn begin_discard_once(
    pool: &TrackedPool<Postgres>,
    delivery_id: Uuid,
    fencing_version: i64,
    expected: Option<&DeliverySendExpectation>,
) -> Result<bool, RecoveryError> {
    let mut tx = pool.begin_serializable().await?;
    sqlx::query("SELECT id FROM public.deliveries WHERE id=$1 FOR UPDATE")
        .bind(delivery_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((sending_fencing_version, frozen)) =
        attempts::load_current(&mut tx, delivery_id, fencing_version).await?
    else {
        tx.rollback().await?;
        return Ok(false);
    };
    if frozen.as_ref() != expected {
        tx.rollback().await?;
        return Ok(false);
    }
    if let Some(expectation) = expected
        && (expectation.credential.is_none()
            || ambiguous_attempt(&mut tx, delivery_id, sending_fencing_version, expectation, None)
                .await?)
    {
        tx.rollback().await?;
        return Ok(false);
    }
    let result = sqlx::query(
        "UPDATE public.deliveries
         SET result_metadata=COALESCE(result_metadata,'{}'::jsonb)
             || jsonb_build_object('compose_discard_attempt',
                 jsonb_build_object('started_at',clock_timestamp(),'fencing_version',$2::bigint))
         WHERE id=$1 AND fencing_version=$2 AND status='manual_reconcile'
           AND external_reference IS NULL AND payload_operation='send'
           AND sending_at IS NOT NULL AND completed_at IS NOT NULL
           AND ($3 OR (origin_kind IN ('settlement','mail_intake')
               AND COALESCE(payload_world,'main')='main'
               AND COALESCE(payload->'variables'->>'reference','')<>''))
           AND NOT EXISTS (SELECT 1 FROM public.delivery_sent_bindings
               WHERE delivery_id=$1 AND fencing_version=$4)
           AND NOT (COALESCE(result_metadata,'{}'::jsonb) ? 'compose_discard_attempt')
           AND NOT (COALESCE(result_metadata,'{}'::jsonb) ? 'compose_discard')",
    )
    .bind(delivery_id)
    .bind(fencing_version)
    .bind(expected.is_some())
    .bind(sending_fencing_version)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(result.rows_affected() == 1)
}
