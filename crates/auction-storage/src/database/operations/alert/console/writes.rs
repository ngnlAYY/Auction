//! 告警确认与静默：只追加操作者事实（静默时推进 next_notify_at），命令可按原 ID 重放。

use auction_application::core::ApplicationError;
use auction_application::operations::{
    OperationsAlertCommandResult, OperationsAlertError, OperationsAlertOperatorCommand,
};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::{TrackedPool, lock_command_id, storage_error_from};

/// 诊断上下文按动作区分，日志能看出失败的是确认还是静默。
fn context(
    command: &OperationsAlertOperatorCommand,
    acknowledge: &'static str,
    silence: &'static str,
) -> &'static str {
    if command.silence_seconds.is_some() { silence } else { acknowledge }
}

/// 先锁命令 ID 并重放已提交的事实（不变量 1）。新命令在 signal 行锁下核对活动状态和代数，
/// 过期请求失败关闭（不变量 6），校验通过才追加操作者事实并更新投影（不变量 8）。
pub(super) async fn write_operator_fact_postgres(
    pool: &TrackedPool<sqlx::Postgres>,
    command: &OperationsAlertOperatorCommand,
) -> Result<OperationsAlertCommandResult, ApplicationError> {
    let mut transaction = pool.begin().await.map_err(|error| {
        storage_error_from(error, context(command, "开启告警确认事务失败", "开启告警静默事务失败"))
    })?;
    lock_command_id(&mut transaction, command.command_id).await.map_err(|error| {
        storage_error_from(error, context(command, "锁定告警确认命令失败", "锁定告警静默命令失败"))
    })?;
    if let Some(result) = replay_postgres(&mut transaction, command).await? {
        transaction.commit().await.map_err(|error| {
            storage_error_from(
                error,
                context(command, "提交告警确认重放事务失败", "提交告警静默重放事务失败"),
            )
        })?;
        return Ok(result);
    }
    let signal = sqlx::query(
        "SELECT active, webhook_generation FROM public.operations_alert_signals
         WHERE fingerprint = $1
         FOR UPDATE",
    )
    .bind(command.fingerprint.as_slice())
    .fetch_optional(&mut *transaction)
    .await
    .sql_context("读取告警水位失败")?
    .ok_or(ApplicationError::OperationsAlert(OperationsAlertError::Invalid))?;
    let incident_generation: i64 = signal.field("webhook_generation", "读取告警事件代数失败")?;
    if incident_generation != command.incident_generation {
        return Err(ApplicationError::OperationsAlert(OperationsAlertError::StaleClaim));
    }
    let active: bool = signal.field("active", "读取告警活动状态失败")?;
    if !active {
        return Err(ApplicationError::OperationsAlert(OperationsAlertError::Invalid));
    }
    let occurred_at = Timestamp::now();
    let silenced_until = match command.silence_seconds {
        None => None,
        Some(seconds) => Some(
            occurred_at
                .checked_add_signed(auction_time::Duration::seconds(seconds))
                .ok_or(ApplicationError::OperationsAlert(OperationsAlertError::Invalid))?,
        ),
    };
    insert_fact(&mut transaction, command, silenced_until, occurred_at).await?;
    let projection = match silenced_until {
        None => sqlx::query(
            "UPDATE public.operations_alert_signals
             SET acknowledged_at = $2, acknowledged_by = $3
             WHERE fingerprint = $1",
        )
        .bind(command.fingerprint.as_slice())
        .bind(occurred_at)
        .bind(command.actor_id.as_str()),
        // 静默只推进重复通知时间；active/kind/scope/count/age/state_version 保持不变，
        // 到期后下一次扫描仍按原阈值继续评估。
        Some(silenced_until) => sqlx::query(
            "UPDATE public.operations_alert_signals
             SET silenced_until = GREATEST(COALESCE(silenced_until, $2), $2),
                 next_notify_at = GREATEST(next_notify_at, $2)
             WHERE fingerprint = $1 AND active",
        )
        .bind(command.fingerprint.as_slice())
        .bind(silenced_until),
    };
    projection.execute(&mut *transaction).await.map_err(|error| {
        storage_error_from(error, context(command, "写入告警确认投影失败", "写入告警静默投影失败"))
    })?;
    transaction.commit().await.map_err(|error| {
        storage_error_from(error, context(command, "提交告警确认事务失败", "提交告警静默事务失败"))
    })?;
    let result = OperationsAlertCommandResult {
        command_id: command.command_id,
        fingerprint: command.fingerprint,
        action: command.action().to_owned(),
        silenced_until,
        replayed: false,
    };
    result.validate().map_err(ApplicationError::OperationsAlert)?;
    Ok(result)
}

/// 同命令 ID 重放：摘要、目标与动作一致返回原结果，否则失败关闭。
async fn replay_postgres(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    command: &OperationsAlertOperatorCommand,
) -> Result<Option<OperationsAlertCommandResult>, ApplicationError> {
    let row = sqlx::query(
        "SELECT fingerprint, action, request_digest, silenced_until
         FROM public.operations_alert_acknowledgements
         WHERE command_id = $1",
    )
    .bind(command.command_id)
    .fetch_optional(&mut **transaction)
    .await
    .sql_context("读取告警确认重放失败")?;
    let Some(row) = row else { return Ok(None) };
    let stored_fingerprint: Vec<u8> = row.field("fingerprint", "读取告警重放标识失败")?;
    let stored_digest: Vec<u8> = row.field("request_digest", "读取告警重放摘要失败")?;
    let stored_action: String = row.field("action", "读取告警重放动作失败")?;
    let silenced_until: Option<Timestamp> =
        row.field("silenced_until", "读取告警重放静默时间失败")?;
    if stored_fingerprint.as_slice() != command.fingerprint
        || stored_digest.as_slice() != command.request_hash.as_bytes()
        || stored_action != command.action()
    {
        return Err(ApplicationError::OperationsAlert(OperationsAlertError::IdentityConflict));
    }
    let result = OperationsAlertCommandResult {
        command_id: command.command_id,
        fingerprint: command.fingerprint,
        action: stored_action,
        silenced_until,
        replayed: true,
    };
    result.validate().map_err(ApplicationError::OperationsAlert)?;
    Ok(Some(result))
}

/// 追加一行操作者事实；时长与静默截止只在静默时有值。
async fn insert_fact(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    command: &OperationsAlertOperatorCommand,
    silenced_until: Option<Timestamp>,
    occurred_at: Timestamp,
) -> Result<(), ApplicationError> {
    sqlx::query(
        "INSERT INTO public.operations_alert_acknowledgements
            (fingerprint, action, command_id, request_digest, actor_id, reason,
             silence_seconds, silenced_until, occurred_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(command.fingerprint.as_slice())
    .bind(command.action())
    .bind(command.command_id)
    .bind(command.request_hash.as_bytes().as_slice())
    .bind(command.actor_id.as_str())
    .bind(command.reason.as_str())
    .bind(command.silence_seconds)
    .bind(silenced_until)
    .bind(occurred_at)
    .execute(&mut **transaction)
    .await
    .sql_context("写入告警确认事实失败")?;
    Ok(())
}
