//! 预约令牌与挑战码两种密文信封的共同形状；两者保持独立类型，不能互相代入。

/// 声明一种已封装密文类型：AEAD 输出的形状校验、只读访问器与脱敏 `Debug`。
macro_rules! sealed_secret {
    ($(#[$meta:meta])* $name:ident, $error:ident) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq)]
        pub struct $name {
            ciphertext: Vec<u8>,
            nonce: [u8; 12],
            encryption_key_id: String,
            fingerprint: String,
        }

        impl $name {
            /// 从 AEAD 输出构造；形状错误失败关闭。
            pub fn new(
                ciphertext: Vec<u8>,
                nonce: [u8; 12],
                encryption_key_id: String,
                fingerprint: String,
            ) -> Result<Self, $error> {
                if ciphertext.is_empty()
                    // 与共享信封同一 key ID 规则；放宽会让前导 `._-` 在此处通过后，
                    // 到信封层才以不可辩解的加密错误失败。
                    || !auction_domain::valid_key_id(&encryption_key_id)
                    || fingerprint.len() != 64
                    || !fingerprint
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                {
                    return Err($error);
                }
                Ok(Self { ciphertext, nonce, encryption_key_id, fingerprint })
            }

            /// 借用密文。
            pub fn ciphertext(&self) -> &[u8] {
                &self.ciphertext
            }

            /// 返回 nonce。
            pub const fn nonce(&self) -> &[u8; 12] {
                &self.nonce
            }

            /// 借用密钥标识。
            pub fn encryption_key_id(&self) -> &str {
                &self.encryption_key_id
            }

            /// 借用明文指纹；只用于认证，不进入日志或回执。
            pub fn fingerprint(&self) -> &str {
                &self.fingerprint
            }
        }

        auction_domain::redacted_debug!($name {
            "ciphertext" => "[REDACTED]",
            "nonce" => "[REDACTED]",
            "encryption_key_id" => "[REDACTED]",
            "fingerprint" => "[REDACTED]",
        });
    };
}

pub(super) use sealed_secret;
