//! 挑战码的密码端口。
//!
//! 挑战码只以 MAC 入库，投递用密文由 AAD 绑定 challenge、权利、冻结身份与权利版本；
//! 密钥与算法属于 `auction-integrations`。端口类型不实现序列化，`Debug` 不输出密文或密钥标识。
//! 未注入实现时存储只能失败关闭，不能退化为明文保存、内存随机密钥或跳过 MAC。

use auction_domain::consignment::rights::ChallengeCode;
use uuid::Uuid;

use crate::ports::consignment::sealed::sealed_secret;

/// 挑战 MAC 与密文共同绑定的 AAD。
///
/// 虚拟目标没有权利，`right_id` 为 `None`；换任一字段都不得通过 MAC 或解封。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChallengeAad {
    pub challenge_id: Uuid,
    /// 权利 UUID；虚拟或未匹配目标为空。
    pub right_id: Option<Uuid>,
    pub identity_digest: [u8; 32],
    /// 权利版本。
    pub right_version: u64,
}

sealed_secret!(
    /// 已封装的挑战码密文，供专用 outbox 在传输边界解封。
    SealedChallengeSecret,
    RightCryptoError
);

/// 挑战码封装、解封或 MAC 失败的安全投影。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("挑战码密码能力不可用")]
pub struct RightCryptoError;

/// 挑战码密码适配器。
pub trait RightChallengeCrypto: Send + Sync {
    /// 用当前数据密钥封装码，供专用 outbox 投递。
    fn seal(
        &self,
        code: &ChallengeCode,
        aad: ChallengeAad,
    ) -> Result<SealedChallengeSecret, RightCryptoError>;

    /// 用原 AAD 解封；失败不得回显密文或底层错误链。
    fn open(
        &self,
        sealed: &SealedChallengeSecret,
        aad: ChallengeAad,
    ) -> Result<ChallengeCode, RightCryptoError>;

    /// 对码计算 HMAC-SHA256。调用方在常量时间内比较，不得用 `==`。
    fn mac(&self, aad: ChallengeAad, code: &ChallengeCode) -> Result<[u8; 32], RightCryptoError>;

    /// 对码按保留的旧数据密钥计算 HMAC-SHA256，供核验重放区分“轮换后同码重放”与“换码冲突”。
    fn previous_macs(
        &self,
        _aad: ChallengeAad,
        _code: &ChallengeCode,
    ) -> Result<Vec<[u8; 32]>, RightCryptoError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::{RightCryptoError, SealedChallengeSecret};

    #[test]
    fn sealed_challenge_secret_validates_key_id_with_domain_rule() {
        let fingerprint = "a".repeat(64);
        assert!(
            SealedChallengeSecret::new(
                vec![1, 2, 3],
                [0; 12],
                "k1.2026_11-a".to_owned(),
                fingerprint.clone()
            )
            .is_ok()
        );
        for bad_key_id in ["", "-bad", ".bad", "_bad", &"k".repeat(65), "bad key"] {
            assert_eq!(
                SealedChallengeSecret::new(
                    vec![1, 2, 3],
                    [0; 12],
                    bad_key_id.to_owned(),
                    fingerprint.clone()
                ),
                Err(RightCryptoError),
                "{bad_key_id}"
            );
        }
    }
}
