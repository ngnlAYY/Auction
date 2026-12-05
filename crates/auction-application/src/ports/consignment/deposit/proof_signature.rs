//! 处置证明的适配器签名与存储验证。
//!
//! 适配器在计算 `proof_digest` 的同一点用当前签名密钥对规范元组做 HMAC-SHA256；
//! 存储只接受能按 key ID 在同一密钥环内重新计算并恒时比较通过的证明。密钥环包含
//! 当前密钥与轮换期内保留的旧密钥；未知/已移除的 key ID 一律失败关闭。
//!
//! 签名覆盖 `(work_id, decision_id, delivery_id, fence, attempt_id, action,
//! validator_version, proof_digest)`，不覆盖观察 UUID；观察身份仍由摘要与签收状态派生。

use std::collections::HashSet;
use std::fmt;

use auction_domain::valid_key_id;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use thiserror::Error;
use uuid::Uuid;

use super::disposition::DispositionAction;

/// 证明签名域分隔符；与证明摘要、数据密钥和会话 HMAC 均不同域。
pub const DISPOSITION_PROOF_SIGNATURE_DOMAIN: &[u8] =
    b"auction/consignment/disposition-proof-signature/v1";

/// HMAC-SHA256 标签长度。
pub const DISPOSITION_PROOF_SIGNATURE_BYTES: usize = 32;

/// 密钥环装配或签名验证错误；不包含密钥材料。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DispositionProofSignatureError {
    /// key ID 不符合 1–64 字节标识规则。
    #[error("处置证明签名密钥标识无效")]
    InvalidKeyId,
    /// 同一密钥环内 key ID 重复。
    #[error("处置证明签名密钥标识重复")]
    DuplicateKeyId,
    /// 当前密钥同时出现在旧密钥列表。
    #[error("当前处置证明签名密钥不能同时出现在旧密钥列表")]
    CurrentKeyDuplicated,
    /// 密钥材料不是 32 字节标准 Base64。
    #[error("处置证明签名密钥材料无效")]
    InvalidKeyMaterial,
    /// 签名引用的 key ID 不在当前密钥环内。
    #[error("处置证明签名引用了未知密钥标识")]
    UnknownKeyId,
    /// HMAC 标签不匹配或长度不符。
    #[error("处置证明签名无效")]
    InvalidSignature,
}

fn invalid_key_material(error: impl std::fmt::Debug) -> DispositionProofSignatureError {
    let _ = std::hint::black_box(error);
    DispositionProofSignatureError::InvalidKeyMaterial
}

fn invalid_signature(error: impl std::fmt::Debug) -> DispositionProofSignatureError {
    let _ = std::hint::black_box(error);
    DispositionProofSignatureError::InvalidSignature
}

/// 被签名的规范元组；所有字段都来自适配器写后证明的同一份事实。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispositionProofTuple<'a> {
    /// 工作 UUID。
    pub work_id: Uuid,
    /// 最终决定 UUID。
    pub decision_id: Uuid,
    /// 投递 UUID。
    pub delivery_id: Uuid,
    /// 原起写 fence。
    pub fence: u64,
    /// 原 attempt UUID。
    pub attempt_id: Uuid,
    /// 资产动作。
    pub action: DispositionAction,
    /// 验证器版本。
    pub validator_version: &'a str,
    /// 适配器计算的证明摘要。
    pub proof_digest: [u8; 32],
}

impl DispositionProofTuple<'_> {
    fn update(&self, mac: &mut Hmac<Sha256>) {
        mac.update(DISPOSITION_PROOF_SIGNATURE_DOMAIN);
        mac.update(b"\0");
        mac.update(self.work_id.as_bytes());
        mac.update(self.decision_id.as_bytes());
        mac.update(self.delivery_id.as_bytes());
        mac.update(&self.fence.to_be_bytes());
        mac.update(self.attempt_id.as_bytes());
        update_text(mac, self.action.as_str());
        update_text(mac, self.validator_version);
        mac.update(&self.proof_digest);
    }
}

fn update_text(mac: &mut Hmac<Sha256>, value: &str) {
    mac.update(&(value.len() as u64).to_be_bytes());
    mac.update(value.as_bytes());
}

/// 单一签名密钥；材料只在装配根读取，`Debug` 只显示 key ID。
#[derive(Clone)]
pub struct DispositionProofKey {
    id: String,
    material: [u8; DISPOSITION_PROOF_SIGNATURE_BYTES],
}

impl DispositionProofKey {
    /// 由非秘密 key ID 与 32 字节标准 Base64 材料装配；解析与复制后的临时缓冲均做防优化清零。
    pub fn from_base64(id: &str, encoded: &str) -> Result<Self, DispositionProofSignatureError> {
        if !valid_key_id(id) {
            return Err(DispositionProofSignatureError::InvalidKeyId);
        }
        let mut decoded = BASE64.decode(encoded).map_err(invalid_key_material)?;
        let result = <[u8; DISPOSITION_PROOF_SIGNATURE_BYTES]>::try_from(decoded.as_slice());
        crate::mail::zeroize_bytes(&mut decoded);
        let mut material = result.map_err(invalid_key_material)?;
        let key = Self::from_material(id, material);
        crate::mail::zeroize_bytes(&mut material);
        Ok(key)
    }

    /// 由非秘密 key ID 与固定长度材料装配。
    pub fn from_material(id: &str, material: [u8; DISPOSITION_PROOF_SIGNATURE_BYTES]) -> Self {
        Self { id: id.to_owned(), material }
    }

    /// 非秘密 key ID。
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for DispositionProofKey {
    fn drop(&mut self) {
        crate::mail::zeroize_bytes(&mut self.material);
    }
}

impl fmt::Debug for DispositionProofKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("DispositionProofKey").field("id", &self.id).finish()
    }
}

/// 当前签名密钥 + 轮换期内保留的旧密钥。
#[derive(Clone)]
pub struct DispositionProofKeyRing {
    current: DispositionProofKey,
    previous: Vec<DispositionProofKey>,
}

impl DispositionProofKeyRing {
    /// 装配并校验 key ID；当前密钥不得重复出现在旧密钥列表。
    pub fn new(
        current: DispositionProofKey,
        previous: Vec<DispositionProofKey>,
    ) -> Result<Self, DispositionProofSignatureError> {
        if !valid_key_id(&current.id) {
            return Err(DispositionProofSignatureError::InvalidKeyId);
        }
        if previous.iter().any(|key| key.id == current.id) {
            return Err(DispositionProofSignatureError::CurrentKeyDuplicated);
        }
        let mut seen = HashSet::with_capacity(previous.len());
        for key in &previous {
            if !valid_key_id(&key.id) {
                return Err(DispositionProofSignatureError::InvalidKeyId);
            }
            if !seen.insert(key.id.as_str()) {
                return Err(DispositionProofSignatureError::DuplicateKeyId);
            }
        }
        Ok(Self { current, previous })
    }

    /// 由当前与旧密钥的 (id, Base64) 对装配；当前密钥在前。
    pub fn from_base64<'a>(
        current: (&str, &str),
        previous: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, DispositionProofSignatureError> {
        let current = DispositionProofKey::from_base64(current.0, current.1)?;
        let previous = previous
            .into_iter()
            .map(|(id, encoded)| DispositionProofKey::from_base64(id, encoded))
            .collect::<Result<Vec<_>, _>>()?;
        Self::new(current, previous)
    }

    /// 当前写入密钥的 key ID。
    pub fn current_key_id(&self) -> &str {
        self.current.id()
    }

    /// 用当前密钥签名；返回 key ID 与 32 字节 HMAC 标签。
    pub fn sign(
        &self,
        tuple: &DispositionProofTuple<'_>,
    ) -> Result<DispositionProofSignature, DispositionProofSignatureError> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.current.material).map_err(invalid_key_material)?;
        tuple.update(&mut mac);
        Ok(DispositionProofSignature {
            key_id: self.current.id.clone(),
            mac: mac.finalize().into_bytes().into(),
        })
    }

    /// 按 key ID 在密钥环内解析并用 `Mac::verify_slice` 恒时比较。
    pub fn verify(
        &self,
        tuple: &DispositionProofTuple<'_>,
        key_id: &str,
        signature: &[u8; DISPOSITION_PROOF_SIGNATURE_BYTES],
    ) -> Result<(), DispositionProofSignatureError> {
        let key = self.resolve(key_id)?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&key.material).map_err(invalid_key_material)?;
        tuple.update(&mut mac);
        mac.verify_slice(signature).map_err(invalid_signature)
    }

    fn resolve(
        &self,
        key_id: &str,
    ) -> Result<&DispositionProofKey, DispositionProofSignatureError> {
        if self.current.id == key_id {
            return Ok(&self.current);
        }
        self.previous
            .iter()
            .find(|key| key.id == key_id)
            .ok_or(DispositionProofSignatureError::UnknownKeyId)
    }
}

impl fmt::Debug for DispositionProofKeyRing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DispositionProofKeyRing")
            .field("current_key_id", &self.current.id)
            .field(
                "previous_key_ids",
                &self.previous.iter().map(DispositionProofKey::id).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// 适配器产出的签名；与 `proof_digest` 一起进入证明投影。
/// `Debug` 只展示非秘密 `key_id`，隐去 32 字节 HMAC 标签。
#[derive(Clone, PartialEq, Eq)]
pub struct DispositionProofSignature {
    key_id: String,
    mac: [u8; DISPOSITION_PROOF_SIGNATURE_BYTES],
}

impl fmt::Debug for DispositionProofSignature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DispositionProofSignature")
            .field("key_id", &self.key_id)
            .field("mac", &"[REDACTED]")
            .finish()
    }
}

impl DispositionProofSignature {
    /// 构造已知签名，供适配器投影与测试；材料校验由密钥环负责。
    pub fn new(key_id: String, mac: [u8; DISPOSITION_PROOF_SIGNATURE_BYTES]) -> Self {
        Self { key_id, mac }
    }

    /// 非秘密 key ID。
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// 32 字节 HMAC 标签。
    pub const fn mac(&self) -> &[u8; DISPOSITION_PROOF_SIGNATURE_BYTES] {
        &self.mac
    }
}

#[cfg(test)]
mod tests {
    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    use uuid::Uuid;

    use super::{
        DispositionProofKey, DispositionProofKeyRing, DispositionProofSignatureError,
        DispositionProofTuple,
    };
    use crate::ports::consignment::DispositionAction;

    fn key_id() -> &'static str {
        "disposition-proof-2026-11"
    }

    fn material(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    fn ring() -> DispositionProofKeyRing {
        DispositionProofKeyRing::new(
            DispositionProofKey::from_material(key_id(), material(7)),
            vec![DispositionProofKey::from_material("disposition-proof-2025-11", material(6))],
        )
        .expect("测试密钥环有效")
    }

    fn tuple(proof_digest: [u8; 32]) -> DispositionProofTuple<'static> {
        DispositionProofTuple {
            work_id: Uuid::from_u128(1),
            decision_id: Uuid::from_u128(2),
            delivery_id: Uuid::from_u128(3),
            fence: 9,
            attempt_id: Uuid::from_u128(4),
            action: DispositionAction::Take,
            validator_version: "mooglemail-consignment-disposition-v1-unsigned",
            proof_digest,
        }
    }

    #[test]
    fn valid_signature_round_trips_and_previous_key_is_accepted() {
        let ring = ring();
        let tuple = tuple([8; 32]);
        let signature = ring.sign(&tuple).expect("签名");
        assert_eq!(signature.key_id(), key_id());
        ring.verify(&tuple, signature.key_id(), signature.mac()).expect("当前密钥签名有效");

        let previous = DispositionProofKey::from_material("disposition-proof-2025-11", material(6));
        let expected = {
            let mut mac = Hmac::<Sha256>::new_from_slice(&previous.material).expect("HMAC");
            tuple.update(&mut mac);
            mac.finalize().into_bytes()
        };
        ring.verify(&tuple, "disposition-proof-2025-11", &expected.into())
            .expect("保留的旧密钥签名仍可验证");
    }

    #[test]
    fn every_tuple_field_is_bound_by_the_signature() {
        let ring = ring();
        let base = tuple([8; 32]);
        let signature = ring.sign(&base).expect("签名");
        let mut tampered = base;
        tampered.work_id = Uuid::from_u128(99);
        assert_eq!(
            ring.verify(&tampered, signature.key_id(), signature.mac()),
            Err(DispositionProofSignatureError::InvalidSignature)
        );
        let mut tampered = base;
        tampered.decision_id = Uuid::from_u128(99);
        assert!(ring.verify(&tampered, signature.key_id(), signature.mac()).is_err());
        let mut tampered = base;
        tampered.delivery_id = Uuid::from_u128(99);
        assert!(ring.verify(&tampered, signature.key_id(), signature.mac()).is_err());
        let mut tampered = base;
        tampered.fence = 10;
        assert!(ring.verify(&tampered, signature.key_id(), signature.mac()).is_err());
        let mut tampered = base;
        tampered.attempt_id = Uuid::from_u128(99);
        assert!(ring.verify(&tampered, signature.key_id(), signature.mac()).is_err());
        let mut tampered = base;
        tampered.action = DispositionAction::Return;
        assert!(ring.verify(&tampered, signature.key_id(), signature.mac()).is_err());
        let mut tampered = base;
        tampered.validator_version = "other-version";
        assert!(ring.verify(&tampered, signature.key_id(), signature.mac()).is_err());
        let tampered = tuple([9; 32]);
        assert!(ring.verify(&tampered, signature.key_id(), signature.mac()).is_err());
    }

    #[test]
    fn unknown_key_id_and_tampered_tag_are_rejected() {
        let ring = ring();
        let tuple = tuple([8; 32]);
        let signature = ring.sign(&tuple).expect("签名");
        assert_eq!(
            ring.verify(&tuple, "disposition-proof-2024-11", signature.mac()),
            Err(DispositionProofSignatureError::UnknownKeyId)
        );
        let mut bad = *signature.mac();
        bad[0] ^= 0x01;
        assert_eq!(
            ring.verify(&tuple, signature.key_id(), &bad),
            Err(DispositionProofSignatureError::InvalidSignature)
        );
    }

    #[test]
    fn duplicate_key_ids_and_bad_material_are_rejected() {
        assert_eq!(
            DispositionProofKeyRing::new(
                DispositionProofKey::from_material(key_id(), material(7)),
                vec![DispositionProofKey::from_material(key_id(), material(6))],
            )
            .unwrap_err(),
            DispositionProofSignatureError::CurrentKeyDuplicated
        );
        assert_eq!(
            DispositionProofKeyRing::new(
                DispositionProofKey::from_material(key_id(), material(7)),
                vec![
                    DispositionProofKey::from_material("disposition-proof-2025-11", material(6)),
                    DispositionProofKey::from_material("disposition-proof-2025-11", material(5)),
                ],
            )
            .unwrap_err(),
            DispositionProofSignatureError::DuplicateKeyId
        );
        assert_eq!(
            DispositionProofKey::from_base64(
                "bad key id",
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
            )
            .unwrap_err(),
            DispositionProofSignatureError::InvalidKeyId
        );
        assert_eq!(
            DispositionProofKey::from_base64(key_id(), "not-base64").unwrap_err(),
            DispositionProofSignatureError::InvalidKeyMaterial
        );
        assert_eq!(
            DispositionProofKey::from_base64(key_id(), &BASE64.encode([0; 31]),).unwrap_err(),
            DispositionProofSignatureError::InvalidKeyMaterial
        );
    }

    #[test]
    fn debug_never_prints_key_material() {
        let ring = ring();
        let text = format!("{ring:?}");
        assert!(text.contains(key_id()));
        assert!(!text.contains(&BASE64.encode([7_u8; 32])));
        let signature = ring.sign(&tuple([8; 32])).expect("签名");
        let sig_text = format!("{signature:?}");
        assert!(sig_text.contains(key_id()));
        assert!(sig_text.contains("[REDACTED]"));
        assert!(!sig_text.contains(&format!("{:?}", signature.mac())));
    }
}
