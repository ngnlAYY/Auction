//! PostgreSQL 普通 delivery 入队、幂等复读和版本化 payload。

use auction_application::core::RepositoryError;
use auction_application::mail::{
    MailDeliveryCommand, MailDeliveryOperation, MailDeliveryOrigin, MailDeliveryResult,
};
use auction_time::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use super::errors::MailDeliveryTransactionError;
use crate::database::delivery::audit::{
    CREATE, DeliveryAudit, PREPARE, append as append_delivery_audit,
};
use crate::database::repository_error;

fn is_retryable(error: &MailDeliveryTransactionError) -> bool {
    matches!(
        error,
        MailDeliveryTransactionError::Sqlx(sqlx)
            if crate::database::observed_serialization_conflict(sqlx)
    )
}

pub(super) async fn enqueue_postgres(
    pool: &crate::database::TrackedPool<sqlx::Postgres>,
    command: &MailDeliveryCommand,
    notifications: &dyn auction_application::notification_metrics::NotificationRecorder,
) -> Result<MailDeliveryResult, RepositoryError> {
    insert_postgres(pool, command, None, notifications).await
}

pub(super) async fn prepare_postgres(
    pool: &crate::database::TrackedPool<sqlx::Postgres>,
    command: &MailDeliveryCommand,
    notifications: &dyn auction_application::notification_metrics::NotificationRecorder,
) -> Result<MailDeliveryResult, RepositoryError> {
    insert_postgres(pool, command, Some("prepared"), notifications).await
}

async fn insert_postgres(
    pool: &crate::database::TrackedPool<sqlx::Postgres>,
    command: &MailDeliveryCommand,
    prepared_status: Option<&str>,
    notifications: &dyn auction_application::notification_metrics::NotificationRecorder,
) -> Result<MailDeliveryResult, RepositoryError> {
    let owner = if command.origin == MailDeliveryOrigin::MailIntake {
        auction_observability::DatabaseTransactionOwner::MailIntake
    } else {
        auction_observability::DatabaseTransactionOwner::DeliveryOutcome
    };
    let (result, created) = crate::database::retry_conflicts(
        pool,
        owner,
        crate::database::SERIALIZABLE_ATTEMPTS,
        is_retryable,
        || insert_postgres_once(pool, command, prepared_status),
    )
    .await
    .map_err(MailDeliveryTransactionError::into_repository)?;
    if created && let Some(kind) = notification_kind(command) {
        notifications.observe_stage(
            kind,
            auction_application::notification_metrics::NotificationStage::Created,
        );
    }
    Ok(result)
}

async fn insert_postgres_once(
    pool: &crate::database::TrackedPool<sqlx::Postgres>,
    command: &MailDeliveryCommand,
    prepared_status: Option<&str>,
) -> Result<(MailDeliveryResult, bool), MailDeliveryTransactionError> {
    // 入站录入在 Serializable 快照内读取相反意图，处置事务也必须参与 SSI：
    // 单独 SELECT FOR UPDATE 无法刷新等待方已建快照。40001 由邮件有界重试重跑整次事务。
    // 恢复 Take 同理：结算退件 Take 的激活事务在取得 world 锁前已建快照，只有恢复 Take
    // 也参与 SSI，先提交的恢复 Take 才会让后到的激活冲突重跑、看到同邮件意图而转人工；
    // 恢复侧的 40001 按准备失败释放动作，稍后以同一命令重试（不变量 1、2）。
    let begin = if matches!(
        command.origin,
        MailDeliveryOrigin::MailIntake | MailDeliveryOrigin::SettlementRecoveryAction
    ) && command.operation != MailDeliveryOperation::Send
    {
        pool.begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
    } else {
        pool.begin()
    };
    let mut transaction = begin.await?;
    let (result, created) =
        enqueue_in_transaction_with_created(&mut transaction, command, prepared_status, None)
            .await?;
    transaction.commit().await?;
    Ok((result, created))
}

/// 由调用方持有权威业务事务；delivery SQL 与审计仍只有本 owner 写入。
/// SQLx 错误保留到调用方的事务边界，避免提前脱敏吞掉序列化冲突或死锁分类。
pub(crate) async fn enqueue_in_transaction(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    command: &MailDeliveryCommand,
    prepared_status: Option<&str>,
    notifications: Option<&dyn auction_application::notification_metrics::NotificationRecorder>,
) -> Result<MailDeliveryResult, MailDeliveryTransactionError> {
    let (result, created) =
        enqueue_in_transaction_with_created(transaction, command, prepared_status, None).await?;
    if created
        && let Some(notifications) = notifications
        && let Some(kind) = notification_kind(command)
    {
        notifications.observe_stage(
            kind,
            auction_application::notification_metrics::NotificationStage::Created,
        );
    }
    Ok(result)
}

/// 由调用方给出显式投递 ID 的同一入队原语；只有寄售季前通知使用，其他来源仍按命令 ID
/// 派生 `auction/mail-delivery-v1/*`。校验、冲突检查、审计与提交流程完全复用。
pub(crate) async fn enqueue_in_transaction_with_id(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    command: &MailDeliveryCommand,
    prepared_status: Option<&str>,
    notifications: Option<&dyn auction_application::notification_metrics::NotificationRecorder>,
    delivery_id: Uuid,
) -> Result<MailDeliveryResult, MailDeliveryTransactionError> {
    let (result, created) = enqueue_in_transaction_with_created(
        transaction,
        command,
        prepared_status,
        Some(delivery_id),
    )
    .await?;
    if created
        && let Some(notifications) = notifications
        && let Some(kind) = notification_kind(command)
    {
        notifications.observe_stage(
            kind,
            auction_application::notification_metrics::NotificationStage::Created,
        );
    }
    Ok(result)
}

async fn enqueue_in_transaction_with_created(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    command: &MailDeliveryCommand,
    prepared_status: Option<&str>,
    delivery_id: Option<Uuid>,
) -> Result<(MailDeliveryResult, bool), MailDeliveryTransactionError> {
    super::validation::validate_command(command)
        .map_err(|_| repository_error("MoogleMail delivery 命令无效"))?;
    let payload = payload(command);
    let status = prepared_status.unwrap_or("pending");
    let occurred_at = Timestamp::now();
    let delivery_id = delivery_id.unwrap_or_else(|| {
        Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("auction/mail-delivery-v1/{}", command.command_id).as_bytes(),
        )
    });
    super::disposition::guard_disposition(transaction, command).await?;
    let inserted = sqlx::query(
        r#"INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient,
             payload, status, created_at, updated_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
           ON CONFLICT (command_id) DO NOTHING"#,
    )
    .bind(delivery_id)
    .bind(command.command_id.as_uuid())
    .bind(command.request_hash.as_bytes().as_slice())
    .bind(command.origin.as_str())
    .bind(&command.origin_id)
    .bind(&command.recipient)
    .bind(&payload)
    .bind(status)
    .bind(occurred_at)
    .execute(&mut **transaction)
    .await?;

    let row = sqlx::query(
        "SELECT id, request_digest, origin_kind, origin_id, recipient, payload, status
         FROM public.deliveries
         WHERE command_id = $1 FOR UPDATE",
    )
    .bind(command.command_id.as_uuid())
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or_else(|| repository_error("MoogleMail delivery 入队结果缺失"))?;
    let stored_digest: Vec<u8> = sqlx::Row::try_get(&row, "request_digest")?;
    let stored_origin_kind: String = sqlx::Row::try_get(&row, "origin_kind")?;
    let stored_origin_id: String = sqlx::Row::try_get(&row, "origin_id")?;
    let stored_recipient: String = sqlx::Row::try_get(&row, "recipient")?;
    let stored_payload: Value = sqlx::Row::try_get(&row, "payload")?;
    let stored_status: String = sqlx::Row::try_get(&row, "status")?;
    if stored_origin_kind != command.origin.as_str()
        || !matching_origin_id(&stored_origin_id, command)
        || stored_recipient != command.recipient
        || stored_payload != payload
        || prepared_status
            .is_some_and(|_| !matches!(stored_status.as_str(), "prepared" | "pending"))
        || (stored_digest != command.request_hash.as_bytes()
            && !command.matches_legacy_submission_receipt_digest(&stored_digest))
    {
        return Err(repository_error("MoogleMail delivery 命令摘要冲突").into());
    }
    let stored_id: Uuid = sqlx::Row::try_get(&row, "id")?;
    if inserted.rows_affected() == 1 {
        let request_id = command.command_id.to_string();
        append_delivery_audit(
            transaction,
            DeliveryAudit {
                occurred_at,
                actor_type: "system",
                actor_id: "delivery-service",
                action: if prepared_status.is_some() { PREPARE } else { CREATE },
                delivery_id,
                request_id: Some(&request_id),
                source: "system",
                metadata: json!({
                    "origin_kind": command.origin.as_str(),
                    "status": status,
                }),
            },
        )
        .await?;
    }
    Ok((MailDeliveryResult { delivery_id: stored_id }, inserted.rows_affected() == 1))
}

pub(crate) fn payload(command: &MailDeliveryCommand) -> Value {
    json!({
        "schema_version": 1,
        "operation": command.operation.as_str(),
        "world": command.world_id,
        "external_mail_id": command.external_mail_id,
        "template": command.template.map(auction_application::mail::MailNotificationTemplate::as_str),
        "result_code": command.result_code,
        "user_key_user_id": command.user_key_user_id,
        "credits": command.credits,
        "cod": command.cod,
        "attachment_ids": command.attachment_ids,
        "body": command.notification_body,
    })
}

fn matching_origin_id(stored: &str, command: &MailDeliveryCommand) -> bool {
    if stored == command.origin_id {
        return true;
    }
    if command.origin.as_str() != "mail_intake" {
        return false;
    }
    let canonical =
        format!("{}:{}:{}", command.world_id, command.external_mail_id, command.operation.as_str());
    let legacy_operation = match command.operation.as_str() {
        "send" => "delivery-notice",
        "return" => "delivery-return",
        "take" => "delivery-take",
        _ => return false,
    };
    let legacy = format!("{}:{}:{legacy_operation}", command.world_id, command.external_mail_id);
    // 请求摘要、收件人和完整 payload 仍由调用处逐项比较；这里只允许同一 mail_intake
    // command 的已知历史后缀与规范 operation 后缀互认。
    matches!(stored, value if value == canonical || value == legacy)
        && matches!(command.origin_id.as_str(), value if value == canonical || value == legacy)
}

/// 受回信预算约束的入队：计数与插入在同一 Serializable 事务内，达到上限时不写行。
/// 已存在的同一 command 直接走幂等路径，不因预算重新计算而丢失原 delivery。
pub(super) async fn enqueue_within_limit_postgres(
    pool: &crate::database::TrackedPool<sqlx::Postgres>,
    command: &MailDeliveryCommand,
    limit: auction_application::mail::MailNoticeLimit,
    notifications: &dyn auction_application::notification_metrics::NotificationRecorder,
) -> Result<auction_application::mail::MailNoticeEnqueue, RepositoryError> {
    use auction_application::mail::MailNoticeEnqueue;

    if limit.maximum == 0 {
        let result = enqueue_postgres(pool, command, notifications).await?;
        return Ok(MailNoticeEnqueue::Enqueued(result));
    }
    let (outcome, stage) = crate::database::retry_conflicts(
        pool,
        auction_observability::DatabaseTransactionOwner::DeliveryOutcome,
        crate::database::SERIALIZABLE_ATTEMPTS,
        is_retryable,
        || enqueue_within_limit_once(pool, command, limit),
    )
    .await
    .map_err(MailDeliveryTransactionError::into_repository)?;
    if let Some(stage) = stage
        && let Some(kind) = notification_kind(command)
    {
        notifications.observe_stage(kind, stage);
    }
    Ok(outcome)
}

async fn enqueue_within_limit_once(
    pool: &crate::database::TrackedPool<sqlx::Postgres>,
    command: &MailDeliveryCommand,
    limit: auction_application::mail::MailNoticeLimit,
) -> Result<
    (
        auction_application::mail::MailNoticeEnqueue,
        Option<auction_application::notification_metrics::NotificationStage>,
    ),
    MailDeliveryTransactionError,
> {
    use auction_application::mail::MailNoticeEnqueue;
    use auction_application::notification_metrics::NotificationStage;

    let mut transaction = pool.begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE").await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM public.deliveries WHERE command_id = $1)")
            .bind(command.command_id.as_uuid())
            .fetch_one(&mut *transaction)
            .await?;
    if !exists {
        let templates =
            limit.templates.iter().map(|template| (*template).to_owned()).collect::<Vec<_>>();
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.deliveries
             WHERE lower(recipient) = lower($1)
               AND created_at >= $2
               AND payload_template = ANY($3)",
        )
        .bind(&command.recipient)
        .bind(limit.since)
        .bind(&templates)
        .fetch_one(&mut *transaction)
        .await?;
        if count >= i64::from(limit.maximum) {
            transaction.commit().await?;
            return Ok((MailNoticeEnqueue::Suppressed, Some(NotificationStage::Suppressed)));
        }
    }
    let (result, created) =
        enqueue_in_transaction_with_created(&mut transaction, command, None, None).await?;
    transaction.commit().await?;
    Ok((MailNoticeEnqueue::Enqueued(result), created.then_some(NotificationStage::Created)))
}

/// 由已校验命令识别通知种类；Return/Take 不是通知。
pub(crate) fn notification_kind(
    command: &MailDeliveryCommand,
) -> Option<auction_application::notification_metrics::NotificationKind> {
    auction_application::notification_metrics::NotificationKind::from_delivery(
        command.origin.as_str(),
        Some(command.operation.as_str()),
        command.template.map(auction_application::mail::MailNotificationTemplate::as_str),
    )
}
