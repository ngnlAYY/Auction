//! 邮件轮询的人工单封跳过：命令、结果与端口。
//!
//! 只服务 `auction-cli mail skip-message` 与 `mail poll-status`：跳过清单是只追加的持久事实，
//! Worker 在详情 GET 之前读取它（见 [`super::MailPollReadJournal::skipped_reads`]）。
//! 系统不会因此对被跳过邮件的附件做任何外部写入，附件仍留在游戏邮箱由操作员人工处置。

use auction_domain::valid_text;
use auction_time::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use crate::ports::admin::AdminMailPollState;
use crate::ports::core::{ApplicationFuture, CliOperatorIdentity, RequestHash};

/// 人工跳过的原因闭集；与 `mail_poll_operator_skips.reason_code` 的 CHECK 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailPollSkipReason {
    /// 非寄售形状邮件的严格详情解析确定性失败。
    ParseFailure,
    /// 发件人不在白名单，整页等待且游标不越过。
    AllowlistBlock,
    /// 其他可复现的确定性失败。
    OtherDeterministic,
}

impl MailPollSkipReason {
    /// 持久化与日志使用的稳定原因码。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ParseFailure => "parse_failure",
            Self::AllowlistBlock => "allowlist_block",
            Self::OtherDeterministic => "other_deterministic",
        }
    }
}

/// 登记一封邮件的人工跳过；一封一命令，没有范围跳过。
#[derive(Debug, Clone)]
pub struct MailPollSkipCommand {
    /// 稳定命令 ID：同 ID 同请求重放原结果，同 ID 不同请求冲突。
    pub command_id: Uuid,
    pub mailbox_key: String,
    pub world_id: String,
    pub external_mail_id: String,
    pub reason_code: MailPollSkipReason,
    /// 单行说明，不得含邮件正文、发件人或主题原文。
    pub reason: String,
    pub actor_id: String,
    pub operator_identity: CliOperatorIdentity,
    /// 操作员声明知道附件仍在游戏邮箱；未声明的命令一律拒绝。
    pub attachments_acknowledged: bool,
}

impl MailPollSkipCommand {
    /// 校验命令边界；失败即拒绝，不修正任何字段。
    pub fn validate(&self) -> bool {
        !self.command_id.is_nil()
            && self.attachments_acknowledged
            && valid_text(&self.mailbox_key, 256)
            && matches!(self.world_id.as_str(), "main" | "isekai")
            && valid_text(&self.external_mail_id, 256)
            && valid_text(&self.reason, 512)
            && valid_text(&self.actor_id, 128)
    }

    /// 幂等摘要；不含主机身份（只进审计，不改变请求语义）。
    pub fn request_hash(&self) -> Result<RequestHash, serde_json::Error> {
        #[derive(Serialize)]
        struct Request<'a> {
            mailbox_key: &'a str,
            world_id: &'a str,
            external_mail_id: &'a str,
            reason_code: MailPollSkipReason,
            reason: &'a str,
            actor_id: &'a str,
        }
        let aggregate = Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!(
                "auction/mail-poll-operator-skip/v1/{}/{}/{}",
                self.mailbox_key, self.world_id, self.external_mail_id
            )
            .as_bytes(),
        );
        RequestHash::from_request(
            "mail_poll_operator_skip",
            aggregate,
            &Request {
                mailbox_key: &self.mailbox_key,
                world_id: &self.world_id,
                external_mail_id: &self.external_mail_id,
                reason_code: self.reason_code,
                reason: &self.reason,
                actor_id: &self.actor_id,
            },
        )
    }
}

/// 登记结果；除 `Recorded` 与 `Replayed` 外都没有写入任何行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailPollSkipOutcome {
    Recorded,
    /// 同 command_id 同请求：返回首次结果。
    Replayed,
    /// 同 command_id 但请求不同。
    CommandIdConflict,
    /// 该 MID 不在待读窗口：不允许预先批量跳过。
    NotStaged,
    /// 该 MID 已有入站事实，无需跳过。
    AlreadyCompleted,
    /// 该 MID 已被另一条命令登记跳过。
    AlreadySkipped,
}

/// 待读窗口里的一封邮件；只含 MID 与时间，不含发件人、主题或正文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailPollPendingView {
    pub external_mail_id: String,
    pub received_at: Timestamp,
    pub staged_at: Timestamp,
    pub skipped: bool,
}

/// `mail poll-status` 的只读投影。
#[derive(Debug, Clone)]
pub struct MailPollStatusView {
    pub state: AdminMailPollState,
    pub last_failure_code: Option<String>,
    pub last_failure_detail: Option<String>,
    pub pending: Vec<MailPollPendingView>,
}

/// 人工跳过的持久端口；写入在 Serializable 事务内复核待读行与完成态。
pub trait MailPollSkipStore: Send + Sync {
    /// 登记一封邮件的人工跳过。
    fn record_skip(
        &self,
        command: MailPollSkipCommand,
    ) -> ApplicationFuture<'_, MailPollSkipOutcome>;

    /// 只读：邮箱轮询状态与指定世界的待读窗口；邮箱不存在时返回 `None`。
    fn poll_status(
        &self,
        mailbox_key: String,
        world_id: String,
    ) -> ApplicationFuture<'_, Option<MailPollStatusView>>;
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{MailPollSkipCommand, MailPollSkipReason};
    use crate::ports::core::CliOperatorIdentity;

    fn command() -> MailPollSkipCommand {
        MailPollSkipCommand {
            command_id: Uuid::from_u128(1),
            mailbox_key: "mooglemail:main".to_owned(),
            world_id: "main".to_owned(),
            external_mail_id: "900001".to_owned(),
            reason_code: MailPollSkipReason::ParseFailure,
            reason: "主题含控制字符导致详情解析失败".to_owned(),
            actor_id: "ops".to_owned(),
            operator_identity: CliOperatorIdentity { effective_uid: 0, sudo_user: None },
            attachments_acknowledged: true,
        }
    }

    #[test]
    fn skip_command_requires_attachment_acknowledgement() {
        assert!(command().validate());
        let mut unacknowledged = command();
        unacknowledged.attachments_acknowledged = false;
        assert!(!unacknowledged.validate());
    }

    #[test]
    fn skip_command_rejects_unsafe_fields() {
        for mutate in [
            (|c: &mut MailPollSkipCommand| c.command_id = Uuid::nil()) as fn(&mut _),
            |c| c.world_id = "other".to_owned(),
            |c| c.reason = "两行\n原因".to_owned(),
            |c| c.external_mail_id = " 1".to_owned(),
            |c| c.actor_id = String::new(),
        ] {
            let mut candidate = command();
            mutate(&mut candidate);
            assert!(!candidate.validate());
        }
    }

    #[test]
    fn request_hash_ignores_host_identity_but_binds_the_request() {
        let base = command().request_hash().expect("摘要");
        let mut other_host = command();
        other_host.operator_identity.effective_uid = 1000;
        assert_eq!(base, other_host.request_hash().expect("摘要"));
        let mut other_mail = command();
        other_mail.external_mail_id = "900002".to_owned();
        assert_ne!(base, other_mail.request_hash().expect("摘要"));
    }
}
