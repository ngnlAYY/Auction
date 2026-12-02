//! 加密载荷和公开认证头的闭集校验，以及敏感临时缓冲的清理。

use std::io::{self, Write};

use auction_application::mail::{
    MailDiagnosticContext, MailDiagnosticError, MailDiagnosticOutcome, MailDiagnosticStage,
    MailMessage,
};
use serde::{Deserialize, Serialize};

use crate::safe_diagnostics;

pub const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
pub const FORMAT_VERSION: u8 = 2;
struct LimitedPayloadWriter<'a>(&'a mut Vec<u8>);

impl Write for LimitedPayloadWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(end) = self.0.len().checked_add(bytes.len()) else {
            return Err(io::Error::other("diagnostic payload too large"));
        };
        if end > MAX_PAYLOAD {
            return Err(io::Error::other("diagnostic payload too large"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 临时明文不实现 Debug；正常和提前返回都会尽力清零当前分配。
pub(super) struct SensitiveBytes(pub(super) Vec<u8>);

impl Drop for SensitiveBytes {
    fn drop(&mut self) {
        // 普通 fill(0) 在释放前可能被优化成死存储；复用 volatile 清零。
        crate::clients::mooglemail::wipe_bytes(&mut self.0);
    }
}

pub(super) fn clear_string(value: &mut String) {
    let mut bytes = std::mem::take(value).into_bytes();
    crate::clients::mooglemail::wipe_bytes(&mut bytes);
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContextWire {
    pub stage: String,
    pub operation: String,
    pub world_id: String,
    pub mailbox_key: Option<String>,
    pub external_mail_id: Option<String>,
    /// 装备诊断的关联字段；None 时省略以保持既有 AAD 字节不变。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_equipment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_position: Option<u16>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OutcomeWire {
    pub failure_code: String,
    pub decision_code: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PublicHeader {
    pub version: u8,
    pub evidence_id: uuid::Uuid,
    pub key_source: String,
    pub key_id: String,
    pub context: ContextWire,
    pub outcome: OutcomeWire,
    pub payload_kind: String,
    pub payload_bytes: usize,
    pub sha256: String,
    pub body_available: bool,
    pub status: Option<u16>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ParsedMessagePayload {
    pub received_at: String,
    pub sender: String,
    pub subject: String,
    pub body: String,
    pub credits: i64,
    pub cod: i64,
    pub attachments: Vec<(String, String)>,
    pub returnable: bool,
    pub claimable: bool,
    pub content_digest: String,
}

impl Drop for ParsedMessagePayload {
    fn drop(&mut self) {
        clear_string(&mut self.sender);
        clear_string(&mut self.subject);
        clear_string(&mut self.body);
        for (_, key) in &mut self.attachments {
            clear_string(key);
        }
    }
}

pub fn context(c: &MailDiagnosticContext) -> Result<ContextWire, MailDiagnosticError> {
    if c.operation.is_empty()
        || c.operation.len() > 128
        || !code(&c.operation)
        || c.world_id.len() > 16
        || !matches!(c.world_id.as_str(), "main" | "isekai")
        || !valid_opt(&c.mailbox_key, 256)
        || !valid_opt(&c.external_mail_id, 512)
        || !valid_equipment_id(&c.external_equipment_id)
        || c.attachment_position.is_some_and(|position| !(1..=1000).contains(&position))
        || c.external_equipment_id.is_some() != c.attachment_position.is_some()
    {
        return Err(MailDiagnosticError::InvalidContext);
    }
    Ok(ContextWire {
        stage: match c.stage {
            MailDiagnosticStage::Transport => "transport",
            MailDiagnosticStage::Parse => "parse",
            MailDiagnosticStage::Business => "business",
        }
        .into(),
        operation: c.operation.clone(),
        world_id: c.world_id.clone(),
        mailbox_key: c.mailbox_key.clone(),
        external_mail_id: c.external_mail_id.clone(),
        external_equipment_id: c.external_equipment_id.clone(),
        attachment_position: c.attachment_position,
    })
}
pub fn outcome(o: &MailDiagnosticOutcome) -> Result<OutcomeWire, MailDiagnosticError> {
    if !code(&o.failure_code)
        || o.failure_code.len() > 128
        || o.decision_code.as_ref().is_some_and(|v| v.len() > 128 || !code(v))
    {
        return Err(MailDiagnosticError::InvalidOutcome);
    }
    Ok(OutcomeWire { failure_code: o.failure_code.clone(), decision_code: o.decision_code.clone() })
}
pub fn code(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}
fn valid_opt(v: &Option<String>, max: usize) -> bool {
    v.as_ref().is_none_or(|s| {
        !s.is_empty() && s.len() <= max && s == s.trim() && !s.chars().any(char::is_control)
    })
}

fn valid_equipment_id(value: &Option<String>) -> bool {
    value.as_ref().is_none_or(|value| {
        !value.is_empty() && value.len() <= 64 && value.bytes().all(|byte| byte.is_ascii_digit())
    })
}
pub fn validate_status(status: Option<u16>) -> Result<(), MailDiagnosticError> {
    status.is_none_or(|s| (100..=599).contains(&s)).ok_or(MailDiagnosticError::InvalidContext)
}
pub fn parsed_message(message: &MailMessage) -> Result<SensitiveBytes, MailDiagnosticError> {
    let mut value = ParsedMessagePayload {
        received_at: message.received_at.to_rfc3339(),
        sender: message.sender.clone(),
        subject: message.subject.clone(),
        body: message.body.clone(),
        credits: message.credits,
        cod: message.cod,
        attachments: Vec::with_capacity(message.attachments.len()),
        returnable: message.returnable,
        claimable: message.claimable,
        content_digest: auction_application::core::lower_hex(&message.content_digest),
    };
    // EquipmentKey 的公开格式化会脱敏，只在此短生命周期加密边界内读取真实字节。
    for attachment in &message.attachments {
        let key = attachment
            .key
            .with_bytes(|raw| std::str::from_utf8(raw).map(str::to_owned))
            .map_err(safe_diagnostics::error_map(
                "mooglemail_diagnostics",
                "open_attachment_key",
                || MailDiagnosticError::InvalidMessage,
            ))?
            .map_err(safe_diagnostics::error_map(
                "mooglemail_diagnostics",
                "decode_attachment_key",
                || MailDiagnosticError::InvalidMessage,
            ))?;
        value.attachments.push((attachment.external_equipment_id.clone(), key));
    }
    // JSON 包装（键名、转义与附件键）一定大于原始正文字节；预留头部与转义余量，
    // 避免常规写入扩容时把已含明文的旧缓冲释放而不清零。
    let overhead = 512_usize
        .saturating_add(value.sender.len())
        .saturating_add(value.subject.len())
        .saturating_add(
            value
                .attachments
                .iter()
                .map(|(external_id, key)| {
                    external_id.len().saturating_add(key.len()).saturating_add(8)
                })
                .sum::<usize>(),
        );
    let capacity = message.body.len().saturating_add(overhead).min(MAX_PAYLOAD);
    let mut encoded = SensitiveBytes(Vec::with_capacity(capacity));
    if let Err(error) = serde_json::to_writer(&mut LimitedPayloadWriter(&mut encoded.0), &value) {
        return Err(if error.is_io() {
            MailDiagnosticError::PayloadTooLarge
        } else {
            MailDiagnosticError::Serialization
        });
    }
    Ok(SensitiveBytes(std::mem::take(&mut encoded.0)))
}

/// 验证文件名身份及所有公开头字段；头部还必须通过 AEAD 认证才能被信任。
pub(super) fn validate_header(
    header: &PublicHeader,
    evidence_id: uuid::Uuid,
) -> Result<(), MailDiagnosticError> {
    let stage = match header.context.stage.as_str() {
        "transport" => MailDiagnosticStage::Transport,
        "parse" => MailDiagnosticStage::Parse,
        "business" => MailDiagnosticStage::Business,
        _ => return Err(MailDiagnosticError::Authentication),
    };
    context(&MailDiagnosticContext {
        stage,
        operation: header.context.operation.clone(),
        world_id: header.context.world_id.clone(),
        mailbox_key: header.context.mailbox_key.clone(),
        external_mail_id: header.context.external_mail_id.clone(),
        external_equipment_id: header.context.external_equipment_id.clone(),
        attachment_position: header.context.attachment_position,
    })?;
    outcome(&MailDiagnosticOutcome {
        failure_code: header.outcome.failure_code.clone(),
        decision_code: header.outcome.decision_code.clone(),
    })?;
    validate_status(header.status)?;
    if evidence_id.is_nil()
        || header.evidence_id != evidence_id
        || header.version != FORMAT_VERSION
        || !matches!(header.key_source.as_str(), "credential" | "equipment" | "mail_diagnostics")
        || header.key_id.len() > 64
        || !code(&header.key_id)
        || header.payload_bytes > MAX_PAYLOAD
        || header.sha256.len() != 64
        || !header.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !matches!(header.payload_kind.as_str(), "raw_response" | "parsed_message")
        || (!header.body_available
            && (header.payload_bytes != 0 || header.payload_kind != "raw_response"))
        || (header.payload_kind == "parsed_message"
            && (header.status.is_some() || header.context.stage != "business"))
        || (header.payload_kind == "raw_response" && header.context.stage == "business")
    {
        return Err(MailDiagnosticError::Authentication);
    }
    Ok(())
}
