//! delivery终态与资金结果同事务；Sent支出，失败/未知均不释放资金。

use auction_application::delivery::{DeliverySendResult, DeliveryWorkClaim};
use auction_domain::World;
use auction_time::Timestamp;
use sqlx::Postgres;

use super::recipient::key_reply_user;
use crate::database::delivery::audit::{
    DeliveryAudit, FAIL, OUTCOME_UNKNOWN, SUCCEED, append as append_delivery_audit,
    worker_state_metadata,
};
use crate::database::repository_error;
use crate::database::settlement::funding;

pub(super) async fn succeed_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &DeliveryWorkClaim,
    result: &DeliverySendResult,
) -> Result<(), auction_application::core::RepositoryError> {
    let payload_operation = claim.payload.get("operation").and_then(serde_json::Value::as_str);
    let result_operation =
        result.result_metadata.get("operation").and_then(serde_json::Value::as_str);
    if !operation_matches(payload_operation, result_operation) {
        return Err(repository_error("delivery成功结果的操作类型与claim不一致"));
    }
    if claim.payload.get("operation").and_then(serde_json::Value::as_str) == Some("send")
        && !verified_sent_result(claim, result)
    {
        return Err(repository_error("MoogleMail send成功结果缺少完整Sent核验"));
    }
    if claim.origin_kind == "settlement"
        && result.result_metadata.get("operation").and_then(serde_json::Value::as_str)
            != Some("send")
    {
        // 旧return保留原确定动作证明门，不凭人工引用生成Sent。
        if result.result_metadata.get("operation").and_then(serde_json::Value::as_str)
            != Some("return")
            || result
                .result_metadata
                .get("external_mail_id")
                .and_then(serde_json::Value::as_str)
                .is_none()
            || result.result_metadata.get("proof").and_then(serde_json::Value::as_str)
                != Some("action_removed_or_success_page")
        {
            return Err(repository_error("结算delivery成功结果缺少动作证明"));
        }
    }
    persist(
        pool,
        claim,
        Terminal {
            status: "succeeded",
            reference: Some(&result.external_reference),
            failure: None,
            metadata: &result.result_metadata,
            audit: SUCCEED,
            preparation_rejected: false,
            funding: auction_application::settlement::FundingDeliveryOutcome::Sent,
        },
    )
    .await
}

/// 确定未开始外部写入的非法负载直接失败；不伪造发送围栏，也不释放资金责任。
pub(super) async fn reject_preparation_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &DeliveryWorkClaim,
) -> Result<(), auction_application::core::RepositoryError> {
    let metadata = serde_json::json!({
        "stage": "preflight_blocked",
        "write_started": false,
        "outcome_unknown": false,
        "failure_code": "invalid_payload",
    });
    persist(
        pool,
        claim,
        Terminal {
            status: "failed",
            reference: None,
            failure: Some("invalid_payload"),
            metadata: &metadata,
            audit: FAIL,
            preparation_rejected: true,
            funding: auction_application::settlement::FundingDeliveryOutcome::Unknown,
        },
    )
    .await
}

pub(super) async fn fail_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &DeliveryWorkClaim,
    failure_code: &str,
    outcome_unknown: bool,
    external_reference: Option<&str>,
    result_metadata: &serde_json::Value,
) -> Result<(), auction_application::core::RepositoryError> {
    persist(
        pool,
        claim,
        Terminal {
            status: if outcome_unknown { "manual_reconcile" } else { "failed" },
            reference: external_reference,
            failure: Some(failure_code),
            metadata: result_metadata,
            audit: if outcome_unknown { OUTCOME_UNKNOWN } else { FAIL },
            preparation_rejected: false,
            funding: auction_application::settlement::FundingDeliveryOutcome::Unknown,
        },
    )
    .await
}

#[derive(Clone, Copy)]
struct Terminal<'a> {
    status: &'static str,
    reference: Option<&'a str>,
    failure: Option<&'a str>,
    metadata: &'a serde_json::Value,
    audit: &'static str,
    preparation_rejected: bool,
    funding: auction_application::settlement::FundingDeliveryOutcome,
}

async fn persist(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &DeliveryWorkClaim,
    terminal: Terminal<'_>,
) -> Result<(), auction_application::core::RepositoryError> {
    crate::database::retry_serializable(
        pool,
        auction_observability::DatabaseTransactionOwner::DeliveryOutcome,
        OutcomeError::retryable,
        || persist_once(pool, claim, &terminal),
    )
    .await
    .map_err(|error| {
        error.log_discarded("delivery 终态未确定写入");
        repository_error("delivery终态未确定写入，保留资金占用并核对原记录")
    })
}

async fn persist_once(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &DeliveryWorkClaim,
    terminal: &Terminal<'_>,
) -> Result<(), OutcomeError> {
    let mut tx = pool.begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE").await?;
    // 无远端身份也只能使用持久关联，frozen/spent/returned均不能丢失绑定。
    let account = funding::lock_funded_delivery_account(&mut tx, claim.delivery_id).await?;
    let status: String =
        sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id=$1 FOR UPDATE")
            .bind(claim.delivery_id)
            .fetch_one(&mut *tx)
            .await?;
    let mut terminal = *terminal;
    let recipient_renamed = terminal.failure == Some("preflight_blocked")
        && terminal.metadata.get("preflight_reason").and_then(serde_json::Value::as_str)
            == Some("recipient_renamed");
    let mut preflight_metadata;
    if recipient_renamed {
        if terminal.status != "failed"
            || terminal.reference.is_some()
            || terminal.metadata.get("stage").and_then(serde_json::Value::as_str)
                != Some("preflight_blocked")
            || terminal.metadata.get("write_started").and_then(serde_json::Value::as_bool)
                != Some(false)
            || terminal.metadata.get("reason_code").is_some()
            || key_reply_user(&claim.origin_kind, &claim.payload).is_none()
            || account.is_some()
        {
            return Err(OutcomeError::Rejected);
        }
        if status == "claimed" {
            // 围栏前的拒绝沿用旧版 invalid_payload 终态，保留真实的 claimed 时间，不伪造 sending。
            preflight_metadata = terminal.metadata.clone();
            preflight_metadata["failure_code"] = "invalid_payload".into();
            terminal.failure = Some("invalid_payload");
            terminal.preparation_rejected = true;
            terminal.metadata = &preflight_metadata;
        }
    }
    let mut panic_metadata;
    if terminal.failure == Some("task_panic") && status == "claimed" {
        // 数据库仍为 claimed 才能证明尚未外写；sending 或提交未知一律保留人工核对。
        panic_metadata = terminal.metadata.clone();
        panic_metadata["stage"] = serde_json::json!("preflight_blocked");
        panic_metadata["failure_code"] = serde_json::json!("task_panic");
        panic_metadata["write_started"] = serde_json::json!(false);
        panic_metadata["outcome_unknown"] = serde_json::json!(false);
        terminal.status = "failed";
        terminal.audit = FAIL;
        terminal.preparation_rejected = true;
        terminal.metadata = &panic_metadata;
    }
    if terminal.audit == SUCCEED
        && claim.payload.get("operation").and_then(serde_json::Value::as_str) == Some("send")
    {
        let expectation = super::attempts::load(&mut tx, claim.delivery_id, claim.fencing_version)
            .await?
            .ok_or(OutcomeError::Rejected)?;
        if !super::attempts::matches_claim(claim, Some(&expectation))
            || !super::attempts::matches_proof(
                terminal.metadata,
                &expectation,
                claim.fencing_version,
            )
        {
            return Err(OutcomeError::Rejected);
        }
        let prefix = format!("mooglemail:{}:send:", expectation.world_id);
        let mid = terminal
            .reference
            .and_then(|reference| reference.strip_prefix(&prefix))
            .ok_or(OutcomeError::Rejected)?;
        if !super::attempts::bind_sent(
            &mut tx,
            claim.delivery_id,
            claim.fencing_version,
            &expectation.world_id,
            mid,
            true,
        )
        .await?
        {
            return Err(OutcomeError::Rejected);
        }
        // 提交应答丢失后的同一事实重放允许成功，但不重新扣资金或追加成功审计；
        // 重放比对忽略自动维护动态合并的 `sweep_retries` 字段。
        let repeated: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM public.deliveries
             WHERE id=$1 AND status='succeeded' AND fencing_version=$2
               AND command_id=$3 AND request_digest=$4 AND origin_kind=$5 AND origin_id=$6
               AND recipient=$7 AND payload=$8 AND external_reference=$9
               AND (result_metadata - 'sweep_retries') = ($10::jsonb - 'sweep_retries'))",
        )
        .bind(claim.delivery_id)
        .bind(claim.fencing_version)
        .bind(claim.command_id)
        .bind(claim.request_hash.as_bytes().as_slice())
        .bind(&claim.origin_kind)
        .bind(&claim.origin_id)
        .bind(&claim.recipient)
        .bind(&claim.payload)
        .bind(terminal.reference)
        .bind(terminal.metadata)
        .fetch_one(&mut *tx)
        .await?;
        if repeated {
            tx.rollback().await?;
            return Ok(());
        }
    }
    // 传输结果替换旧证明，但必须保留自动维护已消费的重排预算及其原始 JSON 类型。
    let completed_at = sqlx::query_scalar::<_, Timestamp>(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.deliveries SET status=$2,lease_token=NULL,lease_expires_at=NULL,
         completed_at=(SELECT at FROM sql_clock),external_reference=$3,failure_code=$4,
         result_metadata=$5::jsonb || CASE WHEN result_metadata ? 'sweep_retries'
             THEN jsonb_build_object('sweep_retries',result_metadata->'sweep_retries')
             ELSE '{}'::jsonb END,
         updated_at=(SELECT at FROM sql_clock)
         WHERE id=$1 AND status=$14 AND lease_token=$6 AND fencing_version=$7
         AND lease_expires_at>(SELECT at FROM sql_clock)
         AND command_id=$8 AND request_digest=$9 AND origin_kind=$10 AND origin_id=$11
         AND recipient=$12 AND payload=$13
         AND (NOT $15 OR (sending_at IS NULL AND external_reference IS NULL))
         RETURNING completed_at",
    )
    .bind(claim.delivery_id)
    .bind(terminal.status)
    .bind(terminal.reference)
    .bind(terminal.failure)
    .bind(terminal.metadata)
    .bind(claim.lease_token)
    .bind(claim.fencing_version)
    .bind(claim.command_id)
    .bind(claim.request_hash.as_bytes().as_slice())
    .bind(&claim.origin_kind)
    .bind(&claim.origin_id)
    .bind(&claim.recipient)
    .bind(&claim.payload)
    .bind(if terminal.preparation_rejected { "claimed" } else { "sending" })
    .bind(terminal.preparation_rejected)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(OutcomeError::Rejected)?;
    if !terminal.preparation_rejected
        && let Some(account) = account
    {
        funding::finish_funded_delivery(&mut tx, &account, claim.delivery_id, terminal.funding)
            .await?;
    }
    let request_id = claim.command_id.to_string();
    let mut audit_metadata = worker_state_metadata(
        terminal.status,
        claim.fencing_version,
        claim.attempt_count,
        terminal.failure,
    );
    if terminal.preparation_rejected {
        audit_metadata["preflight_blocked"] = serde_json::json!(true);
        audit_metadata["write_started"] = serde_json::json!(false);
        audit_metadata["outcome_unknown"] = serde_json::json!(false);
    }
    if recipient_renamed {
        audit_metadata["preflight_reason"] = "recipient_renamed".into();
        audit_metadata["write_started"] = false.into();
        audit_metadata["outcome_unknown"] = false.into();
    }
    append_delivery_audit(
        &mut tx,
        DeliveryAudit {
            occurred_at: completed_at,
            actor_type: "worker",
            actor_id: "delivery-worker",
            action: terminal.audit,
            delivery_id: claim.delivery_id,
            request_id: Some(&request_id),
            source: "worker",
            metadata: audit_metadata,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// 各资金终态runner保留SQLSTATE/B分类直到最外层，不匹配错误字符串。
pub(super) enum OutcomeError {
    Sqlx(sqlx::Error),
    Funding(auction_application::settlement::FundingError),
    Rejected,
}
impl OutcomeError {
    /// 重试结果被收成固定错误前记录安全分类：SQL 错误只记安全投影，资金错误只记闭集分类。
    pub(super) fn log_discarded(&self, context: &'static str) {
        match self {
            Self::Sqlx(error) => {
                crate::database::log_discarded_sql_error(error, "delivery_outcome", context);
            }
            Self::Funding(error) => {
                tracing::warn!(safe_kind = error.safe_kind(), context, "delivery 资金写入失败");
            }
            Self::Rejected => tracing::warn!(context, "delivery 终态写入被持久事实拒绝"),
        }
    }
}
impl From<sqlx::Error> for OutcomeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Sqlx(error)
    }
}
impl From<auction_application::settlement::FundingError> for OutcomeError {
    fn from(error: auction_application::settlement::FundingError) -> Self {
        Self::Funding(error)
    }
}
impl OutcomeError {
    pub(super) fn retryable(&self) -> bool {
        match self {
            Self::Sqlx(error) => crate::database::observed_serialization_conflict(error),
            Self::Funding(auction_application::settlement::FundingError::SerializationConflict) => {
                true
            }
            _ => false,
        }
    }
}

fn verified_sent_result(claim: &DeliveryWorkClaim, result: &DeliverySendResult) -> bool {
    let Some(world) = claim
        .payload
        .get("world")
        .and_then(serde_json::Value::as_str)
        .filter(|world| World::is_code(world))
    else {
        return false;
    };
    let prefix = format!("mooglemail:{world}:send:");
    let Some(mail_id) = result.external_reference.strip_prefix(&prefix) else {
        return false;
    };
    auction_domain::valid_text(mail_id, 256)
        && result.result_metadata.get("operation").and_then(serde_json::Value::as_str)
            == Some("send")
        && result
            .result_metadata
            .get("external_reference_proven")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        && result.result_metadata.get("sent_verified").and_then(serde_json::Value::as_bool)
            == Some(true)
        && result.result_metadata.get("proof").and_then(serde_json::Value::as_str)
            == Some("sent_exact_payload_v1")
}

/// 成功结果必须描述显式支持的冻结操作并与 claim 完全一致。缺失或未知的载荷操作一律失败
/// 关闭：否则结果元数据自称 `send` 就能跳过 Send/旧 Return 证明，把资金推进到 `Sent`。
fn operation_matches(payload_operation: Option<&str>, result_operation: Option<&str>) -> bool {
    match payload_operation {
        Some(operation @ ("send" | "take" | "return")) => result_operation == Some(operation),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::operation_matches;

    #[test]
    fn success_requires_an_explicit_matching_operation() {
        for operation in ["send", "take", "return"] {
            assert!(operation_matches(Some(operation), Some(operation)));
            assert!(!operation_matches(Some(operation), None));
            assert!(!operation_matches(Some(operation), Some("other")));
        }
        for unsupported in ["", "forward", "SEND"] {
            assert!(!operation_matches(Some(unsupported), Some("send")), "{unsupported}");
        }
        assert!(!operation_matches(None, Some("send")), "缺失冻结操作不能借结果元数据冒充 Send");
        assert!(!operation_matches(None, None), "缺失操作始终失败关闭");
    }
}
