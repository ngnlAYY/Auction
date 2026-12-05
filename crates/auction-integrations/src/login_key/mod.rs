//! 用户登录 key 的签发、Admin 手工封装与受控解密；Users owner 只见 SHA-256
//! 摘要与 AES-256-GCM 信封，AAD 绑定用户 UUID、指纹绑定用途。Delivery 在发送时
//! 解密，Admin 创建/签发命令及其幂等重放通过专用 opener 返回生成的 key。
//! Admin 手工 key 保留旧版 32–256 字节闭集，Worker 解密只接受系统签发的 canonical Base64URL。

use std::{fmt, sync::Arc};

use auction_application::admin::{AdminLoginKeyIssuer, AdminLoginKeyOpener, AdminUserKeyIssue};
use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;
use auction_application::core::diagnostics::DiagnosticContext;
use auction_application::mail::{
    MailLoginKey, MailLoginKeyEnvelope, MailLoginKeyEnvelopeReader, MailLoginKeyIssue,
    MailLoginKeyIssuer, MailLoginKeyReader, MailProcessingError, zeroize_bytes,
};
use auction_domain::DataKeyDomain;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom, SystemRandom};
use uuid::Uuid;

use crate::DataKey;
use crate::cryptobox::envelope::{OpenError, SealError, SecretPurpose, open_secret, seal_secret};
use crate::keyring::{Keyring, KeyringError};
use crate::safe_diagnostics;

const LOGIN_KEY_ENTROPY_BYTES: usize = 32;

/// 登录 key 加解密错误；对外统一映射为不暴露细节的应用错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginKeyCryptoError {
    RandomSource,
    Encryption,
    Decryption,
    InvalidEnvelope,
    KeyMismatch,
    WrongDomain,
    FingerprintMismatch,
    InvalidPlaintext,
}

impl fmt::Display for LoginKeyCryptoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MoogleMail 登录 key 加密操作失败")
    }
}

impl std::error::Error for LoginKeyCryptoError {}

/// 为 Users owner 签发密文信封的登录 key issuer。
pub struct MoogleMailLoginKeyIssuer {
    data_key: Arc<DataKey>,
    domain: Option<DataKeyDomain>,
    random: SystemRandom,
}

impl MoogleMailLoginKeyIssuer {
    /// 使用敏感配置中的独立用户登录 key 数据密钥建立签发器。
    pub fn new(data_key: Arc<DataKey>) -> Self {
        Self { data_key, domain: None, random: SystemRandom::new() }
    }

    /// 由用户登录域密钥环建立签发器；非 `UserLogin` 域在签发或封装时失败关闭。
    pub fn from_keyring(keys: &Keyring) -> Self {
        Self {
            data_key: Arc::clone(keys.current()),
            domain: Some(keys.domain()),
            random: SystemRandom::new(),
        }
    }

    fn issue_now(&self, user_id: Uuid) -> Result<MailLoginKeyIssue, ApplicationError> {
        let issue = self.generate_admin_now(user_id)?;
        let public_key_hash = issue.key.public_key_hash();
        Ok(MailLoginKeyIssue { public_key_hash, envelope: issue.envelope })
    }

    fn generate_admin_now(&self, user_id: Uuid) -> Result<AdminUserKeyIssue, ApplicationError> {
        if self.domain.is_some_and(|domain| domain != DataKeyDomain::UserLogin) {
            return Err(crypto_error(LoginKeyCryptoError::WrongDomain));
        }
        if user_id.is_nil() {
            return Err(MailProcessingError::InvalidLoginKey.into());
        }
        let mut entropy = [0_u8; LOGIN_KEY_ENTROPY_BYTES];
        if let Err(diagnostic_cause) = self.random.fill(&mut entropy) {
            zeroize_bytes(&mut entropy);
            safe_diagnostics::error(
                "login_key",
                "generate_entropy",
                safe_diagnostics::project(&diagnostic_cause),
                DiagnosticContext::default(),
            );
            return Err(crypto_error(LoginKeyCryptoError::RandomSource));
        }
        let encoded = URL_SAFE_NO_PAD.encode(entropy.as_slice());
        zeroize_bytes(&mut entropy);
        let key = MailLoginKey::from_encoded(&encoded).map_err(ApplicationError::from);
        let mut encoded_bytes = encoded.into_bytes();
        zeroize_bytes(&mut encoded_bytes);
        self.seal_admin_key_now(user_id, key?)
    }

    fn seal_admin_key_now(
        &self,
        user_id: Uuid,
        key: MailLoginKey,
    ) -> Result<AdminUserKeyIssue, ApplicationError> {
        if self.domain.is_some_and(|domain| domain != DataKeyDomain::UserLogin) {
            return Err(crypto_error(LoginKeyCryptoError::WrongDomain));
        }
        if user_id.is_nil() {
            return Err(MailProcessingError::InvalidLoginKey.into());
        }
        let aad = login_key_aad(user_id);
        // 借用值对象中的短时明文，加密与指纹在同一次借用中完成，不复制登录 key。
        let sealed = key
            .with_encoded(|value| {
                seal_secret(
                    &self.data_key,
                    SecretPurpose::UserLoginKey,
                    aad.as_bytes(),
                    value.as_bytes(),
                    &self.random,
                )
            })
            .map_err(|failure| {
                crypto_error(match failure {
                    SealError::RandomSource => LoginKeyCryptoError::RandomSource,
                    SealError::CipherKey | SealError::Encryption => LoginKeyCryptoError::Encryption,
                })
            })?;
        let envelope = MailLoginKeyEnvelope::new(
            sealed.ciphertext,
            sealed.nonce.to_vec(),
            self.data_key.id().to_owned(),
            sealed.fingerprint,
        )
        .map_err(ApplicationError::from)?;
        Ok(AdminUserKeyIssue { key, envelope })
    }
}

impl MailLoginKeyIssuer for MoogleMailLoginKeyIssuer {
    fn issue(&self, user_id: Uuid) -> ApplicationFuture<'_, MailLoginKeyIssue> {
        Box::pin(async move { self.issue_now(user_id) })
    }
}

impl AdminLoginKeyIssuer for MoogleMailLoginKeyIssuer {
    fn generate(&self, user_id: Uuid) -> ApplicationFuture<'_, AdminUserKeyIssue> {
        Box::pin(async move { self.generate_admin_now(user_id) })
    }

    fn seal(&self, user_id: Uuid, key: MailLoginKey) -> ApplicationFuture<'_, AdminUserKeyIssue> {
        Box::pin(async move { self.seal_admin_key_now(user_id, key) })
    }
}

/// 从 storage 密文信封读取并解密登录 key 的 Worker adapter。
pub struct MoogleMailLoginKeyReader<S> {
    source: Arc<S>,
    keys: Arc<Keyring>,
}

impl<S> MoogleMailLoginKeyReader<S>
where
    S: MailLoginKeyEnvelopeReader,
{
    /// 建立只供 Delivery transport 使用的解密读取器；旧密钥只用于解密。
    pub fn new(source: Arc<S>, keys: Arc<Keyring>) -> Self {
        Self { source, keys }
    }

    async fn read_now(&self, user_id: Uuid) -> Result<MailLoginKey, ApplicationError> {
        if user_id.is_nil() {
            return Err(MailProcessingError::InvalidLoginKey.into());
        }
        let envelope = self.source.load_login_key_envelope(user_id).await?;
        self.open_envelope_now(user_id, envelope)
    }

    fn open_envelope_now(
        &self,
        user_id: Uuid,
        envelope: MailLoginKeyEnvelope,
    ) -> Result<MailLoginKey, ApplicationError> {
        self.open_envelope_with(user_id, envelope, false)
    }

    /// Admin 重放/改名回滚可能读到手工封装的 32–256 字节 key；Worker 读取保持 canonical 闭集。
    fn open_admin_envelope_now(
        &self,
        user_id: Uuid,
        envelope: MailLoginKeyEnvelope,
    ) -> Result<MailLoginKey, ApplicationError> {
        self.open_envelope_with(user_id, envelope, true)
    }

    fn open_envelope_with(
        &self,
        user_id: Uuid,
        envelope: MailLoginKeyEnvelope,
        allow_admin_manual: bool,
    ) -> Result<MailLoginKey, ApplicationError> {
        if self.keys.domain() != DataKeyDomain::UserLogin {
            return Err(crypto_error(LoginKeyCryptoError::WrongDomain));
        }
        if user_id.is_nil() {
            return Err(MailProcessingError::InvalidLoginKey.into());
        }
        let data_key = self.keys.resolve(envelope.encryption_key_id()).map_err(|error| {
            crypto_error(if matches!(error, KeyringError::UnknownKeyId) {
                LoginKeyCryptoError::KeyMismatch
            } else {
                LoginKeyCryptoError::InvalidEnvelope
            })
        })?;
        let aad = login_key_aad(user_id);
        // 原语先校验认证标签与明文指纹；`opened` 在返回时清零，值对象只复制通过校验的 key。
        let opened = open_secret(
            data_key,
            SecretPurpose::UserLoginKey,
            aad.as_bytes(),
            envelope.ciphertext(),
            envelope.nonce(),
            envelope.fingerprint(),
        )
        .map_err(|failure| {
            crypto_error(match failure {
                OpenError::InvalidNonce => LoginKeyCryptoError::InvalidEnvelope,
                OpenError::CipherKey | OpenError::Authentication => LoginKeyCryptoError::Decryption,
                OpenError::FingerprintMismatch => LoginKeyCryptoError::FingerprintMismatch,
            })
        })?;
        let Ok(encoded) = std::str::from_utf8(opened.as_bytes()) else {
            return Err(crypto_error(LoginKeyCryptoError::InvalidPlaintext));
        };
        let canonical = MailLoginKey::from_encoded(encoded);
        if allow_admin_manual && canonical.is_err() {
            return MailLoginKey::from_admin_manual(encoded).map_err(ApplicationError::from);
        }
        canonical.map_err(ApplicationError::from)
    }
}

impl<S> MailLoginKeyReader for MoogleMailLoginKeyReader<S>
where
    S: MailLoginKeyEnvelopeReader + 'static,
{
    fn read(&self, user_id: Uuid) -> ApplicationFuture<'_, MailLoginKey> {
        Box::pin(async move { self.read_now(user_id).await })
    }
}

impl<S> AdminLoginKeyOpener for MoogleMailLoginKeyReader<S>
where
    S: MailLoginKeyEnvelopeReader + 'static,
{
    fn open(
        &self,
        user_id: Uuid,
        envelope: MailLoginKeyEnvelope,
    ) -> ApplicationFuture<'_, MailLoginKey> {
        Box::pin(async move { self.open_admin_envelope_now(user_id, envelope) })
    }
}

/// AAD 绑定用户 UUID；格式是已存信封的一部分。
fn login_key_aad(user_id: Uuid) -> String {
    format!("auction/user-login-key/v1/{user_id}/key")
}

/// 具体原因只用于调用点自述；对外统一为同一个分类，不泄露密钥环状态。
fn crypto_error(_: LoginKeyCryptoError) -> ApplicationError {
    MailProcessingError::InvalidLoginKey.into()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use auction_application::admin::{AdminLoginKeyIssuer, AdminLoginKeyOpener};
    use auction_application::core::ApplicationFuture;
    use auction_application::mail::{
        MailLoginKeyEnvelope, MailLoginKeyEnvelopeReader, MailLoginKeyIssuer,
    };
    use auction_domain::DataKeyDomain;
    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
    use uuid::Uuid;

    use super::{MoogleMailLoginKeyIssuer, MoogleMailLoginKeyReader};
    use crate::cryptobox::known_vectors::USER_LOGIN_KEY;
    use crate::keyring::Keyring;

    fn data_key(id: &str, byte: u8) -> Arc<crate::DataKey> {
        Arc::new(crate::DataKey::from_base64(id, &BASE64.encode([byte; 32])).expect("测试密钥有效"))
    }

    /// 收敛前生成的登录 key 信封必须仍可打开；新写入的指纹、密钥标识、nonce 长度与 AAD 原文不变。
    #[tokio::test]
    async fn known_vector_opens_and_reseals_with_frozen_format() {
        let vector = &USER_LOGIN_KEY;
        let user_id = vector.subject();
        let envelope = MailLoginKeyEnvelope::new(
            vector.ciphertext(),
            vector.nonce(),
            vector.key_id.to_owned(),
            vector.fingerprint.to_owned(),
        )
        .expect("冻结信封结构有效");
        let keyring = Arc::new(Keyring::single(DataKeyDomain::UserLogin, vector.data_key()));
        let reader = MoogleMailLoginKeyReader::new(
            Arc::new(StaticEnvelope(envelope.clone())),
            Arc::clone(&keyring),
        );
        let key = AdminLoginKeyOpener::open(&reader, user_id, envelope.clone())
            .await
            .expect("冻结信封可打开");
        assert_eq!(key.with_encoded(|value| value.as_bytes().to_vec()), vector.plaintext);

        let issuer = MoogleMailLoginKeyIssuer::new(Arc::clone(keyring.current()));
        let resealed =
            AdminLoginKeyIssuer::seal(&issuer, user_id, key).await.expect("重新密封成功");
        assert_eq!(resealed.envelope.encryption_key_id(), vector.key_id);
        assert_eq!(resealed.envelope.fingerprint(), vector.fingerprint);
        assert_eq!(resealed.envelope.nonce().len(), vector.nonce().len());
        assert_eq!(
            vector.open_raw(resealed.envelope.ciphertext(), resealed.envelope.nonce()).as_deref(),
            Some(vector.plaintext)
        );

        // AAD 绑定用户 UUID：换绑到另一用户必须失败关闭。
        assert!(AdminLoginKeyOpener::open(&reader, Uuid::new_v4(), envelope).await.is_err());
    }

    struct StaticEnvelope(MailLoginKeyEnvelope);

    impl MailLoginKeyEnvelopeReader for StaticEnvelope {
        fn load_login_key_envelope(
            &self,
            _user_id: Uuid,
        ) -> ApplicationFuture<'_, MailLoginKeyEnvelope> {
            let envelope = self.0.clone();
            Box::pin(async move { Ok(envelope) })
        }
    }

    #[tokio::test]
    async fn previous_login_key_rotates_to_current() {
        let user_id = Uuid::new_v4();
        let old_issuer = MoogleMailLoginKeyIssuer::new(data_key("user_login-2025-11", 1));
        let issue = MailLoginKeyIssuer::issue(&old_issuer, user_id).await.expect("旧 key 签发成功");
        assert_eq!(issue.envelope.encryption_key_id(), "user_login-2025-11");

        let rotated = Arc::new(
            Keyring::new(
                DataKeyDomain::UserLogin,
                data_key("user_login-2026-11", 2),
                vec![data_key("user_login-2025-11", 1)],
            )
            .expect("轮换密钥环有效"),
        );
        let reader = MoogleMailLoginKeyReader::new(
            Arc::new(StaticEnvelope(issue.envelope.clone())),
            Arc::clone(&rotated),
        );
        let key = AdminLoginKeyOpener::open(&reader, user_id, issue.envelope)
            .await
            .expect("旧 key 仍可解密");
        let new_issuer = MoogleMailLoginKeyIssuer::new(Arc::clone(rotated.current()));
        let resealed =
            AdminLoginKeyIssuer::seal(&new_issuer, user_id, key).await.expect("重新密封成功");
        assert_eq!(resealed.envelope.encryption_key_id(), "user_login-2026-11");

        // 只含新 key 的环无法解密旧信封（失败关闭）。
        let created =
            MailLoginKeyIssuer::issue(&old_issuer, user_id).await.expect("旧 key 再签发成功");
        let stale_envelope = created.envelope.clone();
        let single =
            Arc::new(Keyring::single(DataKeyDomain::UserLogin, data_key("user_login-2026-11", 2)));
        let stale_reader =
            MoogleMailLoginKeyReader::new(Arc::new(StaticEnvelope(stale_envelope.clone())), single);
        assert!(AdminLoginKeyOpener::open(&stale_reader, user_id, stale_envelope).await.is_err());
    }

    #[tokio::test]
    async fn wrong_data_key_domain_fails_closed_for_issuer_and_reader() {
        use auction_application::mail::MailLoginKeyReader;

        let user_id = Uuid::new_v4();
        let login_keyring =
            Arc::new(Keyring::single(DataKeyDomain::UserLogin, data_key("user_login-2026-11", 7)));
        let valid_issuer = MoogleMailLoginKeyIssuer::from_keyring(&login_keyring);
        let issued =
            AdminLoginKeyIssuer::generate(&valid_issuer, user_id).await.expect("同域签发成功");

        for wrong_domain in
            [DataKeyDomain::Equipment, DataKeyDomain::Credential, DataKeyDomain::MailDiagnostics]
        {
            let wrong_keyring =
                Arc::new(Keyring::single(wrong_domain, data_key("user_login-2026-11", 7)));
            let wrong_reader = MoogleMailLoginKeyReader::new(
                Arc::new(StaticEnvelope(issued.envelope.clone())),
                Arc::clone(&wrong_keyring),
            );
            assert!(
                MailLoginKeyReader::read(&wrong_reader, user_id).await.is_err(),
                "非 UserLogin 域不得解密登录 key: {wrong_domain:?}"
            );
            assert!(
                AdminLoginKeyOpener::open(&wrong_reader, user_id, issued.envelope.clone())
                    .await
                    .is_err(),
                "非 UserLogin 域不得打开登录 key: {wrong_domain:?}"
            );

            let wrong_issuer = MoogleMailLoginKeyIssuer::from_keyring(&wrong_keyring);
            assert!(MailLoginKeyIssuer::issue(&wrong_issuer, user_id).await.is_err());
            assert!(AdminLoginKeyIssuer::generate(&wrong_issuer, user_id).await.is_err());
            let cloned_key = auction_application::mail::MailLoginKey::from_encoded(
                &issued.key.with_encoded(str::to_owned),
            )
            .expect("有效登录 key");
            assert!(AdminLoginKeyIssuer::seal(&wrong_issuer, user_id, cloned_key).await.is_err());
        }
    }
}
