//! Admin 投递详情使用当前 fence 上的准入事实，提交仍在原事务内锁验。

use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminGuardBlocker, DeliveryAdminGuardSnapshot,
    DeliveryAdminSnapshot,
};
use auction_domain::{
    DeliveryAcknowledgementFacts, FulfillmentExecutionState, validate_acknowledgement,
};
use auction_time::Timestamp;
use serde_json::Value;
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::EXTERNAL_RECOVERY_PAYLOAD_QUARANTINE_FAILURE_CODE;
use crate::database::EXTERNAL_RECOVERY_QUARANTINE_FAILURE_CODE;
use crate::database::RowField;
use crate::database::TrackedTransaction as Transaction;
use crate::database::consignment::dispatch::SENT_AFTER_VOID_CODE;
use crate::database::consignment::recovery::{evidence_command_sql, evidence_commanded};
use crate::database::delivery::scheduler::recipient::{binding_matches, key_reply_user};
use crate::database::mail::delivery::disposition::mail_handed_over;
use crate::database::recovery::commands::reset_after_delivery_retry;
use crate::database::settlement::fulfillment::{
    recovery_allows_execution_now, recovery_owns_return_sql,
};

pub(super) async fn key_recipient_renamed(
    transaction: &mut Transaction<'_, Postgres>,
    delivery: &DeliveryAdminSnapshot,
    payload: &Value,
    lock: bool,
) -> Result<bool, sqlx::Error> {
    let Some(user_id) = key_reply_user(&delivery.origin_kind, payload) else {
        return Ok(false);
    };
    Ok(!binding_matches(transaction, user_id, &delivery.recipient, lock).await?)
}

pub(super) async fn permanently_retired(
    transaction: &mut Transaction<'_, Postgres>,
    delivery: &DeliveryAdminSnapshot,
) -> Result<bool, sqlx::Error> {
    // 已验证的预检退役是持久结论；旧名重新出现也不能恢复冻结收件人的旧投递。
    if delivery.retirement_reason.is_some() {
        return Ok(true);
    }
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.settlement_legacy_self_reconciliations WHERE delivery_id=$1)
          OR EXISTS(SELECT 1 FROM public.settlement_equipment_losses WHERE delivery_id=$1)",
    )
    .bind(delivery.id)
    .fetch_one(&mut **transaction)
    .await
}

pub(super) async fn settlement_fulfillment_state(
    transaction: &mut Transaction<'_, Postgres>,
    delivery_id: Uuid,
    lock: bool,
) -> Result<Option<FulfillmentExecutionState>, sqlx::Error> {
    // 命令持有投递锁后才锁履约，和履约、退件及恢复写入方使用同一锁序。
    let query = if lock {
        "SELECT execution_state FROM public.settlement_obligation_fulfillments WHERE delivery_id = $1 FOR UPDATE"
    } else {
        "SELECT execution_state FROM public.settlement_obligation_fulfillments WHERE delivery_id = $1"
    };
    let row = sqlx::query(query).bind(delivery_id).fetch_optional(&mut **transaction).await?;
    row.map(|row| row.try_named("execution_state", FulfillmentExecutionState::from_name))
        .transpose()
}

pub(super) async fn read_guard(
    transaction: &mut Transaction<'_, Postgres>,
    delivery: &DeliveryAdminSnapshot,
    payload: &Value,
    result_metadata: &Value,
    command_snapshot_readable: bool,
) -> Result<(DeliveryAdminGuardSnapshot, Option<DeliveryAdminGuardBlocker>), sqlx::Error> {
    let (funded_delivery, disposed) = sqlx::query_as(
        r#"SELECT EXISTS(SELECT 1 FROM public.settlement_funding_allocations WHERE delivery_id=$1)
                  OR EXISTS(SELECT 1 FROM public.settlement_funding_delivery_bindings WHERE delivery_id=$1)
                  OR EXISTS(SELECT 1 FROM public.settlement_funding_returns WHERE delivery_id=$1),
                  EXISTS(SELECT 1 FROM public.delivery_dispositions
                         WHERE delivery_id=$1 AND fencing_version=$2 AND resolves_alert)"#,
    )
    .bind(delivery.id)
    .bind(delivery.fencing_version)
    .fetch_one(&mut **transaction)
    .await?;
    let fulfillment_state = settlement_fulfillment_state(transaction, delivery.id, false).await?;
    let acknowledge = acknowledge_blocker(delivery, payload, disposed, fulfillment_state.is_some());
    let guard = DeliveryAdminGuardSnapshot {
        action: DeliveryAdminAction::Release,
        expected_fencing_version: delivery.fencing_version,
        fencing_version: delivery.fencing_version,
        status: delivery.status,
        reason_code: delivery.reason_code.clone(),
        has_sending_fence: delivery.sending_at.is_some(),
        origin_kind: delivery.origin_kind.clone(),
        payload_operation: payload.get("operation").and_then(Value::as_str).map(str::to_owned),
        sent_reference_sighted: result_metadata.get("sent_reference_sighting").is_some(),
        funded_delivery,
        command_snapshot_readable,
        retired: permanently_retired(transaction, delivery).await?,
        lot_eligible: Some(
            crate::database::lot_watch::delivery_eligible(transaction, delivery.id).await?,
        ),
        settlement_eligible: settlement_eligible(transaction, delivery).await?,
        settlement_fulfillment_state: fulfillment_state,
        has_reconcile_reference: false,
        mail_handed_over: mail_handed_over(transaction, delivery.id).await?,
        recipient_renamed: key_recipient_renamed(transaction, delivery, payload, false).await?,
        recovery_retry_eligible: reset_after_delivery_retry(transaction, delivery.id)
            .await?
            .eligible(),
        external_quarantined: external_quarantined(transaction, delivery).await?,
        recovery_owns_return: match settlement_obligation_id(
            &delivery.origin_kind,
            &delivery.origin_id,
        ) {
            Some(obligation_id) => recovery_owns_return(transaction, obligation_id).await?,
            None => false,
        },
    };
    Ok((guard, acknowledge))
}

/// 外部恢复核对凭 Sent 中的匹配邮件隔离的投递：失败码是两个隔离码之一，且存在同事务写入的隔离
/// 事实。未找到唯一匹配的 `external_recovery_unresolved_send` 不写隔离事实，不在此列。
///
/// 隔离写入把失败码、`manual_reconcile` 与隔离事实放在同一事务；任何使投递离开该状态的动作都会
/// 改写失败码，所以失败码仍在即表示当前 fence 仍是隔离结论。调用方在提交路径上已持有投递行锁。
///
/// 寄售轮投递另有一种同等事实：已作废尝试收到过迟到证据（履约上的标记或命令账本里的证据命令，见
/// [`late_void_evidence`]）。两者都表示“可能已经寄出”，预览与提交共用本函数，由守卫统一按
/// `SentSighted` 拒绝重试、对账重试与判失败；Release 不看这项事实。
pub(super) async fn external_quarantined(
    transaction: &mut Transaction<'_, Postgres>,
    delivery: &DeliveryAdminSnapshot,
) -> Result<bool, sqlx::Error> {
    if late_void_evidence(transaction, delivery.id).await? {
        return Ok(true);
    }
    if !matches!(
        delivery.failure_code.as_deref(),
        Some(
            EXTERNAL_RECOVERY_QUARANTINE_FAILURE_CODE
                | EXTERNAL_RECOVERY_PAYLOAD_QUARANTINE_FAILURE_CODE
        )
    ) {
        return Ok(false);
    }
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.delivery_external_quarantines WHERE delivery_id = $1)",
    )
    .bind(delivery.id)
    .fetch_one(&mut **transaction)
    .await
}

/// 本投递已作废的寄售尝试是否收到过迟到证据。两种持久痕迹任一成立即为真：
/// - 履约因迟到证据停在人工核对（`manual_reconcile` / `consignment_dispatch_sent_after_void`）；
/// - 命令账本里有指向本投递已作废尝试的 `record_evidence` 命令，不论结果码。履约已因作废上限
///   转人工、或投递正以更高围栏 `sending` 时，迟到证据只留下账本里的一条拒绝行、不改履约行；
///   口径与季末退款的“从未寄出”判据共用（`evidence_command_sql`）。
///
/// 保护不变量 4、6：系统见过那次作废起写的寄出证据，外部结果未知，不允许由人工动作把履约改回
/// `enqueued` 重新派发，也不允许判为未发。履约标记只由寄售证据事务写入，任何使履约离开人工核对的
/// 写入都会改写状态或清掉失败码，所以两者同在即表示结论仍然有效；账本只追加，证据事实不随履约或
/// 投递状态消失，所以账本条件不看履约状态。只读，不写任何表；提交路径在读取前已锁住投递行与履约行。
///
/// 只在单个投递的详情守卫与动作提交时求值，不在投递列表逐行求值。没有作废行的投递（非寄售轮或
/// 从未作废）只多一次按 `(delivery_id, fence)` 唯一索引的探查，不扫账本。
async fn late_void_evidence(
    transaction: &mut Transaction<'_, Postgres>,
    delivery_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let marked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.settlement_obligation_fulfillments
                       WHERE delivery_id = $1
                         AND execution_state = 'manual_reconcile'
                         AND last_error_code = $2)",
    )
    .bind(delivery_id)
    .bind(SENT_AFTER_VOID_CODE)
    .fetch_one(&mut **transaction)
    .await?;
    if marked {
        return Ok(true);
    }
    // 账本时刻下界：本投递及其派发轮的最早建立时刻再留一天余量（尝试 ID 由投递与围栏派生，投递
    // 建立之前没有人能指向它）；没有作废行时为空，不扫账本。
    let since: Option<Timestamp> = sqlx::query_scalar(
        "SELECT min(LEAST(round_row.created_at, delivery.created_at)) - interval '1 day'
         FROM public.consignment_dispatch_voids AS void
         JOIN public.consignment_dispatch_rounds AS round_row
           ON round_row.delivery_id = void.delivery_id
         JOIN public.deliveries AS delivery ON delivery.id = void.delivery_id
         WHERE void.delivery_id = $1",
    )
    .bind(delivery_id)
    .fetch_one(&mut **transaction)
    .await?;
    let Some(since) = since else {
        return Ok(false);
    };
    evidence_commanded(
        transaction,
        evidence_command_sql!(
            "SELECT void.attempt_id FROM public.consignment_dispatch_voids AS void
             WHERE void.delivery_id = $1"
        ),
        delivery_id,
        since,
    )
    .await
}

/// 结算来源投递的规范义务 UUID；其它来源或无法解析的来源没有可归属的恢复记录。
fn settlement_obligation_id(origin_kind: &str, origin_id: &str) -> Option<Uuid> {
    if origin_kind != "settlement" {
        return None;
    }
    Uuid::parse_str(origin_id)
        .ok()
        .filter(|id| !id.is_nil() && id.hyphenated().to_string() == origin_id)
}

async fn recovery_owns_return(
    transaction: &mut Transaction<'_, Postgres>,
    obligation_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!("SELECT ", recovery_owns_return_sql!("$1")))
        .bind(obligation_id)
        .fetch_one(&mut **transaction)
        .await
}

/// Admin 判失败之前，在恢复记录行锁内判断恢复流程是否已接管本结算投递的义务被退回的邮件。
///
/// 保护不变量 2：退件入账（消费退件、置 `reclaiming`）与收回证明的写入方都先锁同一恢复记录，
/// 所以判失败与退件入账在该行上串行；入账先提交时本事务因并发更新重试并读到接管事实，判失败先
/// 提交时退件按“已判失败”的组合由恢复流程处理。调用方已取得资金锁前缀、尚未锁投递行，锁序与
/// `lock_settlement_delivery_eligibility` 一致（恢复记录按 UUID 序，先于投递与履约）。非结算来源、
/// 无法解析的来源或不存在的投递不加锁并返回假。
pub(super) async fn lock_recovery_owned_return(
    transaction: &mut Transaction<'_, Postgres>,
    delivery_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let origin: Option<(String, String)> =
        sqlx::query_as("SELECT origin_kind, origin_id FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .fetch_optional(&mut **transaction)
            .await?;
    let Some(obligation_id) = origin
        .and_then(|(origin_kind, origin_id)| settlement_obligation_id(&origin_kind, &origin_id))
    else {
        return Ok(false);
    };
    sqlx::query(
        r#"SELECT id
           FROM public.settlement_recoveries
           WHERE $1 IN (payment_obligation_id, equipment_obligation_id,
                        seller_payout_obligation_id, buyer_refund_obligation_id)
           ORDER BY id
           FOR UPDATE"#,
    )
    .bind(obligation_id)
    .execute(&mut **transaction)
    .await?;
    recovery_owns_return(transaction, obligation_id).await
}

async fn settlement_eligible(
    transaction: &mut Transaction<'_, Postgres>,
    delivery: &DeliveryAdminSnapshot,
) -> Result<Option<bool>, sqlx::Error> {
    if delivery.origin_kind != "settlement" {
        return Ok(None);
    }
    let Some(obligation_id) = Uuid::parse_str(&delivery.origin_id)
        .ok()
        .filter(|id| !id.is_nil() && id.hyphenated().to_string() == delivery.origin_id)
    else {
        return Ok(Some(false));
    };
    if !recovery_allows_execution_now(transaction, obligation_id).await? {
        return Ok(Some(false));
    }
    let current: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT delivery_id FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(obligation_id)
    .fetch_optional(&mut **transaction)
    .await?;
    let recovery_owns_return = recovery_owns_return(transaction, obligation_id).await?;
    Ok(Some(current.is_none_or(|current| current == Some(delivery.id)) && !recovery_owns_return))
}

fn acknowledge_blocker(
    delivery: &DeliveryAdminSnapshot,
    payload: &Value,
    disposed: bool,
    has_fulfillment_obligation: bool,
) -> Option<DeliveryAdminGuardBlocker> {
    if delivery.fencing_version <= 0 {
        return Some(DeliveryAdminGuardBlocker::StaleFencingVersion);
    }
    if disposed {
        return Some(DeliveryAdminGuardBlocker::AlreadyDisposed);
    }
    let equipment_count = match payload.get("attachment_ids") {
        None => 0,
        Some(Value::Array(attachments)) => attachments.len(),
        Some(_) => return Some(DeliveryAdminGuardBlocker::NotAcknowledgeable),
    };
    validate_acknowledgement(DeliveryAcknowledgementFacts {
        status: delivery.status,
        origin_kind: &delivery.origin_kind,
        operation: payload.get("operation").and_then(Value::as_str),
        credits: amount(payload.get("credits")),
        cod: amount(payload.get("cod")),
        equipment_count,
        has_fulfillment_obligation,
    })
    .err()
    .map(|_| DeliveryAdminGuardBlocker::NotAcknowledgeable)
}

// 与处置命令兼容历史的整数字符串，缺字段时沿用零资产语义。
fn amount(value: Option<&Value>) -> Option<i64> {
    let Some(value) = value else {
        return Some(0);
    };
    value.as_i64().or_else(|| {
        let text = value.as_str()?;
        let digits = text.trim_prefix('-');
        if (1..=18).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            text.parse().ok()
        } else {
            None
        }
    })
}
