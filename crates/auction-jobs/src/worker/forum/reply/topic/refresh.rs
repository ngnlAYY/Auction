//! 固定楼层刷新：目录、目录续页与系统日志的渲染、发布和提交。

use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::{DiagnosticContext, DiagnosticError};
use auction_application::forum::{
    ForumRenderedPost, ForumSystemLogEntry, ForumTopicMetadata, ForumWriteProgress,
    forum_post_bodies_match,
};

use super::super::ForumReplyRuntime;
use super::super::completion::repository_error;
use super::proof::{WriteIntentGuard, prove_write_unknown};
use super::schedule::{completed_scan_times, next_scan_at};
use crate::worker::diagnostics;
use crate::worker::forum::sync::links::resolve_public_url;

pub(super) struct TopicScanProgress {
    pub(super) processed_through_post_number: usize,
    pub(super) system_entries: Vec<ForumSystemLogEntry>,
    pub(super) scan_completed: bool,
}

/// 固定楼层刷新结果；`revision_advanced` 表示暂存进度已提交、claim 的内容版本已推进。
pub(super) struct RefreshOutcome {
    pub(super) next_scan_at: Option<auction_time::Timestamp>,
    pub(super) revision_advanced: bool,
}

impl RefreshOutcome {
    const fn unchanged() -> Self {
        Self { next_scan_at: None, revision_advanced: false }
    }

    const fn progress() -> Self {
        Self { next_scan_at: None, revision_advanced: true }
    }

    const fn completed(next_scan_at: auction_time::Timestamp) -> Self {
        Self { next_scan_at: Some(next_scan_at), revision_advanced: false }
    }
}

pub(super) async fn refresh_fixed_posts(
    runtime: &ForumReplyRuntime,
    mut topic: auction_application::forum::ForumReplyTopic,
    scan: TopicScanProgress,
    clock: &dyn auction_application::core::Clock,
    poll_interval: auction_time::Duration,
    write_progress: &ForumWriteProgress,
) -> Result<RefreshOutcome, ApplicationError> {
    let TopicScanProgress { processed_through_post_number, system_entries, scan_completed } = scan;
    let processed_through_post_number_i32 =
        i32::try_from(processed_through_post_number).map_err(|error| {
            diagnostics::warn(
                "forum_reply",
                "convert_post_number",
                error.diagnostic_kind(),
                DiagnosticContext::default(),
            );
            repository_error("论坛已处理楼层超出持久化范围")
        })?;
    // 这是完整主题快照的派生水位，不是历史命令楼层；删帖或未解决 pending 可使当前边界下降。
    // 存储仍通过内容 revision 和 claim CAS 防止过期扫描覆盖，命令账本的历史楼层不变。
    let mut snapshot = runtime.store.load_current_snapshot(topic.auction_id).await?;
    // pending 阻断扫描完成时只更新变化页，不能反复 POST 未变化的终态正文。
    let confirmed_terminal_version = (matches!(
        snapshot.state,
        auction_domain::AuctionStatus::Settled | auction_domain::AuctionStatus::Cancelled
    ) && scan_completed)
        .then_some(snapshot.state_version);
    snapshot.public_url =
        resolve_public_url(runtime.public_base_url.as_deref(), snapshot.public_url.as_deref())?;
    let link_targets =
        snapshot.lots.iter().map(|lot| lot.equipment_link_target.clone()).collect::<Vec<_>>();
    let equipment_links =
        runtime.equipment_links.resolve_public_equipment_links(&link_targets).await?;
    let catalog = runtime
        .renderer
        .render(snapshot, equipment_links)
        .map_err(|error| repository_error(&error.to_string()))?;
    if catalog.catalog_continuation.len() != topic.catalog_continuation.len() {
        return Err(repository_error("论坛已发布目录页数不能在刷新时改变"));
    }
    let system_log = runtime
        .renderer
        .render_system_log(
            topic.auction_id,
            topic.catalog_continuation.len() + 1,
            processed_through_post_number,
            system_entries,
        )
        .map_err(|error| repository_error(&error.to_string()))?;
    // 不变量 4：未知写入门禁下先只读证明全部固定楼层（渲染、库镜像或写前意图之一），
    // 证明之前绝不发 POST；任一楼层三者皆不等则失败关闭等待人工。证明通过时，已证明的远端内容
    // 与清门禁、清意图同事务落为镜像（不变量：任意时刻远端内容 ∈ {库镜像, 当前意图}），
    // 之后与本轮渲染不同的楼层经正常编辑路径写入（仍先登记新意图）。
    // 不推进 content_revision：这是同一领取内的镜像修正，围栏由 token、owner、fencing、租约
    // 与存储 UPDATE 的当前 revision 条件保证；不推进也避免与暂存进度的 revision_advanced 叠加。
    // 采纳后若本轮失败收口仍用领取时的旧副本再置 write_unknown，远端等于已持久化镜像，
    // 下一轮经镜像候选即可证明，不会死锁。
    if topic.content_last_error_code.as_deref() == Some("write_unknown") {
        let (proven_catalog, proven_system_log) =
            prove_write_unknown(runtime, &topic, &catalog, &system_log).await?;
        runtime
            .store
            .clear_content_write_gate(
                topic.clone(),
                proven_catalog.clone(),
                proven_system_log.clone(),
                clock.now(),
            )
            .await?;
        // 持久化成功之后才同步内存副本，使后续“渲染 ≠ 镜像”直接反映远端真实内容。
        topic.title = proven_catalog.title;
        topic.catalog_body = proven_catalog.body;
        topic.system_log_body = proven_system_log.body;
        for (previous, page) in
            topic.catalog_continuation.iter_mut().zip(proven_catalog.catalog_continuation)
        {
            previous.body = page.body;
        }
        topic.content_last_error_code = None;
        topic.content_write_intent = None;
    }
    let intent = WriteIntentGuard::new(&catalog, &system_log, clock);
    let catalog_changed = catalog.title != topic.title
        || !forum_post_bodies_match(&catalog.body, &topic.catalog_body);
    let continuation_changed = catalog
        .catalog_continuation
        .iter()
        .zip(&topic.catalog_continuation)
        .any(|(page, previous)| !forum_post_bodies_match(&page.body, &previous.body));
    let system_log_changed = !forum_post_bodies_match(&system_log.body, &topic.system_log_body);
    let floor_changed = processed_through_post_number_i32 != topic.processed_through_post_number;
    if confirmed_terminal_version.is_some() {
        // 准备完成终态刷新时，即使本地正文相同也须确认全部固定帖，不能用 live 镜像伪造完成。
        reconcile_or_edit_fixed_post(
            runtime,
            &topic,
            &intent,
            &topic.catalog_post_id,
            Some(ForumTopicMetadata {
                title: Some(catalog.title.clone()),
                description: Some(catalog.description.clone()),
            }),
            ForumRenderedPost { body: catalog.body.clone() },
            write_progress,
        )
        .await?;
        reconcile_or_edit_fixed_post(
            runtime,
            &topic,
            &intent,
            &topic.system_log_post_id,
            None,
            system_log.clone(),
            write_progress,
        )
        .await?;
    }
    // 续页同样受逐帖证明与写前意图保护；全部页面证明齐备后才推进本地版本/水位。
    for (page, previous) in catalog.catalog_continuation.iter().zip(&topic.catalog_continuation) {
        if confirmed_terminal_version.is_some()
            || !forum_post_bodies_match(&page.body, &previous.body)
        {
            reconcile_or_edit_fixed_post(
                runtime,
                &topic,
                &intent,
                &previous.post_id,
                None,
                page.clone(),
                write_progress,
            )
            .await?;
        }
    }
    // 仅在全部固定帖证明之后携带终态版本；存储完成入口再锁定拍卖复核。
    // scan 未完成时仅保存部分进度，绝不写终态完成版本。
    topic.confirmed_terminal_version = confirmed_terminal_version;
    if !catalog_changed && !continuation_changed && !system_log_changed {
        if !scan_completed {
            if !floor_changed {
                return Ok(RefreshOutcome::unchanged());
            }
            let updated_at = clock.now();
            runtime
                .store
                .record_fixed_posts_progress(
                    topic,
                    catalog,
                    system_log,
                    processed_through_post_number_i32,
                    updated_at,
                )
                .await?;
            write_progress.confirm_write();
            return Ok(RefreshOutcome::progress());
        }
        let (updated_at, next_scan_at) =
            completed_scan_times(runtime, &topic, clock, poll_interval).await?;
        runtime
            .store
            .finish_topic_scan(topic, processed_through_post_number_i32, updated_at, next_scan_at)
            .await?;
        write_progress.confirm_write();
        return Ok(RefreshOutcome::completed(next_scan_at));
    }
    if catalog_changed && confirmed_terminal_version.is_none() {
        reconcile_or_edit_fixed_post(
            runtime,
            &topic,
            &intent,
            &topic.catalog_post_id,
            Some(ForumTopicMetadata {
                title: Some(catalog.title.clone()),
                description: Some(catalog.description.clone()),
            }),
            ForumRenderedPost { body: catalog.body.clone() },
            write_progress,
        )
        .await?;
    }
    if system_log_changed && confirmed_terminal_version.is_none() {
        reconcile_or_edit_fixed_post(
            runtime,
            &topic,
            &intent,
            &topic.system_log_post_id,
            None,
            system_log.clone(),
            write_progress,
        )
        .await?;
    }
    let updated_at = clock.now();
    if !scan_completed {
        runtime
            .store
            .record_fixed_posts_progress(
                topic,
                catalog,
                system_log,
                processed_through_post_number_i32,
                updated_at,
            )
            .await?;
        write_progress.confirm_write();
        return Ok(RefreshOutcome::progress());
    }
    let next_scan_at = next_scan_at(runtime, &topic, updated_at, poll_interval).await?;
    runtime
        .store
        .record_fixed_posts_update(
            topic,
            catalog,
            system_log,
            processed_through_post_number_i32,
            updated_at,
            next_scan_at,
        )
        .await?;
    write_progress.confirm_write();
    Ok(RefreshOutcome::completed(next_scan_at))
}

async fn reconcile_or_edit_fixed_post(
    runtime: &ForumReplyRuntime,
    topic: &auction_application::forum::ForumReplyTopic,
    intent: &WriteIntentGuard<'_>,
    post_id: &str,
    metadata: Option<ForumTopicMetadata>,
    expected: ForumRenderedPost,
    write_progress: &ForumWriteProgress,
) -> Result<(), ApplicationError> {
    // 门禁已在 refresh_fixed_posts 的只读证明中清除；这里只负责日常读回比较。
    if runtime.verify_post_body {
        let current = runtime
            .writer
            .read_post(topic.world, topic.thread_id.clone(), post_id.to_owned())
            .await?;
        // 首帖正文相同不证明状态标题已更新；未知结果也必须取得真实元数据。
        if current.matches(&expected.body, metadata.as_ref()) {
            return Ok(());
        }
    }
    // 不变量 4：第一次 POST 之前先在围栏下登记写前意图；登记失败不发 POST。
    intent.ensure_registered(runtime, topic).await?;
    let verification = runtime.verify_post_body.then(|| (expected.body.clone(), metadata.clone()));
    let proof = runtime
        .writer
        .edit_post(
            topic.world,
            topic.thread_id.clone(),
            post_id.to_owned(),
            metadata,
            expected,
            write_progress.clone(),
        )
        .await?;
    if proof.thread_id != topic.thread_id || proof.post_id != post_id {
        return Err(auction_application::forum::ForumRemoteError::new(
            "write_unknown",
            false,
            true,
        )
        .into());
    }
    if let Some((expected_body, metadata)) = verification {
        let observed = runtime
            .writer
            .read_post(topic.world, topic.thread_id.clone(), post_id.to_owned())
            .await?;
        if !observed.matches(&expected_body, metadata.as_ref()) {
            return Err(auction_application::forum::ForumRemoteError::new(
                "write_unknown",
                false,
                true,
            )
            .into());
        }
    }
    Ok(())
}
