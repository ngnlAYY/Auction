//! 备注编辑、留言与砍价共用的 v2 `consignment_commands` 账本仲裁、写入与审计。

use auction_application::core::RequestHash;
use auction_time::Timestamp;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::journal::{
    Arbitration, JournalIdentity, JournalReceipt, JournalTarget, audit_public_receipt,
    insert_command, rejection_receipt, replay_row,
};
use crate::database::consignment::commands::ledger::StoredReceipt;

auction_domain::closed_enum! {
    /// 互动写命令的 v2 账本操作码；对应 `000157` 扩展后的 CHECK 与回执约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(in crate::database::consignment) enum InteractionOperation {
        UpdateDetails => "update_details",
        CreateComment => "create_comment",
        CreateOffer => "create_offer",
        WithdrawOffer => "withdraw_offer",
        AcceptOffer => "accept_offer",
        RejectOffer => "reject_offer",
    }
}

impl InteractionOperation {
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
pub(in crate::database::consignment::interaction) type InteractionArbitration =
    Arbitration<StoredReceipt>;

impl InteractionCommandIdentity<'_> {
    fn identity(&self) -> JournalIdentity<'_> {
        JournalIdentity {
            command_id: self.command_id,
            actor_kind: self.actor.actor_kind(),
            actor_ref: self.actor.actor_ref().into(),
            operation: self.operation.as_str(),
            target: JournalTarget::by_id(self.operation.target_kind(), self.target_id),
            digest: self.digest.as_bytes(),
        }
    }
}

/// 不变量 1：先核对账本身份与规范请求摘要；同 ID 异请求一律返回 `CommandIdConflict`。
pub(in crate::database::consignment::interaction) async fn arbitrate_interaction(
    connection: &mut PgConnection,
    command: &InteractionCommandIdentity<'_>,
) -> Result<InteractionArbitration, WriteError> {
    Ok(match replay_row(connection, &command.identity()).await? {
        Some(receipt) => InteractionArbitration::Replay(receipt),
        None => InteractionArbitration::First,
    })
}

/// 追加互动命令回执与同事务审计；拒绝回执对 `offer` 目标可传入 `listing_id = None`。
pub(in crate::database::consignment) async fn insert_interaction_receipt(
    connection: &mut PgConnection,
    command: &InteractionCommandIdentity<'_>,
    listing_id: Option<Uuid>,
    receipt: &StoredReceipt,
    now: Timestamp,
) -> Result<(), WriteError> {
    let identity = command.identity();
    let columns = JournalReceipt {
        schema_version: 2,
        replay_key_id: None,
        listing_id,
        status: receipt.status,
        code: &receipt.code,
        body: &receipt.body,
        created_at: Some(now),
    };
    insert_command(connection, &identity, columns).await?;
    let actor_id = command.actor.audit_actor_id();
    audit_public_receipt(connection, &identity, &actor_id, command.request_id, receipt, now)
        .await?;
    Ok(())
}

/// 构造确定拒绝的 v2 安全回执。
pub(in crate::database::consignment::interaction) fn interaction_rejection_receipt(
    command: &InteractionCommandIdentity<'_>,
    status: u16,
    code: &str,
) -> Result<StoredReceipt, WriteError> {
    rejection_receipt(command.operation.as_str(), command.command_id, status, code)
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

/// 从 JSON 字段解析时刻；缺失与无法解码都按账本损坏处理，`message` 是解码失败的日志文案。
pub(in crate::database::consignment::interaction) fn receipt_timestamp(
    body: &Value,
    key: &str,
    reason: &'static str,
    message: &'static str,
) -> Result<Timestamp, WriteError> {
    let value = body.get(key).cloned().ok_or_else(|| WriteError::invariant(reason))?;
    serde_json::from_value(value).map_err(|error| {
        tracing::warn!(%error, "{message}");
        WriteError::invariant(reason)
    })
}

/// 本人命令查询的一致性核对：受理回执给出 `accepted`（目标与成功码是否相符），拒绝回执传
/// `None`，改核状态码不小于 400。
pub(in crate::database::consignment::interaction) fn owned_outcome<T>(
    outcome: T,
    status: i16,
    accepted: Option<bool>,
) -> Result<T, WriteError> {
    if accepted.unwrap_or(status >= 400) {
        Ok(outcome)
    } else {
        Err(WriteError::invariant("consignment_owned_command_v2"))
    }
}
