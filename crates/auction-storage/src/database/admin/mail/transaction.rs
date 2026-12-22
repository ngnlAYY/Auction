//! PostgreSQL Admin 邮件命令事务、轮询状态写入和追加审计。

use auction_application::admin::{
    AdminMailPollState, AdminMailPollTriggerCommand, AdminMailPollingCommand,
    AdminMailStoredCommand, AdminMailTransaction, AdminMailTransactionError,
    AdminMailTransactionFailure, AdminMailTransactionRunner,
};
use auction_application::core::{RequestHash, TransactionFuture, TransactionPolicy};
use auction_time::Timestamp;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use super::mapping::{map_poll_state, map_sql_error};
use crate::database::TrackedTransaction as Transaction;
use crate::database::auction::competition::begin_statement;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};

/// 围栏 UPDATE 命中 0 行后的归类。保护不变量：围栏不放行、失败关闭。
///
/// 前提：UPDATE 的谓词只有 mailbox_key、版本相等与租约围栏三项，且同在一个 Serializable
/// 快照内，所以版本相等即意味着租约仍有效；版本不等（含两者同时成立）优先报版本过期。
/// 给这两条 UPDATE 增加谓词时必须同步修改本函数。
pub(super) fn classify_fenced_update(
    current: Option<i64>,
    expected_state_version: i64,
) -> AdminMailTransactionError {
    match current {
        Some(current_state_version) if current_state_version == expected_state_version => {
            AdminMailTransactionError::PollLeaseHeld
        }
        Some(current_state_version) => {
            AdminMailTransactionError::StateConflict { current_state_version }
        }
        None => AdminMailTransactionError::NotFound,
    }
}

pub struct PostgresMailTransaction {
    transaction: Transaction<'static, Postgres>,
}

impl PostgresMailTransaction {
    fn new(transaction: Transaction<'static, Postgres>) -> Self {
        Self { transaction }
    }

    async fn commit(self) -> Result<(), AdminMailTransactionError> {
        self.transaction.commit().await.map_err(map_sql_error)
    }

    fn transaction_mut(&mut self) -> &mut Transaction<'static, Postgres> {
        &mut self.transaction
    }
}

impl AdminMailTransactionRunner for crate::database::DatabaseStore {
    type Transaction = PostgresMailTransaction;

    fn run<T, E, F>(
        &self,
        policy: TransactionPolicy,
        operation: F,
    ) -> impl Future<Output = Result<T, E>> + Send
    where
        T: Send,
        E: AdminMailTransactionFailure,
        F: for<'a> Fn(&'a mut Self::Transaction) -> TransactionFuture<'a, T, E> + Send,
    {
        self.pool().observe_transaction(
            auction_observability::DatabaseTransactionOwner::Admin,
            async move {
                if let Err(error) = TransactionPolicy::new(policy.isolation, policy.max_attempts) {
                    return Err(E::from(error));
                }
                for attempt in 0..policy.max_attempts {
                    let transaction =
                        match self.pool().begin_with(begin_statement(policy.isolation)).await {
                            Ok(transaction) => transaction,
                            Err(error) => return Err(E::from(map_sql_error(error))),
                        };
                    let mut transaction = PostgresMailTransaction::new(transaction);
                    match operation(&mut transaction).await {
                        Ok(value) => match transaction.commit().await {
                            Ok(()) => return Ok(value),
                            Err(error) => {
                                if matches!(error, AdminMailTransactionError::SerializationConflict)
                                    && attempt + 1 < policy.max_attempts
                                {
                                    crate::database::serializable_retry_backoff(usize::from(
                                        attempt + 1,
                                    ))
                                    .await;
                                    continue;
                                }
                                crate::database::observe_retry_exhaustion(
                                    usize::from(attempt + 1),
                                    usize::from(policy.max_attempts),
                                    matches!(
                                        error,
                                        AdminMailTransactionError::SerializationConflict
                                    ),
                                );
                                return Err(E::from(error));
                            }
                        },
                        Err(error) => {
                            if error.is_serialization_conflict()
                                && attempt + 1 < policy.max_attempts
                            {
                                crate::database::serializable_retry_backoff(usize::from(
                                    attempt + 1,
                                ))
                                .await;
                                continue;
                            }
                            crate::database::observe_retry_exhaustion(
                                usize::from(attempt + 1),
                                usize::from(policy.max_attempts),
                                error.is_serialization_conflict(),
                            );
                            return Err(error);
                        }
                    }
                }
                Err(E::from(AdminMailTransactionError::SerializationConflict))
            },
        )
    }
}

#[expect(
    clippy::manual_async_fn,
    reason = "端口方法以 impl Future + Send 声明；实现保持同一签名，让 Send 约束在实现处可见"
)]
impl AdminMailTransaction for PostgresMailTransaction {
    fn find_command(
        &mut self,
        command_id: auction_domain::CommandId,
    ) -> impl Future<Output = Result<Option<AdminMailStoredCommand>, AdminMailTransactionError>> + Send
    {
        async move {
            let row = sqlx::query(
                "SELECT command_kind, request_digest, mailbox_key, result_payload
                 FROM public.mail_admin_commands WHERE command_id = $1",
            )
            .bind(command_id.as_uuid())
            .fetch_optional(&mut **self.transaction_mut())
            .await
            .map_err(map_sql_error)?;
            let Some(row) = row else {
                return Ok(None);
            };
            let digest: Vec<u8> = row.try_get("request_digest").map_err(map_sql_error)?;
            let digest: [u8; 32] = digest.try_into().map_err(|_| {
                AdminMailTransactionError::Failed("邮件命令摘要长度无效".to_owned())
            })?;
            let result_payload: Json<Value> =
                row.try_get("result_payload").map_err(map_sql_error)?;
            Ok(Some(AdminMailStoredCommand {
                command_id,
                command_kind: row.try_get("command_kind").map_err(map_sql_error)?,
                mailbox_key: row.try_get("mailbox_key").map_err(map_sql_error)?,
                request_hash: RequestHash::new(digest),
                result_payload: serde_json::to_vec(&result_payload.0).map_err(|_| {
                    AdminMailTransactionError::Failed("邮件命令结果编码失败".to_owned())
                })?,
            }))
        }
    }

    fn insert_command(
        &mut self,
        command: AdminMailStoredCommand,
    ) -> impl Future<Output = Result<(), AdminMailTransactionError>> + Send {
        async move {
            let result_payload: Value =
                serde_json::from_slice(&command.result_payload).map_err(|_| {
                    AdminMailTransactionError::Failed("邮件命令结果不是 JSON 对象".to_owned())
                })?;
            if !result_payload.is_object() {
                return Err(AdminMailTransactionError::Failed(
                    "邮件命令结果不是 JSON 对象".to_owned(),
                ));
            }
            sqlx::query(
                "INSERT INTO public.mail_admin_commands
                    (command_id, command_kind, request_digest, mailbox_key, result_payload)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(command.command_id.as_uuid())
            .bind(command.command_kind)
            .bind(command.request_hash.as_bytes().as_slice())
            .bind(command.mailbox_key)
            .bind(Json(result_payload))
            .execute(&mut **self.transaction_mut())
            .await
            .map_err(map_sql_error)?;
            Ok(())
        }
    }

    fn set_polling_paused(
        &mut self,
        command: AdminMailPollingCommand,
        updated_at: Timestamp,
    ) -> impl Future<Output = Result<AdminMailPollState, AdminMailTransactionError>> + Send {
        async move {
            let row = sqlx::query(
                "UPDATE public.mail_poll_state
                 SET paused = $1, state_version = state_version + 1, updated_at = $2
                 WHERE mailbox_key = $3 AND state_version = $4
                       AND (claim_expires_at IS NULL
                            OR (claim_expires_at <= $2 AND claim_expires_at <= clock_timestamp()))
                 RETURNING mailbox_key, cursor_value, last_poll_at, next_poll_at,
                           consecutive_failures, paused, state_version, updated_at",
            )
            .bind(command.paused)
            .bind(updated_at)
            .bind(&command.mailbox_key)
            .bind(command.expected_state_version)
            .fetch_optional(&mut **self.transaction_mut())
            .await
            .map_err(map_sql_error)?;
            let Some(row) = row else {
                let current = sqlx::query_scalar::<_, i64>(
                    "SELECT state_version FROM public.mail_poll_state WHERE mailbox_key = $1",
                )
                .bind(&command.mailbox_key)
                .fetch_optional(&mut **self.transaction_mut())
                .await
                .map_err(map_sql_error)?;
                return Err(classify_fenced_update(current, command.expected_state_version));
            };
            map_poll_state(row)
        }
    }

    fn trigger_poll(
        &mut self,
        command: AdminMailPollTriggerCommand,
        triggered_at: Timestamp,
    ) -> impl Future<Output = Result<AdminMailPollState, AdminMailTransactionError>> + Send {
        async move {
            let row = if command.expected_state_version == 0 {
                sqlx::query(
                    "INSERT INTO public.mail_poll_state
                        (mailbox_key, cursor_value, last_poll_at, next_poll_at,
                         consecutive_failures, paused, state_version, updated_at)
                     SELECT $1, NULL, $2, $2, 0, false, 1, $2
                     WHERE NOT EXISTS (
                         SELECT 1 FROM public.mail_poll_state WHERE mailbox_key = $1
                     )
                     ON CONFLICT (mailbox_key) DO NOTHING
                     RETURNING mailbox_key, cursor_value, last_poll_at, next_poll_at,
                               consecutive_failures, paused, state_version, updated_at",
                )
                .bind(&command.mailbox_key)
                .bind(triggered_at)
                .fetch_optional(&mut **self.transaction_mut())
                .await
                .map_err(map_sql_error)?
            } else {
                sqlx::query(
                    // 只在 last_poll_at 高水位之上提前到触发时刻；把既有 next_poll_at 纳入
                    // GREATEST 会让稳态下的未来计划永远无法提前，触发就退化为只推进版本。
                    "UPDATE public.mail_poll_state
                     SET next_poll_at = GREATEST(last_poll_at, $1),
                         state_version = state_version + 1, updated_at = $1
                     WHERE mailbox_key = $2 AND state_version = $3
                       AND (claim_expires_at IS NULL
                            OR (claim_expires_at <= $1 AND claim_expires_at <= clock_timestamp()))
                     RETURNING mailbox_key, cursor_value, last_poll_at, next_poll_at,
                               consecutive_failures, paused, state_version, updated_at",
                )
                .bind(triggered_at)
                .bind(&command.mailbox_key)
                .bind(command.expected_state_version)
                .fetch_optional(&mut **self.transaction_mut())
                .await
                .map_err(map_sql_error)?
            };
            let Some(row) = row else {
                let current = sqlx::query_scalar::<_, i64>(
                    "SELECT state_version FROM public.mail_poll_state WHERE mailbox_key = $1",
                )
                .bind(&command.mailbox_key)
                .fetch_optional(&mut **self.transaction_mut())
                .await
                .map_err(map_sql_error)?;
                // expected==0 是 INSERT 分支，0 行表示行已存在，不是租约围栏，不得归为占用。
                if command.expected_state_version != 0 {
                    return Err(classify_fenced_update(current, command.expected_state_version));
                }
                return match current {
                    Some(current_state_version) => {
                        Err(AdminMailTransactionError::StateConflict { current_state_version })
                    }
                    None => Err(AdminMailTransactionError::NotFound),
                };
            };
            map_poll_state(row)
        }
    }

    fn append_pause_record(
        &mut self,
        command: AdminMailPollingCommand,
        result: AdminMailPollState,
    ) -> impl Future<Output = Result<(), AdminMailTransactionError>> + Send {
        async move {
            let metadata = serde_json::json!({
                "command_id": command.command_id.as_uuid(),
                "mailbox_key": result.mailbox_key,
                "paused": result.paused,
                "state_version": result.state_version,
            });
            insert_audit(
                &mut **self.transaction_mut(),
                AuditRow {
                    id: Uuid::new_v4(),
                    occurred_at: AuditTime::TransactionDefault,
                    actor_type: "admin",
                    actor_id: &command.actor_id,
                    action: "mail.set_polling_paused",
                    entity_type: "mail_poll_state",
                    entity_id: &command.mailbox_key,
                    result: "success",
                    request_id: command.request_id.as_deref(),
                    source: "admin",
                    metadata,
                },
            )
            .await
            .map_err(map_sql_error)?;
            Ok(())
        }
    }

    fn append_trigger_record(
        &mut self,
        command: AdminMailPollTriggerCommand,
        result: AdminMailPollState,
    ) -> impl Future<Output = Result<(), AdminMailTransactionError>> + Send {
        async move {
            let metadata = serde_json::json!({
                "command_id": command.command_id.as_uuid(),
                "mailbox_key": result.mailbox_key,
                "next_poll_at": result.next_poll_at,
                "state_version": result.state_version,
            });
            insert_audit(
                &mut **self.transaction_mut(),
                AuditRow {
                    id: Uuid::new_v4(),
                    occurred_at: AuditTime::TransactionDefault,
                    actor_type: "admin",
                    actor_id: &command.actor_id,
                    action: "mail.trigger_poll",
                    entity_type: "mail_poll_state",
                    entity_id: &command.mailbox_key,
                    result: "success",
                    request_id: command.request_id.as_deref(),
                    source: "admin",
                    metadata,
                },
            )
            .await
            .map_err(map_sql_error)?;
            Ok(())
        }
    }
}
