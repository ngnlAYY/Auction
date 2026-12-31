//! 主题扫描：读取分页、校验固定楼层、消费回帖命令并投影系统日志。

use std::collections::{HashMap, HashSet};

use auction_application::admin::{AdminForumBidPost, AdminForumCommand, AdminForumPreviewResult};
use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::{DiagnosticContext, DiagnosticError, diagnostic_id};
use auction_application::external_metrics::ForumTopicScanMode;
use auction_application::forum::{
    ForumBidderIdentity, ForumCommandOutcome, ForumCommandStatus, ForumReplyIntake,
    ForumReplyPhase, ForumReplyTopic, ForumSystemLogEntry, ForumTopicCursor, ForumTopicScan,
    ForumWriteProgress,
};

use super::super::command::process_command;
use super::super::completion::repository_error;
use super::super::rejection::{rejection_message, warning_message};
use super::super::{ForumCommandContext, ForumReplyRuntime};
use super::layout::{
    clean_system_message, parsed_entries, requires_bidder_identity, runtime_warning, system_entry,
    validate_fixed_layout,
};
use super::refresh::{TopicScanProgress, refresh_fixed_posts};
use super::unexecuted::{
    LotTargets, SkippedPost, abandon_unrunnable_commands, ledger_kind, skip_missing_lots,
    skip_rejected_identity,
};
use crate::worker::diagnostics;

#[tracing::instrument(
    skip_all,
    fields(
        auction_id = %topic.auction_id,
    )
)]
pub(in crate::worker::forum::reply) async fn process_topic(
    runtime: &ForumReplyRuntime,
    topic: ForumReplyTopic,
    clock: &dyn auction_application::core::Clock,
    poll_interval: auction_time::Duration,
    write_progress: &ForumWriteProgress,
    // 暂存进度已提交时为 true：数据库 content_revision 已推进，失败收口须按新版本计算。
    revision_advanced: &mut bool,
) -> Result<Option<auction_time::Timestamp>, ApplicationError> {
    let scan_started = std::time::Instant::now();
    let mut outcomes =
        runtime.store.command_outcomes(topic.auction_id, topic.thread_id.clone()).await?;
    let has_pending = has_pending(&outcomes);
    // 游标只是已导入的最高楼层；固定楼层页仍必须重读，游标页再核对一次帖子身份。
    // 两种情形必须完整读取：存在 pending 时要证明原帖是否已被删除；预览、live、final 之外的场次
    // 不再有新回帖，最后的系统日志要包含全部分页的解析告警，不能只剩增量窗口。
    let cursor = if has_pending || topic.reply_phase == ForumReplyPhase::Unknown {
        None
    } else {
        runtime.store.reply_cursor(topic.auction_id, topic.thread_id.clone()).await?
    };
    let ForumTopicScan { preview, fixed_post_numbers, post_numbers, mode, .. } =
        read_topic(runtime, &topic, cursor).await?;
    validate_fixed_layout(&topic, &preview)?;
    // 观测窗口覆盖本轮实际读取的分页；增量扫描看不到游标页之前的旧帖，但那部分已有历史窗口。
    let scan_observed = std::time::Instant::now();
    let delay_guard = runtime.reply_delay.begin_scan(
        topic.auction_id,
        topic.world,
        topic.reply_phase,
        scan_started,
        scan_observed,
        preview.posts.iter().map(|post| post.post.id.clone()),
    );
    // 楼层号来自分页偏移而不是本轮下标；增量扫描可能跳过中间分页。
    // 删帖可使当前读数下降，稳定命令身份始终由 post_id 与原负载核对。
    let post_numbers = preview
        .posts
        .iter()
        .zip(fixed_post_numbers.into_iter().chain(post_numbers))
        .map(|(post, post_number)| {
            (post.post.id.as_str(), usize::try_from(post_number).unwrap_or(usize::MAX))
        })
        .collect::<HashMap<_, _>>();
    // 预览期同样逐楼读取并登记命令：是否生效由 begin_command 在拍卖锁内裁决，预览期登记的
    // 命令直接以拒绝收口（只收录不生效），本循环无需另设分支。
    let intake = runtime.store.reply_intake(topic.auction_id).await?;
    // 流拍场也能刷新；终态不需要可竞价 lot 映射，更不能解析身份或重放回帖。
    let targets = if intake == ForumReplyIntake::Closed {
        None
    } else {
        Some(target_map(runtime.store.lot_targets(topic.auction_id).await?, intake)?)
    };
    if has_pending {
        abandon_unrunnable_commands(runtime, &preview, targets.as_ref(), &outcomes).await?;
        outcomes =
            runtime.store.command_outcomes(topic.auction_id, topic.thread_id.clone()).await?;
    }
    let consumed = match &targets {
        Some(targets) => {
            let replies = ReplyBatch {
                topic: &topic,
                preview: &preview,
                post_numbers: &post_numbers,
                targets,
                outcomes: &outcomes,
            };
            consume_replies(runtime, &replies).await?
        }
        None => ConsumedReplies {
            processed_through_post_number: topic
                .system_log_post_number()
                .max(topic.processed_through_post_number as usize),
            pending_entries: Vec::new(),
            error: None,
            closed: true,
        },
    };
    let ConsumedReplies {
        mut processed_through_post_number,
        pending_entries,
        error: mut command_error,
        closed,
    } = consumed;
    let mut system_entries = parsed_entries(&topic, &preview, &post_numbers);
    if closed {
        // 停止接收后才出现的回帖没有被处理，不展示其解析提示。
        system_entries.retain(|entry| entry.post_number <= processed_through_post_number);
    }
    system_entries.extend(pending_entries);

    let fixed_floor = topic.system_log_post_number();
    let outcomes =
        runtime.store.command_outcomes(topic.auction_id, topic.thread_id.clone()).await?;
    for outcome in outcomes {
        let persisted_post_number =
            outcome.post_number.and_then(|value| usize::try_from(value).ok());
        let current_post_number = post_numbers.get(outcome.post_id.as_str()).copied();
        if outcome.status == ForumCommandStatus::Pending {
            // pending 是未完成事实，即使帖子后来被编辑或删除，也不能把更新水位推进到它之后。
            let completed_floor = current_post_number
                .map_or(fixed_floor, |value| value.saturating_sub(1).max(fixed_floor));
            processed_through_post_number = processed_through_post_number.min(completed_floor);
            command_error.get_or_insert_with(|| repository_error("论坛命令账本仍有待重试记录"));
        }
        system_entries
            .extend(outcome_entry(&outcome, persisted_post_number.or(current_post_number)));
    }
    let scan_completed = command_error.is_none();
    delay_guard.finish(scan_completed);
    let refreshed = refresh_fixed_posts(
        runtime,
        topic,
        TopicScanProgress {
            processed_through_post_number,
            system_entries,
            scan_completed,
            full_read: mode == ForumTopicScanMode::Full,
        },
        clock,
        poll_interval,
        write_progress,
    )
    .await?;
    *revision_advanced = refreshed.revision_advanced;
    command_error.map_or(Ok(refreshed.next_scan_at), Err)
}

/// 读取主题并记录远端页数观察；页数写入失败只影响告警，不影响本轮结果。
async fn read_topic(
    runtime: &ForumReplyRuntime,
    topic: &ForumReplyTopic,
    cursor: Option<ForumTopicCursor>,
) -> Result<ForumTopicScan, ApplicationError> {
    let fixed_through_post_number =
        u32::try_from(topic.system_log_post_number()).unwrap_or(u32::MAX);
    let scan = runtime
        .reader
        .fetch_topic_since(topic.world, topic.thread_id.clone(), cursor, fixed_through_post_number)
        .await;
    let (operation, pages) = match &scan {
        Ok(scan) => ("record_topic_page_count", scan.page_count.zip(scan.page_limit)),
        Err(ApplicationError::ForumRemote(remote)) if remote.code() == "topic_page_limit" => {
            ("record_topic_page_limit", remote.page_count().zip(remote.page_limit()))
        }
        _ => return scan,
    };
    if let Some((page_count, page_limit)) = pages
        && let Err(error) =
            runtime.store.record_topic_page_count(topic.auction_id, page_count, page_limit).await
    {
        diagnostics::warn_with(
            "forum_reply",
            operation,
            error.diagnostic_kind(),
            topic_context(topic),
        );
    }
    scan
}

/// 一轮待消费的回帖与消费前的账本快照。
struct ReplyBatch<'a> {
    topic: &'a ForumReplyTopic,
    preview: &'a AdminForumPreviewResult,
    post_numbers: &'a HashMap<&'a str, usize>,
    targets: &'a LotTargets,
    outcomes: &'a [ForumCommandOutcome],
}

struct ConsumedReplies {
    processed_through_post_number: usize,
    /// 暂时失败、下一轮会重试的楼层提示；已收口的结果一律从账本投影。
    pending_entries: Vec<ForumSystemLogEntry>,
    error: Option<ApplicationError>,
    /// 消费期间场次已停止接收回帖。
    closed: bool,
}

/// 按楼层顺序消费回帖；前一条暂时失败时停在原处，后续楼层不得先接受竞价。
async fn consume_replies(
    runtime: &ForumReplyRuntime,
    replies: &ReplyBatch<'_>,
) -> Result<ConsumedReplies, ApplicationError> {
    let ReplyBatch { topic, preview, post_numbers, outcomes, .. } = *replies;
    let fixed_floor = topic.system_log_post_number();
    // 先读持久 pending 边界，不能等较晚竞价已提交后才压低展示水位。
    let mut pending_floor = pending_boundary(outcomes, post_numbers, fixed_floor);
    let mut consumed = ConsumedReplies {
        processed_through_post_number: fixed_floor,
        pending_entries: Vec::new(),
        error: None,
        closed: false,
    };
    for post in &preview.posts {
        let Some(post_number) = post_numbers.get(post.post.id.as_str()).copied() else {
            return Err(repository_error("论坛帖子缺少真实楼层映射"));
        };
        if post.post.id == topic.system_log_post_id
            || topic.catalog_continuation.iter().any(|page| page.post_id == post.post.id)
        {
            continue;
        }
        // 领取时 live 不保证扫描时仍 live；停止新回帖消费，最终快照仍须走全页证明。
        // begin_command 在拍卖锁内再次复核，覆盖此只读检查之后的状态竞争。
        if runtime.store.reply_intake(topic.auction_id).await? == ForumReplyIntake::Closed {
            consumed.processed_through_post_number = consumed
                .processed_through_post_number
                .max(topic.processed_through_post_number as usize);
            consumed.closed = true;
            break;
        }
        // 不会再执行的 pending 已在消费前收口，余下的都要等原帖重试成功才能越过。
        if pending_floor.is_some_and(|boundary| post_number > boundary) {
            consumed.error = Some(repository_error("论坛持久 pending 帖尚未解决，停止后续楼层"));
            break;
        }
        if requires_bidder_identity(post)
            && let Err(failure) = consume_post(runtime, replies, post, post_number).await
        {
            let PostFailure { entry, error } = *failure;
            consumed.processed_through_post_number = watermark_before_failure(
                consumed.processed_through_post_number,
                topic.processed_through_post_number,
                post_number,
            );
            consumed.pending_entries.push(entry);
            consumed.error = Some(error);
            break;
        }
        if pending_floor == Some(post_number) {
            let current =
                runtime.store.command_outcomes(topic.auction_id, topic.thread_id.clone()).await?;
            pending_floor = pending_boundary(&current, post_numbers, fixed_floor);
            if pending_floor.is_some_and(|boundary| boundary <= post_number) {
                consumed.error = Some(repository_error("论坛原命令未收口，停止后续楼层"));
                break;
            }
        }
        consumed.processed_through_post_number = post_number;
    }
    Ok(consumed)
}

/// 停在失败楼层时的水位。增量读取跳过了中间分页，本轮最后读到的楼层可能远低于已持久水位；
/// 失败楼层之前、此前已处理过的楼层仍算已处理，不让水位和系统日志无故倒退。
fn watermark_before_failure(consumed: usize, persisted: i32, failing_post_number: usize) -> usize {
    let persisted = usize::try_from(persisted).unwrap_or(0);
    consumed.max(persisted.min(failing_post_number.saturating_sub(1)))
}

/// 单帖暂时失败：错误用于重试收口，提示投影到系统日志。经 `Box` 返回，成功路径不为它预留栈空间。
struct PostFailure {
    entry: ForumSystemLogEntry,
    error: ApplicationError,
}

async fn consume_post(
    runtime: &ForumReplyRuntime,
    replies: &ReplyBatch<'_>,
    post: &AdminForumBidPost,
    post_number: usize,
) -> Result<(), Box<PostFailure>> {
    let ReplyBatch { topic, targets, outcomes, .. } = *replies;
    let post_id = post.post.id.as_str();
    let failed = |line, code, error| {
        Box::new(PostFailure { entry: runtime_warning(post_number, post_id, line, code), error })
    };
    let Some(author_id) = post.post.author_id.as_deref() else {
        tracing::warn!(
            auction_id = %topic.auction_id,
            post_id,
            "论坛帖子缺少可解析的论坛账号数字键，跳过命令"
        );
        return Ok(());
    };
    let skipped = SkippedPost { topic, post, post_number, author_id, outcomes };
    let bidder = match resolve_bidder(runtime, topic, post, author_id).await {
        Ok(Some(bidder)) => bidder,
        // 不变量 1：跳过即落账为拒绝，占名释放或解除拉黑后重扫同一楼层不补执行。
        Ok(None) => {
            return skip_rejected_identity(runtime, &skipped)
                .await
                .map_err(|error| failed(None, "identity_processing_pending", error));
        }
        // 只有权威身份拒绝允许跳过；暂时存储失败不能让较晚楼层先接受竞价。
        Err(error) => return Err(failed(None, "identity_processing_pending", error)),
    };
    skip_missing_lots(runtime, &skipped, targets)
        .await
        .map_err(|error| failed(None, "command_processing_pending", error))?;
    let closed = closed_commands(outcomes, post_id);
    // cancel 是管理动作，只在系统日志提示；notify 只建立关注订阅，不依赖 MoogleMail/PM owner。
    for command in post.commands.iter().filter(|command| command.kind != "cancel") {
        // 同一行重复的 lot 代码是同一个命令身份，只处理一次。
        let mut seen = HashSet::new();
        for lot_code in &command.lot_codes {
            if !seen.insert(lot_code.as_str()) || fully_closed(&closed, command, lot_code) {
                continue;
            }
            let Some(&(lot_id, start_price)) = targets.get(lot_code) else {
                continue;
            };
            let context = ForumCommandContext {
                topic,
                bidder: &bidder,
                post_id,
                post_number,
                lot_code,
                command,
                lot_id,
                start_price,
            };
            // 保留帖子顺序：前一条暂时失败时不执行后续命令，但仍把待重试状态投影到系统日志。
            process_command(runtime, &context)
                .await
                .map_err(|error| failed(Some(command.line), "command_processing_pending", error))?;
        }
    }
    Ok(())
}

/// 一帖在账本里已收口的命令：自然键（行号、lot 代码、类型）到是否已应用。
type ClosedCommands<'a> = HashMap<(i32, &'a str, &'a str), bool>;

fn closed_commands<'a>(outcomes: &'a [ForumCommandOutcome], post_id: &str) -> ClosedCommands<'a> {
    outcomes
        .iter()
        .filter(|outcome| {
            outcome.post_id == post_id && outcome.status != ForumCommandStatus::Pending
        })
        .map(|outcome| {
            let key =
                (outcome.line_number, outcome.lot_code.as_str(), outcome.command_kind.as_str());
            (key, outcome.status == ForumCommandStatus::Applied)
        })
        .collect()
}

/// 该命令是否已无事可做，本轮不必再逐条开事务重放。
///
/// 不变量 1、5：收口状态不可逆，按消费前的账本快照跳过只会少做重放，不会漏掉或重复执行命令；
/// 命令很多的回帖因此只在首次导入时逐条处理，不会每轮都耗尽单主题处理时限。
/// 已应用的出价若附带的订阅还没有收口行，仍须重放以补上订阅。
fn fully_closed(closed: &ClosedCommands<'_>, command: &AdminForumCommand, lot_code: &str) -> bool {
    let (Some(kind), Some(line)) = (ledger_kind(command), i32::try_from(command.line).ok()) else {
        return false;
    };
    match closed.get(&(line, lot_code, kind)) {
        Some(true) => command.notify.is_none() || closed.contains_key(&(line, lot_code, "notify")),
        Some(false) => true,
        None => false,
    }
}

/// 解析回帖者身份；权威拒绝返回 `None`，暂时失败返回错误。
async fn resolve_bidder(
    runtime: &ForumReplyRuntime,
    topic: &ForumReplyTopic,
    post: &AdminForumBidPost,
    author_id: &str,
) -> Result<Option<ForumBidderIdentity>, ApplicationError> {
    let player_name = post.post.author.clone().unwrap_or_default();
    let resolved =
        runtime.store.resolve_bidder(topic.world, author_id.to_owned(), player_name).await;
    let (operation, error) = match resolved {
        Ok(bidder) => return Ok(Some(bidder)),
        Err(error @ ApplicationError::ForumIdentityRejected(_)) => {
            ("reject_bidder_identity", error)
        }
        Err(error) => ("resolve_bidder_identity", error),
    };
    diagnostics::warn_with("forum_reply", operation, error.diagnostic_kind(), topic_context(topic));
    if matches!(error, ApplicationError::ForumIdentityRejected(_)) { Ok(None) } else { Err(error) }
}

fn topic_context(topic: &ForumReplyTopic) -> DiagnosticContext<'_> {
    DiagnosticContext { auction_id: diagnostic_id(&topic.auction_id), ..Default::default() }
}

fn has_pending(outcomes: &[ForumCommandOutcome]) -> bool {
    outcomes.iter().any(|outcome| outcome.status == ForumCommandStatus::Pending)
}

fn pending_boundary(
    outcomes: &[ForumCommandOutcome],
    post_numbers: &HashMap<&str, usize>,
    fixed_floor: usize,
) -> Option<usize> {
    outcomes
        .iter()
        .filter(|outcome| outcome.status == ForumCommandStatus::Pending)
        .map(|outcome| post_numbers.get(outcome.post_id.as_str()).copied().unwrap_or(fixed_floor))
        .min()
}

/// 账本结果的系统日志条目；已应用的命令与无法定位楼层的历史行不展示。
fn outcome_entry(
    outcome: &ForumCommandOutcome,
    post_number: Option<usize>,
) -> Option<ForumSystemLogEntry> {
    let post_number = post_number?;
    // 原始诊断只留本地；错误码及可识别的旧拒绝详情只能映射为白名单英文，不重放命令。
    let (code, detail) = match outcome.status {
        ForumCommandStatus::Pending => warning_message("command_pending"),
        ForumCommandStatus::Rejected => {
            rejection_message(outcome.error_code.as_deref(), outcome.safe_detail.as_deref())
        }
        ForumCommandStatus::Applied => return None,
    };
    let message =
        clean_system_message(&format!("{} {}: {}", outcome.lot_code, outcome.command_kind, detail));
    Some(system_entry(
        post_number,
        &outcome.post_id,
        usize::try_from(outcome.line_number).ok(),
        code,
        &message,
        false,
    ))
}

fn target_map(
    targets: Vec<auction_application::forum::ForumLotTarget>,
    intake: ForumReplyIntake,
) -> Result<LotTargets, ApplicationError> {
    let mut result = HashMap::with_capacity(targets.len());
    for target in targets {
        if target.code.is_empty()
            || target.lot_id.is_nil()
            || result.insert(target.code, (target.lot_id, target.start_price)).is_some()
        {
            return Err(repository_error("论坛 lot 映射重复或无效"));
        }
    }
    // 预览期的 lot 可以全部撤下，此时只剩固定楼层刷新；live/final 没有映射是损坏状态。
    if result.is_empty() && intake != ForumReplyIntake::PreOpen {
        return Err(repository_error("论坛 lot 映射为空"));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commandless_post_does_not_require_bidder_identity() {
        let post = auction_application::admin::AdminForumBidPost {
            post: auction_application::admin::AdminForumPost {
                id: "6956957".to_owned(),
                author_id: Some("1000001".to_owned()),
                author: Some("FixtureBot".to_owned()),
                text: "One01 proxy 999m fast".to_owned(),
                edited: false,
            },
            commands: Vec::new(),
            warnings: Vec::new(),
            ignored: false,
        };

        assert!(!requires_bidder_identity(&post));
    }

    #[test]
    fn failure_keeps_the_watermark_below_the_failing_post() {
        // 增量读取在游标页第一帖失败：保留到失败楼层之前，不退回固定楼层。
        assert_eq!(watermark_before_failure(3, 100, 101), 100);
        assert_eq!(watermark_before_failure(3, 100, 90), 89);
        // 完整读取时已消费楼层更高或持久水位更低，结果不变。
        assert_eq!(watermark_before_failure(42, 10, 43), 42);
    }
}
