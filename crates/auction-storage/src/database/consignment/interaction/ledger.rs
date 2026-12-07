//! 备注编辑、留言与砍价共用的 v2 `consignment_commands` 账本仲裁、写入与审计。

use auction_application::consignment::ConsignmentError;
use auction_application::core::RequestHash;
use auction_time::Timestamp;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::operations::audit_health::AuditWriteResult as _;

/// 互动写命令的 v2 账本操作码；对应 `000157` 扩展后的 CHECK 与回执约束。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::database::consignment) enum InteractionOperation {
    UpdateDetails,
    CreateComment,
    CreateOffer,
    WithdrawOffer,
    AcceptOffer,
    RejectOffer,
}

impl InteractionOperation {
    pub(in crate::database::consignment) const fn as_str(self) -> &'static str {
        match self {
            Self::UpdateDetails => "update_details",
            Self::CreateComment => "create_comment",
            Self::CreateOffer => "create_offer",
            Self::WithdrawOffer => "withdraw_offer",
            Self::AcceptOffer => "accept_offer",
            Self::RejectOffer => "reject_offer",
        }
    }

    pub(in crate::database::consignment) const fn target_kind(self) -> &'static str {
        match self {
            Self::UpdateDetails | Self::CreateComment | Self::CreateOffer => "listing",
            Self::WithdrawOffer | Self::AcceptOffer | Self::RejectOffer => "offer",
        }
    }
}

/// 互动写命令的操作者身份：站内已认证用户或未登录访客留言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::database::consignment) enum InteractionActor<'a> {
    /// 已认证的站内账户。
    PublicUser(Uuid),
    /// 未登录访客留言（可选安全称呼）。
    Anonymous {
        /// 访客选填称呼；`None` 表示匿名访客。
        guest_name: Option<&'a str>,
    },
}

impl InteractionActor<'_> {
    pub(in crate::database::consignment) const fn actor_kind(self) -> &'static str {
        match self {
            Self::PublicUser(_) => "public_user",
            Self::Anonymous { .. } => "anonymous",
        }
    }

    pub(in crate::database::consignment) fn actor_ref(self) -> String {
        match self {
            Self::PublicUser(user_id) => user_id.to_string(),
            Self::Anonymous { guest_name: None } => "anonymous".to_owned(),
            Self::Anonymous { guest_name: Some(name) } => format!("guest:{name}"),
        }
    }

    pub(in crate::database::consignment) fn audit_actor_id(self) -> String {
        match self {
            Self::PublicUser(user_id) => user_id.to_string(),
            Self::Anonymous { guest_name: None } => "anonymous".to_owned(),
            Self::Anonymous { guest_name: Some(name) } => format!("anonymous:guest:{name}"),
        }
    }
}

/// 一条互动写命令的账本仲裁身份。
pub(in crate::database::consignment) struct InteractionCommandIdentity<'a> {
    pub(in crate::database::consignment) command_id: Uuid,
    pub(in crate::database::consignment) actor: InteractionActor<'a>,
    pub(in crate::database::consignment) operation: InteractionOperation,
    /// `listing_id` 或 `offer_id`，与 `operation.target_kind()` 对应。
    pub(in crate::database::consignment) target_id: Uuid,
    pub(in crate::database::consignment) digest: RequestHash,
    pub(in crate::database::consignment) request_id: Option<&'a str>,
}

/// 互动仲裁结果：同命令同请求回放已存回执，或授予本事务首次写入。
pub(in crate::database::consignment::interaction) enum InteractionArbitration {
    Replay(StoredReceipt),
    First,
}

/// 不变量 1：先核对账本身份与规范请求摘要；同 ID 异请求一律返回 `CommandIdConflict`。
pub(in crate::database::consignment::interaction) async fn arbitrate_interaction(
    connection: &mut PgConnection,
    command: &InteractionCommandIdentity<'_>,
) -> Result<InteractionArbitration, WriteError> {
    let row = sqlx::query(
        "SELECT schema_version, actor_kind, actor_ref, operation, request_target, request_digest,
                target_kind, target_id, result_status, result_code, result_body
         FROM public.consignment_commands WHERE command_id = $1",
    )
    .bind(command.command_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(row) = row else {
        return Ok(InteractionArbitration::First);
    };
    let digest: &[u8] = row.try_get("request_digest")?;
    let actor_ref = command.actor.actor_ref();
    let same_identity = row.try_get::<i16, _>("schema_version")? == 2
        && row.try_get::<&str, _>("actor_kind")? == command.actor.actor_kind()
        && row.try_get::<&str, _>("actor_ref")? == actor_ref
        && row.try_get::<&str, _>("operation")? == command.operation.as_str()
        && row.try_get::<&str, _>("request_target")? == command.target_id.to_string()
        && row.try_get::<Option<&str>, _>("target_kind")? == Some(command.operation.target_kind())
        && row.try_get::<Option<Uuid>, _>("target_id")? == Some(command.target_id)
        && digest.len() == 32
        && bool::from(digest.ct_eq(command.digest.as_bytes().as_slice()));
    if !same_identity {
        return Err(ConsignmentError::CommandIdConflict.into());
    }
    Ok(InteractionArbitration::Replay(StoredReceipt {
        status: row.try_get("result_status")?,
        code: row.try_get("result_code")?,
        body: row.try_get("result_body")?,
    }))
}

/// 追加互动命令回执与同事务审计；拒绝回执对 `offer` 目标可传入 `listing_id = None`。
pub(in crate::database::consignment) async fn insert_interaction_receipt(
    connection: &mut PgConnection,
    command: &InteractionCommandIdentity<'_>,
    listing_id: Option<Uuid>,
    receipt: &StoredReceipt,
    now: Timestamp,
) -> Result<(), WriteError> {
    sqlx::query(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_id, listing_id, result_status, result_code,
             result_body, created_at)
         VALUES ($1, 2, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(command.command_id)
    .bind(command.actor.actor_kind())
    .bind(command.actor.actor_ref())
    .bind(command.operation.as_str())
    .bind(command.target_id.to_string())
    .bind(command.digest.as_bytes().as_slice())
    .bind(command.operation.target_kind())
    .bind(command.target_id)
    .bind(listing_id)
    .bind(receipt.status)
    .bind(&receipt.code)
    .bind(&receipt.body)
    .bind(now)
    .execute(&mut *connection)
    .await?;

    let disposition = receipt.body.get("disposition").and_then(Value::as_str).unwrap_or("unknown");
    sqlx::query(
        "INSERT INTO public.audit_records
            (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id, result,
             request_id, source, metadata)
         VALUES ($1, $2, 'public_user', $3, $4, 'consignment_command', $5, $6, $7, 'public', $8)",
    )
    .bind(Uuid::new_v4())
    .bind(now)
    .bind(command.actor.audit_actor_id())
    .bind(format!("consignment.{}", command.operation.as_str()))
    .bind(command.command_id.to_string())
    .bind(if receipt.status < 400 { "success" } else { "rejected" })
    .bind(command.request_id)
    .bind(json!({
        "command_id": command.command_id,
        "code": receipt.code,
        "disposition": disposition,
    }))
    .execute(&mut *connection)
    .await
    .record_audit_failure()?;
    Ok(())
}

/// 构造确定拒绝的 v2 安全回执。
pub(in crate::database::consignment::interaction) fn interaction_rejection_receipt(
    command: &InteractionCommandIdentity<'_>,
    status: u16,
    code: &str,
) -> Result<StoredReceipt, WriteError> {
    let Ok(status) = i16::try_from(status) else {
        return Err(WriteError::invariant("consignment_rejection_status"));
    };
    Ok(StoredReceipt {
        status,
        code: code.to_owned(),
        body: json!({
            "schema_version": 2,
            "operation": command.operation.as_str(),
            "disposition": "rejected",
            "command_id": command.command_id.to_string(),
            "code": code,
        }),
    })
}

/// 从 JSON 字符串字段解析必填文本；缺失或类型不符视为账本损坏。
pub(in crate::database::consignment::interaction) fn receipt_str<'a>(
    body: &'a Value,
    key: &str,
) -> Result<&'a str, WriteError> {
    body.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| WriteError::invariant("consignment_interaction_receipt_field"))
}

/// 从 JSON 字段解析 UUID。
pub(in crate::database::consignment::interaction) fn receipt_uuid(
    body: &Value,
    key: &str,
) -> Result<Uuid, WriteError> {
    Uuid::parse_str(receipt_str(body, key)?).map_err(|error| {
        tracing::warn!(%error, key, "寄售互动回执 UUID 解析失败");
        WriteError::invariant("consignment_interaction_receipt_field")
    })
}
