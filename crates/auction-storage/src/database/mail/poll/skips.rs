//! 邮件轮询人工跳过的存储：Serializable 事务登记只追加清单，以及只读状态投影。
//!
//! 保护的不变量：1（command_id 稳定，同 ID 同请求重放、不同请求冲突）、2（事务内复核待读行
//! 与完成态，与 Worker 的提交形成读写依赖，Serializable 令其一重试）、8（只追加，表上触发器
//! 拒绝 UPDATE/DELETE/TRUNCATE）。本模块不推进游标、不删除待读行，也没有外部写入。

use auction_application::admin::AdminMailPollState;
use auction_application::core::{ApplicationError, TransactionFailure, TransactionPolicy};
use auction_application::mail::{
    MailPollPendingView, MailPollSkipCommand, MailPollSkipOutcome, MailPollSkipStore,
    MailPollStatusView,
};
use sqlx::Row;
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::retryable_storage_error;
use crate::database::storage_error;
use crate::database::storage_error_from;

/// 状态投影最多列出的待读行；窗口上限是单批 1000，运维排障只需要最早的一段。
const STATUS_PENDING_LIMIT: i64 = 200;

impl MailPollSkipStore for DatabaseStore {
    fn record_skip(
        &self,
        command: MailPollSkipCommand,
    ) -> auction_application::core::ApplicationFuture<'_, MailPollSkipOutcome> {
        Box::pin(async move {
            if !command.validate() {
                return Err(storage_error("MoogleMail 人工跳过命令无效"));
            }
            let request_hash = command
                .request_hash()
                .map_err(|error| storage_error(&format!("计算人工跳过请求摘要失败：{error}")))?
                .as_bytes();
            crate::database::retry_conflicts(
                self.pool(),
                auction_observability::DatabaseTransactionOwner::MailIntake,
                usize::from(TransactionPolicy::serializable().max_attempts),
                ApplicationError::is_serialization_conflict,
                || record(self, &command, request_hash),
            )
            .await
        })
    }

    fn poll_status(
        &self,
        mailbox_key: String,
        world_id: String,
    ) -> auction_application::core::ApplicationFuture<'_, Option<MailPollStatusView>> {
        Box::pin(async move {
            if !matches!(world_id.as_str(), "main" | "isekai")
                || !auction_domain::valid_text(&mailbox_key, 256)
            {
                return Err(storage_error("MoogleMail 轮询状态查询参数无效"));
            }
            status(self, &mailbox_key, &world_id).await
        })
    }
}

async fn record(
    store: &DatabaseStore,
    command: &MailPollSkipCommand,
    request_hash: [u8; 32],
) -> Result<MailPollSkipOutcome, ApplicationError> {
    let mut transaction = store
        .pool()
        .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
        .await
        .map_err(|error| retryable_storage_error(error, "开启人工跳过事务失败"))?;
    crate::database::lock_command_id(&mut transaction, command.command_id)
        .await
        .map_err(|error| retryable_storage_error(error, "锁定人工跳过命令失败"))?;
    let outcome = decide(&mut transaction, command, request_hash).await?;
    transaction
        .commit()
        .await
        .map_err(|error| retryable_storage_error(error, "提交人工跳过事务失败"))?;
    Ok(outcome)
}

async fn decide(
    transaction: &mut sqlx::PgConnection,
    command: &MailPollSkipCommand,
    request_hash: [u8; 32],
) -> Result<MailPollSkipOutcome, ApplicationError> {
    let existing: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT request_digest FROM public.mail_poll_operator_skips WHERE command_id = $1",
    )
    .bind(command.command_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| retryable_storage_error(error, "读取人工跳过命令失败"))?;
    if let Some(digest) = existing {
        return Ok(if digest == request_hash {
            MailPollSkipOutcome::Replayed
        } else {
            MailPollSkipOutcome::CommandIdConflict
        });
    }
    // 已有入站事实说明该邮件已处理完成，跳过没有意义，也不能事后改写。
    let completed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.inbound_mail
                        WHERE mailbox_key = $1 AND external_mail_id = $2)",
    )
    .bind(&command.mailbox_key)
    .bind(&command.external_mail_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| retryable_storage_error(error, "核验入站完成事实失败"))?;
    if completed {
        return Ok(MailPollSkipOutcome::AlreadyCompleted);
    }
    let skipped: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.mail_poll_operator_skips
                        WHERE mailbox_key = $1 AND world_id = $2 AND external_mail_id = $3)",
    )
    .bind(&command.mailbox_key)
    .bind(&command.world_id)
    .bind(&command.external_mail_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| retryable_storage_error(error, "核验既有人工跳过失败"))?;
    if skipped {
        return Ok(MailPollSkipOutcome::AlreadySkipped);
    }
    // 只有已登记在待读窗口的 MID 才允许跳过，防止预先批量跳过尚未到达的邮件。
    let staged: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.mail_poll_pending_reads
                        WHERE mailbox_key = $1 AND world_id = $2 AND external_mail_id = $3)",
    )
    .bind(&command.mailbox_key)
    .bind(&command.world_id)
    .bind(&command.external_mail_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| retryable_storage_error(error, "核验待读窗口失败"))?;
    if !staged {
        return Ok(MailPollSkipOutcome::NotStaged);
    }
    let operator_identity = serde_json::json!({
        "effective_uid": command.operator_identity.effective_uid,
        "sudo_user": command.operator_identity.sudo_user,
    });
    sqlx::query(
        "INSERT INTO public.mail_poll_operator_skips
            (id, command_id, request_digest, mailbox_key, world_id, external_mail_id,
             reason_code, reason, actor_id, operator_identity, entrypoint,
             attachments_acknowledged)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'cli', true)",
    )
    .bind(Uuid::new_v4())
    .bind(command.command_id)
    .bind(request_hash.as_slice())
    .bind(&command.mailbox_key)
    .bind(&command.world_id)
    .bind(&command.external_mail_id)
    .bind(command.reason_code.as_str())
    .bind(&command.reason)
    .bind(&command.actor_id)
    .bind(operator_identity)
    .execute(&mut *transaction)
    .await
    .map_err(|error| retryable_storage_error(error, "写入人工跳过清单失败"))?;
    Ok(MailPollSkipOutcome::Recorded)
}

async fn status(
    store: &DatabaseStore,
    mailbox_key: &str,
    world_id: &str,
) -> Result<Option<MailPollStatusView>, ApplicationError> {
    let Some(row) = sqlx::query(
        "SELECT mailbox_key, cursor_value, last_poll_at, next_poll_at, consecutive_failures,
                paused, state_version, updated_at, last_failure_code, last_failure_detail
         FROM public.mail_poll_state WHERE mailbox_key = $1",
    )
    .bind(mailbox_key)
    .fetch_optional(store.pool())
    .await
    .map_err(|error| storage_error_from(error, "读取 MoogleMail 轮询状态失败"))?
    else {
        return Ok(None);
    };
    let decode = |error| storage_error_from(error, "解码 MoogleMail 轮询状态失败");
    let state = AdminMailPollState {
        mailbox_key: row.try_get("mailbox_key").map_err(decode)?,
        cursor_value: row.try_get("cursor_value").map_err(decode)?,
        last_poll_at: row.try_get("last_poll_at").map_err(decode)?,
        next_poll_at: row.try_get("next_poll_at").map_err(decode)?,
        consecutive_failures: row.try_get("consecutive_failures").map_err(decode)?,
        paused: row.try_get("paused").map_err(decode)?,
        state_version: row.try_get("state_version").map_err(decode)?,
        updated_at: row.try_get("updated_at").map_err(decode)?,
    };
    let last_failure_code = row.try_get("last_failure_code").map_err(decode)?;
    let last_failure_detail = row.try_get("last_failure_detail").map_err(decode)?;
    let pending_rows = sqlx::query(
        "SELECT pending.external_mail_id, pending.received_at, pending.staged_at,
                EXISTS (SELECT 1 FROM public.mail_poll_operator_skips AS skip
                        WHERE skip.mailbox_key = pending.mailbox_key
                          AND skip.world_id = pending.world_id
                          AND skip.external_mail_id = pending.external_mail_id) AS skipped
         FROM public.mail_poll_pending_reads AS pending
         WHERE pending.mailbox_key = $1 AND pending.world_id = $2
         ORDER BY pending.read_sequence LIMIT $3",
    )
    .bind(mailbox_key)
    .bind(world_id)
    .bind(STATUS_PENDING_LIMIT)
    .fetch_all(store.pool())
    .await
    .map_err(|error| storage_error_from(error, "读取 MoogleMail 待读窗口失败"))?;
    let pending = pending_rows
        .into_iter()
        .map(|pending| {
            Ok(MailPollPendingView {
                external_mail_id: pending.try_get("external_mail_id").map_err(decode)?,
                received_at: pending.try_get("received_at").map_err(decode)?,
                staged_at: pending.try_get("staged_at").map_err(decode)?,
                skipped: pending.try_get("skipped").map_err(decode)?,
            })
        })
        .collect::<Result<Vec<_>, ApplicationError>>()?;
    Ok(Some(MailPollStatusView { state, last_failure_code, last_failure_detail, pending }))
}
