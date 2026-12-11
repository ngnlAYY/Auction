//! Users/MoogleMail 命令结果与闭集模型。

use uuid::Uuid;

use crate::ports::mail::processing::MailProcessingError;

auction_domain::closed_enum! {
    /// Users owner 接受的 MoogleMail 命令闭集。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailUserCommandKind {
        Register => "register",
        Rebind => "rebind",
        Rekey => "rekey",
    }
}

auction_domain::closed_enum! {
    /// Users owner 返回给邮件处理器的结果闭集。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailUserResultCode {
        Registered => "registered",
        Recovered => "recovered",
        Blacklisted => "blacklisted",
        IdentityConflict => "identity_conflict",
        Rebound => "rebound",
        Rekeyed => "rekeyed",
        Unchanged => "unchanged",
        InvalidKey => "invalid_key",
        NotRegistered => "not_registered",
    }
}

/// Users owner 命令结果；`user_id` 为空只允许 identity_conflict 或 invalid_key。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailUserResult {
    pub user_id: Option<Uuid>,
    pub code: MailUserResultCode,
}

impl MailUserResult {
    /// 校验结果码与用户标识的组合，避免损坏 owner 结果进入决定或通知。
    pub fn validate(self, kind: MailUserCommandKind) -> Result<Self, MailProcessingError> {
        let allows_missing_user = matches!(
            (kind, self.code),
            (MailUserCommandKind::Register, MailUserResultCode::IdentityConflict)
                | (MailUserCommandKind::Rebind, MailUserResultCode::InvalidKey)
                | (MailUserCommandKind::Rekey, MailUserResultCode::IdentityConflict)
                | (MailUserCommandKind::Rekey, MailUserResultCode::NotRegistered)
        );
        if self.user_id.is_none() != allows_missing_user {
            return Err(MailProcessingError::InvalidUserResult);
        }
        let valid_code = match kind {
            MailUserCommandKind::Register => matches!(
                self.code,
                MailUserResultCode::Registered
                    | MailUserResultCode::Recovered
                    | MailUserResultCode::Blacklisted
                    | MailUserResultCode::IdentityConflict
            ),
            MailUserCommandKind::Rebind => matches!(
                self.code,
                MailUserResultCode::Rebound
                    | MailUserResultCode::Blacklisted
                    | MailUserResultCode::IdentityConflict
                    | MailUserResultCode::Unchanged
                    | MailUserResultCode::InvalidKey
            ),
            MailUserCommandKind::Rekey => matches!(
                self.code,
                MailUserResultCode::Rekeyed
                    | MailUserResultCode::Blacklisted
                    | MailUserResultCode::IdentityConflict
                    | MailUserResultCode::NotRegistered
            ),
        };
        if !valid_code {
            return Err(MailProcessingError::InvalidUserResult);
        }
        Ok(self)
    }
}
