//! 受限权利命令在全局命令账本里的仲裁与回执（actor `browser` / `right_holder`）。
//!
//! 不变量 1、3、8：同命令 ID 同请求返回首次回执，同 ID 不同 actor / 操作 / 目标 / 摘要是冲突；
//! 首次回执（含 403 / 409 拒绝）与业务行同事务追加，只追加不改写。本模块使用的 actor、target 种类
//! 与回执形状由迁移 000137 的账本 CHECK 约束，形状不符时数据库拒绝，失败关闭。

use auction_application::consignment::RightsStoreError;
use auction_application::core::{RequestHash, lower_hex};
use auction_time::Timestamp;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::TxError;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::consignment::commands::journal::{
    JournalIdentity, JournalReceipt, JournalTarget, insert_command, read_row, receipt_body,
    same_actor_and_target,
};

/// 账本里的 actor 与目标。
#[derive(Clone, Copy)]
pub(super) enum Subject {
    /// 原浏览器：actor_ref 与目标都是浏览器绑定摘要的小写十六进制。
    Browser([u8; 32]),
    /// 已验证的权利人：actor_ref 与目标都是 `right_id`。
    RightHolder(Uuid),
}

impl Subject {
    const fn actor_kind(self) -> &'static str {
        match self {
            Self::Browser(_) => "browser",
            Self::RightHolder(_) => "right_holder",
        }
    }

    const fn target_kind(self) -> &'static str {
        match self {
            Self::Browser(_) => "browser",
            Self::RightHolder(_) => "right",
        }
    }

    fn reference(self) -> String {
        match self {
            Self::Browser(binding) => lower_hex(&binding),
            Self::RightHolder(right_id) => right_id.to_string(),
        }
    }

    const fn target_id(self) -> Option<Uuid> {
        match self {
            Self::Browser(_) => None,
            Self::RightHolder(right_id) => Some(right_id),
        }
    }
}

/// 一条权利命令的账本身份。
#[derive(Clone, Copy)]
pub(super) struct LedgerKey {
    pub(super) command_id: Uuid,
    pub(super) subject: Subject,
    pub(super) operation: &'static str,
    pub(super) request_digest: [u8; 32],
}

impl LedgerKey {
    fn identity(&self) -> JournalIdentity<'static> {
        JournalIdentity {
            command_id: self.command_id,
            actor_kind: self.subject.actor_kind(),
            actor_ref: self.subject.reference().into(),
            operation: self.operation,
            target: JournalTarget {
                kind: Some(self.subject.target_kind()),
                request_target: self.subject.reference().into(),
                id: self.subject.target_id(),
                mail_key: None,
                season: None,
            },
            digest: self.request_digest,
        }
    }
}

/// 已落账的首次回执。
pub(super) struct StoredReceipt {
    pub(super) body: Value,
}

impl StoredReceipt {
    pub(super) fn disposition(&self) -> Option<&str> {
        self.body.get("disposition").and_then(Value::as_str)
    }

    /// 拒绝回执携带的固定错误码；成功回执没有。
    pub(super) fn rejection(&self) -> Option<RightsStoreError> {
        match self.body.get("code").and_then(Value::as_str)? {
            "challenge_invalid" => Some(RightsStoreError::ChallengeInvalid),
            "action_not_allowed" => Some(RightsStoreError::ActionNotAllowed),
            "stale_version" => Some(RightsStoreError::StaleVersion),
            "right_expired" => Some(RightsStoreError::RightExpired),
            _ => None,
        }
    }

    pub(super) fn uuid(&self, field: &str) -> Result<Uuid, TxError> {
        self.body
            .get(field)
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok())
            .ok_or_else(corrupt)
    }

    pub(super) fn version(&self, field: &str) -> Result<u64, TxError> {
        self.body.get(field).and_then(Value::as_u64).ok_or_else(corrupt)
    }

    pub(super) fn timestamp(&self, field: &str) -> Result<Timestamp, TxError> {
        self.body
            .get(field)
            .and_then(Value::as_str)
            .and_then(|text| Timestamp::parse_from_rfc3339(text).ok())
            .ok_or_else(corrupt)
    }
}

/// 已落账回执形状损坏：失败关闭，不替调用方猜测。
fn corrupt() -> TxError {
    tracing::warn!("受限权利命令回执形状损坏");
    TxError::Store(RightsStoreError::Unavailable)
}

/// 账本命中首次回执；`rotated_key_replay` 表示当前密钥重放与旧密钥摘要匹配（密钥轮换后的同码重放）。
pub(super) struct Replay {
    pub(super) receipt: StoredReceipt,
    pub(super) rotated_key_replay: bool,
}

/// 先于一切业务判断：同 ID 同请求返回原回执，不同请求冲突，没有则是首次执行。
pub(super) async fn arbitrate(
    connection: &mut PgConnection,
    key: &LedgerKey,
) -> Result<Option<StoredReceipt>, TxError> {
    Ok(arbitrate_with_fallbacks(connection, key, &[]).await?.map(|replay| replay.receipt))
}

/// 同上，但对与旧数据密钥摘要匹配的核验重放标记为 `rotated_key_replay = true`，
/// 使存储层能按既有 `403 challenge_invalid` 语义失败关闭而不是误返回 `409 command_id_conflict`。
pub(super) async fn arbitrate_with_fallbacks(
    connection: &mut PgConnection,
    key: &LedgerKey,
    fallbacks: &[RequestHash],
) -> Result<Option<Replay>, TxError> {
    let Some(row) = read_row(connection, key.command_id).await? else {
        return Ok(None);
    };
    let digest: &[u8] = row.try_get("request_digest")?;
    if !(same_actor_and_target(&row, &key.identity())? && digest.len() == 32) {
        return Err(RightsStoreError::CommandIdConflict.into());
    }
    let current_same = bool::from(digest.ct_eq(key.request_digest.as_slice()));
    let fallback_match = fallbacks
        .iter()
        .fold(0_u8, |acc, fallback| acc | digest.ct_eq(fallback.as_bytes().as_slice()).unwrap_u8())
        == 1;
    if !current_same && !fallback_match {
        return Err(RightsStoreError::CommandIdConflict.into());
    }
    Ok(Some(Replay {
        receipt: StoredReceipt { body: row.try_get("result_body")? },
        rotated_key_replay: !current_same && fallback_match,
    }))
}

/// 回执公共头：schema 2、命令 ID、操作名与处置；`extra` 追加业务字段。
pub(super) fn body(key: &LedgerKey, disposition: &str, extra: Value) -> Value {
    receipt_body(key.operation, key.command_id, disposition, extra)
}

/// 追加首次回执。成功回执 `code` 为 `ok`；拒绝回执 `disposition` 为 `rejected` 并带固定错误码。
pub(super) async fn record(
    connection: &mut PgConnection,
    key: &LedgerKey,
    status: u16,
    code: &str,
    receipt: Value,
    now: Timestamp,
) -> Result<(), TxError> {
    let columns = JournalReceipt {
        schema_version: 2,
        replay_key_id: None,
        listing_id: None,
        status: i16::try_from(status)?,
        code,
        body: &receipt,
        created_at: Some(now),
    };
    insert_command(connection, &key.identity(), columns).await?;
    audit(connection, key, status, code, &receipt, now).await
}

/// 与回执同事务的追加审计（不变量 3、7、8）。
///
/// actor 归入既有的 `public_user` / `public` 分类（Admin 审计读口只接受既有四类）；actor_id 只写
/// `right_holder:<right_id>` 或固定的 `browser`，浏览器绑定摘要不出账本。元数据只放 right_id、
/// command_id 与结果码，挑战码、定位码与收件信息一律不进审计。
async fn audit(
    connection: &mut PgConnection,
    key: &LedgerKey,
    status: u16,
    code: &str,
    receipt: &Value,
    now: Timestamp,
) -> Result<(), TxError> {
    let right_id = match key.subject {
        Subject::RightHolder(right_id) => Some(right_id),
        Subject::Browser(_) => receipt
            .get("right_id")
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok()),
    };
    let actor_id = match key.subject {
        Subject::RightHolder(right_id) => format!("right_holder:{right_id}"),
        Subject::Browser(_) => "browser".to_owned(),
    };
    let (entity_type, entity_id) = match right_id {
        Some(right_id) => ("consignment_right", right_id),
        None => ("consignment_command", key.command_id),
    };
    let mut metadata = Map::new();
    metadata.insert("command_id".into(), json!(key.command_id));
    metadata.insert("result_code".into(), json!(code));
    if let Some(right_id) = right_id {
        metadata.insert("right_id".into(), json!(right_id));
    }
    insert_audit(
        connection,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::At(now),
            actor_type: "public_user",
            actor_id: &actor_id,
            action: &format!("consignment.right.{}", key.operation.trim_end_matches("_right")),
            entity_type,
            entity_id: &entity_id.to_string(),
            result: if status < 400 { "success" } else { "rejected" },
            request_id: None,
            source: "public",
            metadata: Value::Object(metadata),
        },
    )
    .await?;
    Ok(())
}

/// 拒绝回执：状态码与错误码取端口的固定映射。
pub(super) async fn record_rejection(
    connection: &mut PgConnection,
    key: &LedgerKey,
    error: RightsStoreError,
    now: Timestamp,
) -> Result<(), TxError> {
    let (status, code) = error.api_error();
    let receipt = body(key, "rejected", json!({ "code": code }));
    record(connection, key, status, code, receipt, now).await
}
