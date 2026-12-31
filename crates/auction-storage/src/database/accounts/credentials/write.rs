//! Admin 凭据导入、修改、删除及其事务流程。

use auction_application::admin::{
    AdminCredential, AdminCredentialCommandKind, AdminCredentialCommandResult,
    AdminCredentialDeleteResult, AdminCredentialDeleteWrite, AdminCredentialError,
    AdminCredentialImportWrite, AdminCredentialMutationWrite, AdminCredentialStatus,
};
use auction_application::core::{ApplicationError, RequestHash, TransactionFailure};
use auction_domain::CommandId;
use uuid::Uuid;

use super::errors::admin_error;
use super::mapping::{
    CredentialAuditContext, credential_result, deleted_result, insert_audit, insert_command,
    map_delete_error, map_postgres_credential, map_storage_error, map_write_error,
    validate_delete_write, validate_import_write, validate_mutation_write,
};
use super::read::find_command;
use crate::database::{SqlContext, TrackedTransaction, lock_command_id};

pub(super) async fn import_postgres(
    store: &crate::database::DatabaseStore,
    write: AdminCredentialImportWrite,
) -> Result<AdminCredentialCommandResult, ApplicationError> {
    crate::database::retry_serializable(
        store.pool(),
        auction_observability::DatabaseTransactionOwner::Admin,
        ApplicationError::is_serialization_conflict,
        || async {
            validate_import_write(&write)?;
            let ledger = CredentialLedger {
                command_id: write.command_id,
                kind: AdminCredentialCommandKind::Import,
                request_hash: write.request_hash,
                credential_id: write.credential_id,
                audit: CredentialAuditContext {
                    actor_id: &write.actor_id,
                    request_id: write.request_id.as_deref(),
                    now: write.now,
                    operator_identity: write.operator_identity.as_ref(),
                },
            };
            let mut transaction =
                match ledger.open(store, "开启凭据导入事务失败", "提交凭据导入重放事务失败").await?
                {
                    Opened::Replayed(result) => return Ok(result),
                    Opened::Fresh(transaction) => transaction,
                };

            let scope = write.world.scope(write.kind);
            sqlx::query(
                "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id,
             fingerprint, status, state_version, created_at, updated_at, player_name)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'active', 1, $9, $9, $10)",
            )
            .bind(write.credential_id)
            .bind(write.kind.as_str())
            .bind(&scope)
            .bind(&write.label)
            .bind(write.envelope.ciphertext())
            .bind(write.envelope.nonce())
            .bind(write.envelope.encryption_key_id())
            .bind(write.envelope.fingerprint())
            .bind(write.now)
            .bind(&write.player_name)
            .execute(&mut *transaction)
            .await
            .map_err(map_write_error)?;
            let credential = AdminCredential {
                id: write.credential_id,
                kind: write.kind,
                world: write.world,
                label: write.label.clone(),
                player_name: write.player_name.clone(),
                status: AdminCredentialStatus::Active,
                state_version: 1,
                created_at: write.now,
                rotated_at: None,
                updated_at: write.now,
            };
            let result = credential_result(credential)?;
            ledger.record(&mut transaction, &result).await?;
            transaction.commit().await.retryable_context("提交凭据导入事务失败")?;
            Ok(result)
        },
    )
    .await
}

pub(super) async fn mutate_postgres(
    store: &crate::database::DatabaseStore,
    write: AdminCredentialMutationWrite,
) -> Result<AdminCredentialCommandResult, ApplicationError> {
    crate::database::retry_serializable(
        store.pool(),
        auction_observability::DatabaseTransactionOwner::Admin,
        ApplicationError::is_serialization_conflict,
        || async {
            validate_mutation_write(&write)?;
            let ledger = CredentialLedger {
                command_id: write.command_id,
                kind: write.action,
                request_hash: write.request_hash,
                credential_id: write.credential_id,
                audit: CredentialAuditContext {
                    actor_id: &write.actor_id,
                    request_id: write.request_id.as_deref(),
                    now: write.now,
                    operator_identity: None,
                },
            };
            let mut transaction =
                match ledger.open(store, "开启凭据修改事务失败", "提交凭据修改重放事务失败").await?
                {
                    Opened::Replayed(result) => return Ok(result),
                    Opened::Fresh(transaction) => transaction,
                };
            let before = load_credential_for_update(&mut transaction, write.credential_id).await?;
            if before.state_version != write.expected_state_version {
                return Err(admin_error(AdminCredentialError::VersionConflict {
                    current_version: before.state_version,
                }));
            }
            let next_version = write
                .expected_state_version
                .checked_add(1)
                .ok_or_else(|| admin_error(AdminCredentialError::InvalidRequest))?;
            let next_label = write.label.as_deref().unwrap_or(&before.label);
            let next_status = write.status.unwrap_or(before.status);
            if write.action == AdminCredentialCommandKind::Rename && write.label.is_none()
                || write.action == AdminCredentialCommandKind::SetStatus && write.status.is_none()
            {
                return Err(admin_error(AdminCredentialError::InvalidRequest));
            }
            // 改名与同值启停不改变凭据语义，却同样递增 `state_version`；未收口尝试靠“同一凭据、同一
            // 版本”在原会话取证，版本一变就永久失配。真正的启停与删除本来就该让旧尝试失配，不设此守卫。
            if (write.action == AdminCredentialCommandKind::Rename || next_status == before.status)
                && frozen_by_open_attempt(&mut transaction, &before).await?
            {
                return Err(admin_error(AdminCredentialError::Conflict));
            }
            // 与用户快照一致，凭据修改不能倒退时间；首次停用也必须满足 rotated_at 的创建时间下界。
            // 只有显式停用才写失效时间：重命名一个已失效凭据不能把失效标记改写成编辑时间。
            let invalidated = write.action == AdminCredentialCommandKind::SetStatus
                && next_status != AdminCredentialStatus::Active;
            let row = sqlx::query(
                "UPDATE public.credential_keys
         SET label = $2, status = $3, state_version = $4,
             updated_at = GREATEST(created_at, updated_at, $5),
             rotated_at = CASE WHEN $7::boolean
                 THEN COALESCE(rotated_at, GREATEST(created_at, updated_at, $5))
                 ELSE rotated_at END
         WHERE id = $1 AND state_version = $6
         RETURNING id, credential_kind, scope, label, player_name, status, state_version,
                   created_at, rotated_at, updated_at",
            )
            .bind(write.credential_id)
            .bind(next_label)
            .bind(next_status.as_str())
            .bind(next_version)
            .bind(write.now)
            .bind(write.expected_state_version)
            .bind(invalidated)
            .fetch_one(&mut *transaction)
            .await
            .map_err(map_write_error)?;
            let credential = map_postgres_credential(&row)?;
            let result = credential_result(credential)?;
            ledger.record(&mut transaction, &result).await?;
            transaction.commit().await.retryable_context("提交凭据修改事务失败")?;
            Ok(result)
        },
    )
    .await
}

pub(super) async fn delete_postgres(
    store: &crate::database::DatabaseStore,
    write: AdminCredentialDeleteWrite,
) -> Result<AdminCredentialCommandResult, ApplicationError> {
    crate::database::retry_serializable(
        store.pool(),
        auction_observability::DatabaseTransactionOwner::Admin,
        ApplicationError::is_serialization_conflict,
        || async {
            validate_delete_write(&write)?;
            let ledger = CredentialLedger {
                command_id: write.command_id,
                kind: AdminCredentialCommandKind::Delete,
                request_hash: write.request_hash,
                credential_id: write.credential_id,
                audit: CredentialAuditContext {
                    actor_id: &write.actor_id,
                    request_id: write.request_id.as_deref(),
                    now: write.now,
                    operator_identity: None,
                },
            };
            let mut transaction =
                match ledger.open(store, "开启凭据删除事务失败", "提交凭据删除重放事务失败").await?
                {
                    Opened::Replayed(result) => return Ok(result),
                    Opened::Fresh(transaction) => transaction,
                };
            let before = load_credential_for_update(&mut transaction, write.credential_id).await?;
            if before.state_version != write.expected_state_version {
                return Err(admin_error(AdminCredentialError::VersionConflict {
                    current_version: before.state_version,
                }));
            }
            let deleted = AdminCredentialDeleteResult {
                credential_id: write.credential_id,
                state_version: write
                    .expected_state_version
                    .checked_add(1)
                    .ok_or_else(|| admin_error(AdminCredentialError::InvalidRequest))?,
            };
            let result = deleted_result(deleted)?;
            ledger.record(&mut transaction, &result).await?;
            let deleted_rows = sqlx::query(
                "DELETE FROM public.credential_keys WHERE id = $1 AND state_version = $2",
            )
            .bind(write.credential_id)
            .bind(write.expected_state_version)
            .execute(&mut *transaction)
            .await
            .map_err(map_delete_error)?
            .rows_affected();
            if deleted_rows != 1 {
                return Err(admin_error(AdminCredentialError::StoredResultCorrupt));
            }
            transaction.commit().await.retryable_context("提交凭据删除事务失败")?;
            Ok(result)
        },
    )
    .await
}

/// 一条凭据命令在账本与审计中的身份。
struct CredentialLedger<'a> {
    command_id: Uuid,
    kind: AdminCredentialCommandKind,
    request_hash: RequestHash,
    credential_id: Uuid,
    audit: CredentialAuditContext<'a>,
}

/// [`CredentialLedger::open`] 的结果：历史结果已提交返回，或交出尚未写业务事实的事务。
enum Opened {
    Replayed(AdminCredentialCommandResult),
    Fresh(TrackedTransaction<'static, sqlx::Postgres>),
}

impl CredentialLedger<'_> {
    /// 开启 Serializable 事务、取命令锁并查账本（不变量 1）。
    ///
    /// 同 `command_id` 的串行化靠这里先取的 `pg_advisory_xact_lock`（键只由 command_id 决定，
    /// 随事务释放）。但 Serializable 快照在事务第一条语句（即取锁语句）开始时建立，早于等锁结束，
    /// 所以等到锁的后到者读不到先提交者的命令行，查账本返回空。随后写入命令行时命中主键冲突，
    /// 由 `retry_serializable` 整事务重试，重试的新快照包含该行并走重放（或命令冲突）分支。
    /// PG18 实测该写入报 SQLSTATE 40001（序列化失败，而非 23505），属于
    /// `ApplicationError::is_serialization_conflict`，不会被 `map_write_error` 误映射成 Conflict；
    /// `credential_commands` 的并发用例覆盖同请求并发导入最终得到同一结果。
    async fn open(
        &self,
        store: &crate::database::DatabaseStore,
        begin_context: &'static str,
        replay_context: &'static str,
    ) -> Result<Opened, ApplicationError> {
        let mut transaction =
            store.pool().begin_serializable().await.retryable_context(begin_context)?;
        lock_command_id(&mut transaction, self.command_id).await.map_err(map_storage_error)?;
        if let Some(result) =
            find_command(&mut *transaction, self.command_id, self.kind, self.request_hash).await?
        {
            transaction.commit().await.retryable_context(replay_context)?;
            return Ok(Opened::Replayed(result));
        }
        Ok(Opened::Fresh(transaction))
    }

    /// 在调用方事务内追加命令账本与审计；不提交（删除路径记账之后还要执行 DELETE）。
    async fn record(
        self,
        transaction: &mut TrackedTransaction<'_, sqlx::Postgres>,
        result: &AdminCredentialCommandResult,
    ) -> Result<(), ApplicationError> {
        let command_id = CommandId::from_uuid(self.command_id);
        insert_command(
            transaction,
            command_id,
            self.kind,
            self.request_hash,
            self.credential_id,
            result,
            self.audit.now,
        )
        .await?;
        insert_audit(transaction, command_id, self.kind, self.credential_id, self.audit).await
    }
}

/// 是否存在未收口（`sending` / `manual_reconcile`）投递，其当前 Send 或 Take 尝试冻结的正是本凭据
/// 的当前版本。只比较当前版本：冻结在旧版本的行已经失配，不因再次改名变得更糟，也不能永久挡住
/// 改名。
///
/// 并发：发送围栏在 Serializable 事务里先对凭据行 `FOR UPDATE` 再写 `sending` 与尝试，本事务同样
/// 是 Serializable 且已持有该行锁。围栏先取锁时，本事务等到它提交后才读到这里；若快照早于围栏
/// 提交而看不到新尝试，本事务读投递、围栏写投递，围栏读凭据、本事务写凭据，构成读写依赖环，
/// 更新提交时以 40001 中止并由 `retry_serializable` 用新快照重试（不变量 2）。
async fn frozen_by_open_attempt(
    transaction: &mut TrackedTransaction<'_, sqlx::Postgres>,
    credential: &AdminCredential,
) -> Result<bool, ApplicationError> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1
             FROM public.deliveries AS delivery
             WHERE delivery.status IN ('sending', 'manual_reconcile')
               AND (EXISTS (
                        SELECT 1
                        FROM public.delivery_current_send_attempt(delivery.id) AS attempt
                        WHERE attempt.expectation -> 'credential' ->> 'credential_id'
                                  = $1::uuid::text
                          AND attempt.expectation -> 'credential' ->> 'credential_version'
                                  = $2::bigint::text
                    ) OR EXISTS (
                        SELECT 1
                        FROM public.delivery_current_take_attempt(delivery.id) AS attempt
                        WHERE attempt.expectation -> 'credential' ->> 'credential_id'
                                  = $1::uuid::text
                          AND attempt.expectation -> 'credential' ->> 'credential_version'
                                  = $2::bigint::text
                    ))
         )",
    )
    .bind(credential.id)
    .bind(credential.state_version)
    .fetch_one(&mut **transaction)
    .await
    .map_err(map_storage_error)
}

pub(super) async fn load_credential_for_update(
    transaction: &mut TrackedTransaction<'_, sqlx::Postgres>,
    credential_id: Uuid,
) -> Result<AdminCredential, ApplicationError> {
    let row = sqlx::query(
        "SELECT id, credential_kind, scope, label, player_name, status, state_version,
                created_at, rotated_at, updated_at
         FROM public.credential_keys
         WHERE id = $1
         FOR UPDATE",
    )
    .bind(credential_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(map_storage_error)?
    .ok_or_else(|| admin_error(AdminCredentialError::NotFound))?;
    map_postgres_credential(&row)
}
