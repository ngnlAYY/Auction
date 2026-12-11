//! users owner 的 Public 登录投影。
//!
//! 这里只按公开登录 key 的摘要读取最小身份，不把用户记录、认证材料或管理字段越过应用端口。

use auction_application::core::ApplicationFuture;
use auction_application::core::{ApplicationError, SessionError};
use auction_application::public::{PublicLoginAuthenticator, PublicLoginIdentity};
use sha2::{Digest, Sha256};

use crate::database::DatabaseStore;
use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::storage_error;

mod admin;
mod envelope;
mod mail;

impl PublicLoginAuthenticator for DatabaseStore {
    fn authenticate(&self, key: Vec<u8>) -> ApplicationFuture<'_, PublicLoginIdentity> {
        Box::pin(async move { authenticate_postgres(self, &key).await })
    }
}

async fn authenticate_postgres(
    store: &crate::database::DatabaseStore,
    key: &[u8],
) -> Result<PublicLoginIdentity, ApplicationError> {
    let key_hash = Sha256::digest(key);
    let row = sqlx::query(
        "SELECT account.id, account.state_version, account.username, account.status, account.key_status,
                blacklist.public_reason
         FROM public.users AS account
         LEFT JOIN public.user_blacklist AS blacklist
           ON blacklist.user_id = account.id AND blacklist.revoked_at IS NULL
         WHERE account.public_key_hash = $1",
    )
    .bind(key_hash.as_slice())
    .fetch_optional(store.pool())
    .await.sql_context("读取 Public 登录身份失败")?;

    let Some(row) = row else {
        return Err(SessionError::InvalidCredentials.into());
    };
    let key_status: String = row.field("key_status", "读取登录密钥状态失败")?;
    if key_status != "active" {
        return Err(SessionError::InvalidCredentials.into());
    }
    let status: String = row.field("status", "读取用户状态失败")?;
    let active = match status.as_str() {
        "active" => true,
        "blacklisted" => false,
        _ => return Err(storage_error("用户状态不在允许集合内")),
    };
    Ok(PublicLoginIdentity {
        user_id: row.field("id", "读取用户标识失败")?,
        user_state_version: row.field("state_version", "读取用户认证版本失败")?,
        username: row.field("username", "读取用户名失败")?,
        active,
        public_reason: row.field("public_reason", "读取公开封禁原因失败")?,
    })
}
