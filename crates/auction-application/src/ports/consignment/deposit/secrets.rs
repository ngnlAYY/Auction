//! 预约令牌的密码端口。
//!
//! 存储只生成规范令牌与摘要，并通过本端口封装、解封；密钥与 AEAD 实现属于
//! `auction-integrations`。端口类型不实现序列化，`Debug` 不输出密文、明文或密钥标识。

use auction_domain::consignment::deposit::TokenText;
use uuid::Uuid;

use crate::ports::consignment::sealed::sealed_secret;

/// 预约密文绑定的稳定 AAD。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReservationSecretAad {
    pub reservation_id: Uuid,
    pub generation: u64,
    pub seller_user_id: Uuid,
}

sealed_secret!(
    /// 已封装的预约令牌密文。
    SealedReservationSecret,
    ReservationSecretCryptoError
);

/// 预约令牌封装或解封失败的安全投影。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("预约令牌密文不可用")]
pub struct ReservationSecretCryptoError;

/// 预约令牌 AEAD 适配器。
///
/// 实现方必须用 AAD 绑定预约、代与卖家；未注入实现时存储只能失败关闭，不能退化为
/// 明文保存或进程内随机密钥。
pub trait ReservationSecretCrypto: Send + Sync {
    /// 用当前数据密钥封装规范令牌文本。
    fn seal(
        &self,
        token: &TokenText,
        aad: ReservationSecretAad,
    ) -> Result<SealedReservationSecret, ReservationSecretCryptoError>;

    /// 用原 AAD 解封；失败不得回显密文或底层错误链。
    fn open(
        &self,
        sealed: &SealedReservationSecret,
        aad: ReservationSecretAad,
    ) -> Result<TokenText, ReservationSecretCryptoError>;
}
