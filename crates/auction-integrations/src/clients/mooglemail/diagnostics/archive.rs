//! 异常证据的准备、认证归档及离线导出，不参与邮件业务决定。

use std::{path::PathBuf, sync::Arc, time::Duration};

use auction_application::mail::{
    MailDiagnosticContext, MailDiagnosticError, MailDiagnosticFuture, MailDiagnosticOutcome,
    MailDiagnosticReceipt, MailDiagnosticRecorder, MailMessage, PreparedMailEvidence,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    crypto, filesystem,
    payload::{self, SensitiveBytes},
};
use crate::keyring::Keyring;
use crate::safe_diagnostics;

/// 本地加密证据的目录、清理预算和父密钥来源。
#[derive(Debug, Clone)]
pub struct MoogleMailDiagnosticArchiveConfig {
    pub directory: PathBuf,
    pub retention: Duration,
    pub maximum_total_bytes: u64,
    pub key_source: String,
}

/// 使用独立域派生子密钥的文件适配器；所有落盘动作由文件锁串行化。
#[derive(Clone)]
pub struct MoogleMailDiagnosticArchive {
    config: MoogleMailDiagnosticArchiveConfig,
    keys: Arc<Keyring>,
}

/// 此明文类型只用于显式导出，不实现 Debug，销毁时清理正文副本。
#[derive(Serialize)]
struct DiagnosticExport {
    evidence_id: Uuid,
    context: payload::ContextWire,
    outcome: payload::OutcomeWire,
    body_available: bool,
    status: Option<u16>,
    payload_kind: String,
    payload_base64: Option<String>,
    payload_text: Option<String>,
}

impl Drop for DiagnosticExport {
    fn drop(&mut self) {
        for value in [&mut self.payload_base64, &mut self.payload_text].into_iter().flatten() {
            payload::clear_string(value);
        }
    }
}

impl MoogleMailDiagnosticArchive {
    /// 校验归档配置；不创建目录、不删除历史证据，也不改变业务配置。
    pub fn new(
        config: MoogleMailDiagnosticArchiveConfig,
        keys: Arc<Keyring>,
    ) -> Result<Self, MailDiagnosticError> {
        filesystem::validate_config(&config)?;
        if keys.domain().as_str() != config.key_source {
            return Err(MailDiagnosticError::InvalidContext);
        }
        Ok(Self { config, keys })
    }

    fn prepare(
        &self,
        context: MailDiagnosticContext,
        kind: &str,
        body: SensitiveBytes,
        status: Option<u16>,
        available: bool,
    ) -> Result<PreparedMailEvidence, MailDiagnosticError> {
        let context_wire = payload::context(&context)?;
        let id = Uuid::new_v4();
        let digest = auction_application::core::lower_hex(&Sha256::digest(&body.0));
        let key_id = self.keys.current_id().to_owned();
        let key = self.keys.resolve(&key_id).ok().ok_or(MailDiagnosticError::Authentication)?;
        let header = payload::PublicHeader {
            version: payload::FORMAT_VERSION,
            evidence_id: id,
            key_source: self.config.key_source.clone(),
            key_id: key_id.clone(),
            context: context_wire,
            outcome: payload::OutcomeWire { failure_code: "prepared".into(), decision_code: None },
            payload_kind: kind.into(),
            payload_bytes: body.0.len(),
            sha256: digest.clone(),
            body_available: available,
            status,
        };
        payload::validate_header(&header, id)?;
        let aad = authenticated_header(&header)?;
        let encrypted = crypto::seal(key, &self.config.key_source, &aad, &body.0)?;
        let encrypted = pack_prepared_ciphertext(&key_id, &encrypted)?;
        let prepared = PreparedMailEvidence::new(id, context, encrypted, body.0.len(), digest);
        Ok(if kind == "raw_response" {
            prepared.with_response_metadata(status, available)
        } else {
            prepared
        })
    }

    fn retain_blocking(
        &self,
        prepared: PreparedMailEvidence,
        outcome: MailDiagnosticOutcome,
    ) -> Result<MailDiagnosticReceipt, MailDiagnosticError> {
        let (key_id, prepared_ciphertext) = unpack_prepared_ciphertext(prepared.ciphertext())?;
        let key = self.keys.resolve(key_id).ok().ok_or(MailDiagnosticError::Authentication)?;
        let header = payload::PublicHeader {
            version: payload::FORMAT_VERSION,
            evidence_id: prepared.evidence_id(),
            key_source: self.config.key_source.clone(),
            key_id: key_id.to_owned(),
            context: payload::context(prepared.context())?,
            outcome: payload::OutcomeWire { failure_code: "prepared".into(), decision_code: None },
            payload_kind: prepared.payload_kind().to_owned(),
            payload_bytes: prepared.plaintext_bytes(),
            sha256: prepared.sha256().into(),
            body_available: prepared.body_available(),
            status: prepared.status(),
        };
        payload::validate_header(&header, prepared.evidence_id())?;
        let body = crypto::open(
            key,
            &self.config.key_source,
            &authenticated_header(&header)?,
            prepared_ciphertext,
        )?;
        verify_payload(&header, &body.0)?;
        let active_key_id = self.keys.current_id().to_owned();
        let active_key =
            self.keys.resolve(&active_key_id).ok().ok_or(MailDiagnosticError::Authentication)?;
        let final_header = payload::PublicHeader {
            key_id: active_key_id,
            outcome: payload::outcome(&outcome)?,
            ..header
        };
        let ciphertext = crypto::seal(
            active_key,
            &self.config.key_source,
            &authenticated_header(&final_header)?,
            &body.0,
        )?;
        filesystem::persist(&self.config, &final_header, &ciphertext)?;
        Ok(MailDiagnosticReceipt {
            evidence_id: prepared.evidence_id(),
            plaintext_bytes: prepared.plaintext_bytes(),
            sha256: prepared.sha256().to_owned(),
            body_available: final_header.body_available,
        })
    }
}

impl MailDiagnosticRecorder for MoogleMailDiagnosticArchive {
    fn prepare_message(
        &self,
        context: MailDiagnosticContext,
        message: &MailMessage,
    ) -> Result<PreparedMailEvidence, MailDiagnosticError> {
        if message.validate().is_err() {
            return Err(MailDiagnosticError::InvalidMessage);
        }
        self.prepare(context, "parsed_message", payload::parsed_message(message)?, None, true)
    }

    fn retain(
        &self,
        prepared: PreparedMailEvidence,
        outcome: MailDiagnosticOutcome,
    ) -> MailDiagnosticFuture<'_, MailDiagnosticReceipt> {
        let archive = self.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || archive.retain_blocking(prepared, outcome))
                .await
                .map_err(safe_diagnostics::error_map(
                    "mooglemail_diagnostics",
                    "retain_join",
                    || MailDiagnosticError::Io,
                ))?
        })
    }

    fn retain_response(
        &self,
        context: MailDiagnosticContext,
        status: Option<u16>,
        body: Option<&[u8]>,
        outcome: MailDiagnosticOutcome,
    ) -> MailDiagnosticFuture<'_, MailDiagnosticReceipt> {
        // 超大正文先在调用线程按长度拒绝，避免为注定失败的输入复制整份正文。
        if body.is_some_and(|bytes| bytes.len() > payload::MAX_PAYLOAD) {
            return Box::pin(async {
                Err::<MailDiagnosticReceipt, _>(MailDiagnosticError::PayloadTooLarge)
            });
        }
        let body = body.map(<[u8]>::to_vec);
        let archive = self.clone();
        Box::pin(async move {
            // 序列化、摘要与 AES 封装都是 CPU/分配工作：放进阻塞线程，调用方的证据预算
            // 才能同时约束准备与落盘，而不是只约束磁盘写入。
            tokio::task::spawn_blocking(move || {
                let prepared = archive.prepare_response(context, status, body.as_deref())?;
                archive.retain_blocking(prepared, outcome)
            })
            .await
            .map_err(safe_diagnostics::error_map(
                "mooglemail_diagnostics",
                "retain_response_join",
                || MailDiagnosticError::Io,
            ))?
        })
    }

    fn prepare_response(
        &self,
        context: MailDiagnosticContext,
        status: Option<u16>,
        body: Option<&[u8]>,
    ) -> Result<PreparedMailEvidence, MailDiagnosticError> {
        if body.is_some_and(|bytes| bytes.len() > payload::MAX_PAYLOAD) {
            return Err(MailDiagnosticError::PayloadTooLarge);
        }
        let available = body.is_some();
        let bytes = SensitiveBytes(body.unwrap_or_default().to_vec());
        self.prepare(context, "raw_response", bytes, status, available)
    }
}

/// 按配置目录中的 UUID 验证、解密并导出到全新私有文件，绝不向 stdout 输出正文。
pub fn export_mooglemail_diagnostic(
    config: MoogleMailDiagnosticArchiveConfig,
    keyrings: Vec<Arc<Keyring>>,
    evidence_id: Uuid,
    output: PathBuf,
) -> Result<(), MailDiagnosticError> {
    let (header, ciphertext) = filesystem::read(&config, evidence_id)?;
    payload::validate_header(&header, evidence_id)?;
    // 归档头部记录写入时的域；只在该域的密钥环内解析旧 key ID，不跨域回退。
    let keys = keyrings
        .iter()
        .find(|keys| keys.domain().as_str() == header.key_source)
        .ok_or(MailDiagnosticError::Authentication)?;
    let data_key = keys.resolve(&header.key_id).ok().ok_or(MailDiagnosticError::Authentication)?;
    let plain =
        crypto::open(data_key, &header.key_source, &authenticated_header(&header)?, &ciphertext)?;
    verify_payload(&header, &plain.0)?;
    let (payload_base64, payload_text) = if header.body_available {
        (Some(BASE64.encode(&plain.0)), std::str::from_utf8(&plain.0).ok().map(str::to_owned))
    } else {
        (None, None)
    };
    let export = DiagnosticExport {
        evidence_id,
        context: header.context,
        outcome: header.outcome,
        body_available: header.body_available,
        status: header.status,
        payload_kind: header.payload_kind,
        payload_base64,
        payload_text,
    };
    let bytes = SensitiveBytes(serde_json::to_vec_pretty(&export).map_err(
        safe_diagnostics::error_map("mooglemail_diagnostics", "encode_export", || {
            MailDiagnosticError::Serialization
        }),
    )?);
    filesystem::write_private_export(&output, &bytes.0)
}

fn pack_prepared_ciphertext(
    key_id: &str,
    ciphertext: &[u8],
) -> Result<Vec<u8>, MailDiagnosticError> {
    let key_length =
        u32::try_from(key_id.len()).map_err(|_| MailDiagnosticError::Authentication)?;
    let capacity = 4_usize
        .checked_add(key_id.len())
        .and_then(|length| length.checked_add(ciphertext.len()))
        .ok_or(MailDiagnosticError::Authentication)?;
    let mut packed = Vec::with_capacity(capacity);
    packed.extend_from_slice(&key_length.to_be_bytes());
    packed.extend_from_slice(key_id.as_bytes());
    packed.extend_from_slice(ciphertext);
    Ok(packed)
}

fn unpack_prepared_ciphertext(value: &[u8]) -> Result<(&str, &[u8]), MailDiagnosticError> {
    let length_bytes: [u8; 4] = value
        .get(..4)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(MailDiagnosticError::Authentication)?;
    let key_length = usize::try_from(u32::from_be_bytes(length_bytes))
        .map_err(|_| MailDiagnosticError::Authentication)?;
    let ciphertext_start =
        4_usize.checked_add(key_length).ok_or(MailDiagnosticError::Authentication)?;
    let key_id = std::str::from_utf8(
        value.get(4..ciphertext_start).ok_or(MailDiagnosticError::Authentication)?,
    )
    .map_err(|_| MailDiagnosticError::Authentication)?;
    let ciphertext = value
        .get(ciphertext_start..)
        .filter(|ciphertext| !ciphertext.is_empty())
        .ok_or(MailDiagnosticError::Authentication)?;
    if key_id.is_empty() {
        return Err(MailDiagnosticError::Authentication);
    }
    Ok((key_id, ciphertext))
}

fn authenticated_header(header: &payload::PublicHeader) -> Result<Vec<u8>, MailDiagnosticError> {
    let encoded = serde_json::to_vec(header).map_err(safe_diagnostics::error_map(
        "mooglemail_diagnostics",
        "encode_authenticated_header",
        || MailDiagnosticError::Serialization,
    ))?;
    Ok(crypto::aad(&encoded))
}

fn verify_payload(header: &payload::PublicHeader, body: &[u8]) -> Result<(), MailDiagnosticError> {
    if body.len() != header.payload_bytes
        || auction_application::core::lower_hex(&Sha256::digest(body)) != header.sha256
    {
        return Err(MailDiagnosticError::Authentication);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use auction_application::mail::MailDiagnosticError;

    use super::{pack_prepared_ciphertext, unpack_prepared_ciphertext};

    #[test]
    fn prepared_ciphertext_round_trips_key_id_and_payload() {
        let packed = pack_prepared_ciphertext("key-1", b"sealed")
            .unwrap_or_else(|error| panic!("打包应成功: {error:?}"));
        assert_eq!(&packed[..4], &5_u32.to_be_bytes());
        let (key_id, ciphertext) = unpack_prepared_ciphertext(&packed)
            .unwrap_or_else(|error| panic!("解包应成功: {error:?}"));
        assert_eq!((key_id, ciphertext), ("key-1", &b"sealed"[..]));
    }

    #[test]
    fn malformed_prepared_ciphertext_fails_closed() {
        let mut bad_utf8 = 2_u32.to_be_bytes().to_vec();
        bad_utf8.extend_from_slice(&[0xff, 0xfe, 1]);
        let cases: [Vec<u8>; 7] = [
            vec![],
            vec![0, 0, 0],
            // 声明的密钥 ID 长度超出实际数据
            [9_u32.to_be_bytes().as_slice(), b"ab"].concat(),
            // 空密钥 ID
            [0_u32.to_be_bytes().as_slice(), b"x"].concat(),
            // 缺少密文
            [1_u32.to_be_bytes().as_slice(), b"k"].concat(),
            bad_utf8,
            u32::MAX.to_be_bytes().to_vec(),
        ];
        for case in cases {
            assert!(
                matches!(
                    unpack_prepared_ciphertext(&case),
                    Err(MailDiagnosticError::Authentication)
                ),
                "应失败关闭: {case:?}"
            );
        }
    }
}
