//! Users/Admin 命令账本的查重与落账。
//!
//! 保护不变量 1、8：同一写事务内固定按“命令锁 -> 账本查重 -> 业务写入 -> 账本 -> 审计”执行；
//! 审计归属只随命令追加。本模块不开启也不提交事务。

use auction_application::admin::{AdminUserCommandKind, AdminUserCommandResult};
use auction_application::core::{ApplicationError, RequestHash};
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use serde_json::json;
use sqlx::types::Json;
use uuid::Uuid;

use super::super::mapping::map_storage_error;
use super::super::reads::load_command_postgres_tx;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::lock_command_id;

/// Admin 用户命令使用的审计归属类别（`audit_records` 闭集的子集）。
#[derive(Debug, Clone, Copy)]
pub(super) enum AuditActorKind {
    Admin,
    Worker,
}

impl AuditActorKind {
    const fn columns(self) -> (&'static str, &'static str) {
        match self {
            Self::Admin => ("admin", "admin"),
            Self::Worker => ("worker", "worker"),
        }
    }
}

/// 一条已执行命令在账本与审计中的身份。
pub(super) struct UserCommandRecord<'a> {
    pub(super) command_id: Uuid,
    pub(super) kind: AdminUserCommandKind,
    pub(super) request_hash: RequestHash,
    pub(super) user_id: Uuid,
    pub(super) actor_kind: AuditActorKind,
    pub(super) actor_id: &'a str,
    pub(super) request_id: Option<&'a str>,
    pub(super) now: Timestamp,
}

/// 先取命令锁再查账本；命中时返回历史结果，调用方不得再写业务事实。
pub(super) async fn replay_user_command(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    command_id: Uuid,
    kind: AdminUserCommandKind,
    request_hash: RequestHash,
) -> Result<Option<AdminUserCommandResult>, ApplicationError> {
    lock_command_id(transaction, command_id).await.map_err(map_storage_error)?;
    load_command_postgres_tx(transaction, command_id, kind, request_hash).await
}

/// 追加命令账本与审计；不提交事务。
pub(super) async fn record_user_command(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    record: UserCommandRecord<'_>,
    result: &AdminUserCommandResult,
) -> Result<(), ApplicationError> {
    let command_id = CommandId::from_uuid(record.command_id);
    let user_id = UserId::from_uuid(record.user_id);
    let response = result.response_envelope.as_ref();
    sqlx::query(
        "INSERT INTO public.user_admin_commands
            (command_id, command_kind, request_digest, user_id, result_payload,
             response_ciphertext, response_nonce, response_encryption_key_id,
             response_fingerprint, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(command_id.as_uuid())
    .bind(record.kind.as_str())
    .bind(record.request_hash.as_bytes().as_slice())
    .bind(user_id.as_uuid())
    .bind(Json(json!({ "user": &result.user })))
    .bind(response.map(auction_application::mail::MailLoginKeyEnvelope::ciphertext))
    .bind(response.map(auction_application::mail::MailLoginKeyEnvelope::nonce))
    .bind(response.map(auction_application::mail::MailLoginKeyEnvelope::encryption_key_id))
    .bind(response.map(auction_application::mail::MailLoginKeyEnvelope::fingerprint))
    .bind(record.now)
    .execute(&mut **transaction)
    .await
    .map_err(map_storage_error)?;

    // actor_type/source 由命令自带归属决定，存储层不得把 worker/system 动作改写成 admin 动作
    // （不变量 8：审计归属只随命令追加）。
    let (actor_type, source) = record.actor_kind.columns();
    insert_audit(
        &mut **transaction,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::At(record.now),
            actor_type,
            actor_id: record.actor_id,
            action: &format!("user.{}", record.kind.audit_str()),
            entity_type: "user",
            entity_id: &user_id.to_string(),
            result: "success",
            request_id: record.request_id,
            source,
            metadata: json!({ "command_id": command_id, "command_kind": record.kind.audit_str() }),
        },
    )
    .await
    .map_err(map_storage_error)?;
    Ok(())
}
