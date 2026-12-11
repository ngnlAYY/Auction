//! 邮件轮询的人工单封跳过：只读状态与带确认的登记命令。
//!
//! 保护的不变量：6（显式、逐封、带确认串与“附件仍在游戏邮箱”声明，没有范围跳过，也没有
//! 自动路径）、7（输出只含世界、MID、状态与时间，不含正文、发件人、主题或凭据）、
//! 1（稳定 command_id，结果未知时原样重试）。登记只写只追加清单，不做任何外部写入。

use anyhow::Context;
use auction_application::mail::{
    MailPollSkipCommand, MailPollSkipOutcome, MailPollSkipReason, MailPollSkipStore,
};
use auction_config::AppConfig;
use serde_json::json;
use uuid::Uuid;

use crate::app::print_json;
use crate::cli::{MailSkipReasonArg, MailWorldArg};
use crate::config_dir::ConfigDir;
use crate::support::text;

/// `mail skip-message` 的全部参数。
pub(crate) struct SkipRequest {
    pub(crate) world: MailWorldArg,
    pub(crate) mid: String,
    pub(crate) reason_code: MailSkipReasonArg,
    pub(crate) reason: String,
    pub(crate) actor: String,
    pub(crate) command_id: Uuid,
    pub(crate) acknowledge_attachments_remain: bool,
    pub(crate) apply: bool,
    pub(crate) confirm: Option<String>,
}

const fn world_id(world: MailWorldArg) -> &'static str {
    match world {
        MailWorldArg::Main => "main",
        MailWorldArg::Isekai => "isekai",
    }
}

const fn reason_code(reason: MailSkipReasonArg) -> MailPollSkipReason {
    match reason {
        MailSkipReasonArg::ParseFailure => MailPollSkipReason::ParseFailure,
        MailSkipReasonArg::AllowlistBlock => MailPollSkipReason::AllowlistBlock,
        MailSkipReasonArg::OtherDeterministic => MailPollSkipReason::OtherDeterministic,
    }
}

/// `--apply` 所需的逐字确认串。
fn expected_confirmation(world: MailWorldArg, mid: &str) -> String {
    format!("SKIP MAIL {}/{mid}", world_id(world))
}

/// 连接数据库之前的纯参数校验：任何不满足的命令都不会触达存储。
fn validate(request: &SkipRequest) -> anyhow::Result<()> {
    text::actor(&request.actor)?;
    text::command_id(request.command_id, "--command-id")?;
    if !text::single_line(&request.mid, 256) {
        anyhow::bail!("--mid 必须是 1-256 字节、首尾无空白且不含控制字符的邮件 ID");
    }
    if !text::single_line(&request.reason, 512) {
        anyhow::bail!("--reason 必须是 1-512 字节、首尾无空白且不含控制字符的单行文本");
    }
    if !request.acknowledge_attachments_remain {
        anyhow::bail!(
            "必须带 --acknowledge-attachments-remain：被跳过邮件的附件仍在游戏邮箱，\
             系统不会自动 Take、退回或重发，需要自行在游戏内处置"
        );
    }
    if request.apply {
        let confirm = request.confirm.as_deref().context("--apply 需要 --confirm")?;
        text::confirmation(confirm, &expected_confirmation(request.world, &request.mid))?;
    }
    Ok(())
}

/// 世界对应的邮箱标识取自 Worker 配置，与 Worker 轮询使用同一个值。
fn mailbox_key(config: &AppConfig, world: MailWorldArg) -> anyhow::Result<String> {
    config
        .worker
        .mooglemail
        .configured_mailboxes()
        .find(|(configured_world, _)| *configured_world == world_id(world))
        .map(|(_, mailbox_key)| mailbox_key.to_owned())
        .with_context(|| format!("Worker 配置里没有 {} 世界的邮箱", world_id(world)))
}

pub(crate) async fn poll_status(
    config_dir: &ConfigDir,
    world: Option<MailWorldArg>,
) -> anyhow::Result<()> {
    super::with_worker_store(
        config_dir,
        auction_storage::DatabaseConnectionPurpose::CliOperations,
        async |config, store| {
            let mut mailboxes = Vec::new();
            for (configured_world, mailbox_key) in config.worker.mooglemail.configured_mailboxes() {
                if world.is_some_and(|world| world_id(world) != configured_world) {
                    continue;
                }
                let status = store
                    .poll_status(mailbox_key.to_owned(), configured_world.to_owned())
                    .await
                    .context("读取邮件轮询状态失败")?;
                let value = match status {
                    None => json!({ "world": configured_world, "mailbox_key": mailbox_key,
                                    "initialized": false }),
                    Some(view) => json!({
                        "world": configured_world,
                        "mailbox_key": mailbox_key,
                        "initialized": true,
                        "cursor_value": view.state.cursor_value,
                        "paused": view.state.paused,
                        "consecutive_failures": view.state.consecutive_failures,
                        "last_failure_code": view.last_failure_code,
                        "last_failure_detail": view.last_failure_detail,
                        "next_poll_at": view.state.next_poll_at,
                        "pending_reads": view.pending.iter().map(|pending| json!({
                            "external_mail_id": pending.external_mail_id,
                            "received_at": pending.received_at,
                            "staged_at": pending.staged_at,
                            "skipped": pending.skipped,
                        })).collect::<Vec<_>>(),
                    }),
                };
                mailboxes.push(value);
            }
            print_json(&json!({ "mailboxes": mailboxes }))
        },
    )
    .await
}

pub(crate) async fn skip_message(
    config_dir: &ConfigDir,
    request: SkipRequest,
) -> anyhow::Result<()> {
    validate(&request)?;
    super::with_worker_store(
        config_dir,
        auction_storage::DatabaseConnectionPurpose::CliOperations,
        async |config, store| {
            let mailbox_key = mailbox_key(config, request.world)?;
            let world = world_id(request.world);
            if !request.apply {
                let status = store
                    .poll_status(mailbox_key.clone(), world.to_owned())
                    .await
                    .context("读取邮件轮询状态失败")?
                    .context("该邮箱尚无轮询状态")?;
                let staged =
                    status.pending.iter().find(|pending| pending.external_mail_id == request.mid);
                return print_json(&json!({
                    "mode": "dry_run",
                    "world": world,
                    "external_mail_id": request.mid,
                    "staged_in_pending_window": staged.is_some(),
                    "already_skipped": staged.is_some_and(|pending| pending.skipped),
                    "confirm_phrase": expected_confirmation(request.world, &request.mid),
                    "note": "寄售形状邮件即使登记也不会被 Worker 过滤；附件仍在游戏邮箱",
                }));
            }
            let outcome = store
                .record_skip(MailPollSkipCommand {
                    command_id: request.command_id,
                    mailbox_key,
                    world_id: world.to_owned(),
                    external_mail_id: request.mid.clone(),
                    reason_code: reason_code(request.reason_code),
                    reason: request.reason.clone(),
                    actor_id: request.actor.clone(),
                    operator_identity: super::operator_identity::capture()?,
                    attachments_acknowledged: request.acknowledge_attachments_remain,
                })
                .await
                .context("登记人工跳过失败；结果未知时用同一 --command-id 与参数原样重试")?;
            print_json(&json!({
                "mode": "apply",
                "world": world,
                "external_mail_id": request.mid,
                "command_id": request.command_id,
                "outcome": outcome_label(outcome),
            }))?;
            match outcome {
                MailPollSkipOutcome::Recorded | MailPollSkipOutcome::Replayed => Ok(()),
                rejected => anyhow::bail!("人工跳过未登记：{}", outcome_label(rejected)),
            }
        },
    )
    .await
}

const fn outcome_label(outcome: MailPollSkipOutcome) -> &'static str {
    match outcome {
        MailPollSkipOutcome::Recorded => "recorded",
        MailPollSkipOutcome::Replayed => "replayed",
        MailPollSkipOutcome::CommandIdConflict => "command_id_conflict",
        MailPollSkipOutcome::NotStaged => "not_staged",
        MailPollSkipOutcome::AlreadyCompleted => "already_completed",
        MailPollSkipOutcome::AlreadySkipped => "already_skipped",
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{SkipRequest, expected_confirmation, validate};
    use crate::cli::{MailSkipReasonArg, MailWorldArg};

    fn request() -> SkipRequest {
        SkipRequest {
            world: MailWorldArg::Main,
            mid: "900001".to_owned(),
            reason_code: MailSkipReasonArg::ParseFailure,
            reason: "详情主题含控制字符，严格解析确定性失败".to_owned(),
            actor: "ops".to_owned(),
            command_id: Uuid::from_u128(7),
            acknowledge_attachments_remain: true,
            apply: false,
            confirm: None,
        }
    }

    #[test]
    fn dry_run_needs_acknowledgement_but_no_confirmation() {
        assert!(validate(&request()).is_ok());
        let mut unacknowledged = request();
        unacknowledged.acknowledge_attachments_remain = false;
        assert!(validate(&unacknowledged).is_err(), "没有声明附件仍在邮箱时演练也要拒绝");
    }

    #[test]
    fn apply_requires_the_verbatim_confirmation_phrase() {
        let mut apply = request();
        apply.apply = true;
        assert!(validate(&apply).is_err(), "缺少 --confirm");
        apply.confirm = Some("SKIP MAIL main/900002".to_owned());
        assert!(validate(&apply).is_err(), "MID 不一致的确认串");
        apply.confirm = Some(expected_confirmation(MailWorldArg::Main, "900001"));
        assert_eq!(apply.confirm.as_deref(), Some("SKIP MAIL main/900001"));
        assert!(validate(&apply).is_ok());
    }

    #[test]
    fn unsafe_free_text_is_rejected_before_touching_storage() {
        let mut multiline = request();
        multiline.reason = "第一行\n第二行".to_owned();
        assert!(validate(&multiline).is_err());
        let mut nil = request();
        nil.command_id = Uuid::nil();
        assert!(validate(&nil).is_err());
    }
}
