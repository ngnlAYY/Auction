//! 不会执行的回帖命令在账本里的收口：失去执行条件的 pending 命令与从未执行就被跳过的命令。
//!
//! 保护的不变量：命令账本是“是否执行过”的唯一来源（不变量 1、5）。被告知“已跳过、请重新回帖”
//! 的命令必须先有拒绝行，身份或映射之后恢复正常也不补执行；pending 只在确定不会再执行时收口，
//! 是否已接受出价由存储按竞价账本裁定（不变量 4），这里不重放出价。

use std::collections::{HashMap, HashSet};

use auction_application::admin::{AdminForumBidPost, AdminForumCommand, AdminForumPreviewResult};
use auction_application::core::ApplicationError;
use auction_application::forum::{
    FORUM_ABANDONED_REJECTION_CODE, FORUM_IDENTITY_REJECTION_CODE,
    FORUM_LOT_MISSING_REJECTION_CODE, ForumBidCommandRecord, ForumCommandOutcome,
    ForumCommandStatus, ForumReplyTopic,
};
use auction_domain::{BidAmount, LotId};

use super::super::ForumReplyRuntime;
use super::super::completion::forum_command_id;

/// 目录代码到可竞价 lot 与起拍价的映射。
pub(super) type LotTargets = HashMap<String, (LotId, BidAmount)>;

/// 命令在账本中的类型：`start` 按首口出价记为 `bid`；`cancel` 从不入账。
pub(super) fn ledger_kind(command: &AdminForumCommand) -> Option<&'static str> {
    match command.kind.as_str() {
        "bid" | "start" => Some("bid"),
        "notify" => Some("notify"),
        _ => None,
    }
}

/// 解析结果是否仍含账本行对应的命令；`bid … notify` 一行对应出价与订阅两条账本行。
fn command_matches(command: &AdminForumCommand, outcome: &ForumCommandOutcome) -> bool {
    i32::try_from(command.line).ok() == Some(outcome.line_number)
        && command.lot_codes.contains(&outcome.lot_code)
        && (ledger_kind(command) == Some(outcome.command_kind.as_str())
            || outcome.command_kind == "notify" && command.notify.is_some())
}

/// 收口本轮已无法执行的 pending 命令：帖子被编辑、删除或失去作者账号、该行不再解析出命令、lot 离开可竞价
/// 映射，或场次已停止接收（`targets` 为 `None`）。否则它会永久阻断后续楼层与终态刷新。
///
/// 帖子缺失只有整页读取才能证明，调用方在存在 pending 时必须完整读取主题。
pub(super) async fn abandon_unrunnable_commands(
    runtime: &ForumReplyRuntime,
    preview: &AdminForumPreviewResult,
    targets: Option<&LotTargets>,
    outcomes: &[ForumCommandOutcome],
) -> Result<(), ApplicationError> {
    for outcome in outcomes {
        if outcome.status != ForumCommandStatus::Pending {
            continue;
        }
        let runnable = targets.is_some_and(|targets| targets.contains_key(&outcome.lot_code))
            && preview.posts.iter().any(|post| {
                post.post.id == outcome.post_id
                    && !post.ignored
                    && post.post.author_id.is_some()
                    && post.commands.iter().any(|command| command_matches(command, outcome))
            });
        if !runnable {
            abandon(runtime, outcome, FORUM_ABANDONED_REJECTION_CODE).await?;
        }
    }
    Ok(())
}

async fn abandon(
    runtime: &ForumReplyRuntime,
    outcome: &ForumCommandOutcome,
    error_code: &'static str,
) -> Result<(), ApplicationError> {
    let status = runtime.store.abandon_command(outcome.command_id, error_code).await?;
    tracing::warn!(
        command_id = %outcome.command_id,
        post_id = %outcome.post_id,
        error_code,
        applied = status == ForumCommandStatus::Applied,
        "论坛未完成命令已失去执行条件，按竞价账本收口"
    );
    Ok(())
}

/// 单帖跳过登记所需的上下文；`outcomes` 是本轮开始消费回帖前的账本快照。
pub(super) struct SkippedPost<'a> {
    pub(super) topic: &'a ForumReplyTopic,
    pub(super) post: &'a AdminForumBidPost,
    pub(super) post_number: usize,
    pub(super) author_id: &'a str,
    pub(super) outcomes: &'a [ForumCommandOutcome],
}

/// 身份被拒的帖子：未完成的命令收口，其余尚未入账的命令全部以拒绝登记。
pub(super) async fn skip_rejected_identity(
    runtime: &ForumReplyRuntime,
    skipped: &SkippedPost<'_>,
) -> Result<(), ApplicationError> {
    for outcome in skipped.outcomes {
        if outcome.post_id == skipped.post.post.id && outcome.status == ForumCommandStatus::Pending
        {
            abandon(runtime, outcome, FORUM_IDENTITY_REJECTION_CODE).await?;
        }
    }
    record_skipped(runtime, skipped, FORUM_IDENTITY_REJECTION_CODE, |_| true).await
}

/// 目录代码没有对应可竞价 lot 的命令以拒绝登记；同帖其他 lot 的命令照常执行。
pub(super) async fn skip_missing_lots(
    runtime: &ForumReplyRuntime,
    skipped: &SkippedPost<'_>,
    targets: &LotTargets,
) -> Result<(), ApplicationError> {
    record_skipped(runtime, skipped, FORUM_LOT_MISSING_REJECTION_CODE, |lot_code| {
        !targets.contains_key(lot_code)
    })
    .await
}

async fn record_skipped(
    runtime: &ForumReplyRuntime,
    skipped: &SkippedPost<'_>,
    error_code: &'static str,
    selected: impl Fn(&str) -> bool,
) -> Result<(), ApplicationError> {
    let SkippedPost { topic, post, post_number, author_id, outcomes } = skipped;
    let post_id = post.post.id.as_str();
    let recorded = outcomes
        .iter()
        .filter(|outcome| outcome.post_id == post_id)
        .map(|outcome| {
            (outcome.line_number, outcome.lot_code.as_str(), outcome.command_kind.as_str())
        })
        .collect::<HashSet<_>>();
    let Some(post_number) = i32::try_from(*post_number).ok() else {
        tracing::warn!(post_id, "论坛楼层号超出持久化范围");
        return Ok(());
    };
    let mut records = Vec::new();
    for command in &post.commands {
        let (Some(command_kind), Some(line_number)) =
            (ledger_kind(command), i32::try_from(command.line).ok())
        else {
            continue;
        };
        for lot_code in command.lot_codes.iter().filter(|lot_code| selected(lot_code)) {
            if recorded.contains(&(line_number, lot_code.as_str(), command_kind)) {
                continue;
            }
            records.push(ForumBidCommandRecord {
                command_id: forum_command_id(
                    topic.auction_id,
                    &topic.thread_id,
                    post_id,
                    line_number,
                    lot_code,
                    command_kind,
                ),
                auction_id: topic.auction_id,
                world: topic.world,
                thread_id: topic.thread_id.clone(),
                post_id: post_id.to_owned(),
                post_number,
                line_number,
                lot_code: lot_code.clone(),
                actor: (*author_id).to_owned(),
                command_kind: command_kind.to_owned(),
                // 从未执行的行只记录意图；`start` 与 `notify` 没有写明金额，记 0。
                amount: command.amount.unwrap_or(0),
            });
        }
    }
    if records.is_empty() {
        return Ok(());
    }
    tracing::warn!(
        auction_id = %topic.auction_id,
        post_id,
        error_code,
        command_count = records.len(),
        "论坛回帖命令已跳过并以拒绝登记"
    );
    runtime.store.record_skipped_commands(records, error_code).await
}
