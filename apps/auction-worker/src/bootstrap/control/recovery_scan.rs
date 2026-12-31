//! 暂停状态下的恢复核对扫描：按 Sent、已读来信、Sent 详情与论坛主题依次只读取数。

use auction_application::operations::{
    MAX_RECOVERY_SCAN_ENTRIES, WorkerRecoveryForumPost, WorkerRecoveryInboundEntry,
    WorkerRecoveryScanRequest, WorkerRecoveryScanResponse, WorkerRecoverySentEntry,
    WorkerRemoteReadError, WorkerSentLookupCandidate,
};
use auction_domain::World;
use auction_integrations::mooglemail::{MoogleMailError, MoogleMailErrorCategory, MoogleMailWorld};
use auction_time::Timestamp;

use super::remote_reads::WorkerRemoteReads;

impl WorkerRemoteReads {
    /// 暂停状态下的一次有界只读扫描。
    /// 暂停是前置条件：未暂停时拒绝执行，防止恢复核对与正常 Worker 流量交叉读取。
    /// 只读取列表/详情与论坛主题，不执行 send、take、mark-read 或任何本地写入。
    pub(super) async fn scan_for_recovery(
        &self,
        request: WorkerRecoveryScanRequest,
    ) -> Result<WorkerRecoveryScanResponse, WorkerRemoteReadError> {
        if !request.validate() {
            return Err(WorkerRemoteReadError::Invalid);
        }
        if !self.switches.external_access_paused() {
            return Err(WorkerRemoteReadError::NotPaused);
        }
        let observed_at = Timestamp::now();
        let mut response = WorkerRecoveryScanResponse {
            status: "complete".to_owned(),
            observed_at,
            paused: true,
            sent_complete: true,
            read_mail_complete: true,
            pages_scanned: 0,
            errors: Vec::new(),
            sent: Vec::new(),
            read_mail: Vec::new(),
            sent_details: Vec::new(),
            forum: Vec::new(),
        };
        if request.include_sent {
            self.scan_sent(&request, observed_at, &mut response).await;
        }
        if request.include_read_mail {
            self.scan_read_mail(&request, observed_at, &mut response).await;
        }
        self.read_sent_details(&request, observed_at, &mut response).await;
        if request.include_forum {
            self.scan_forum(&request, &mut response).await;
        }
        response.paused = self.switches.external_access_paused();
        if !response.paused {
            response.errors.push("external_access_resumed".to_owned());
        }
        response.errors.sort();
        response.errors.dedup();
        // 响应契约最多 16 个错误码；超出时保留部分完成状态并标记有省略。
        if response.errors.len() > 16 {
            response.errors.truncate(15);
            response.errors.push("recovery_scan_truncated".to_owned());
            response.errors.sort();
            response.errors.dedup();
        }
        if !response.paused || !response.errors.is_empty() {
            response.status = "partial".to_owned();
        } else if !response.sent_complete || !response.read_mail_complete {
            response.status = "truncated".to_owned();
        }
        if !response.validate() {
            return Err(WorkerRemoteReadError::Incompatible);
        }
        Ok(response)
    }

    async fn scan_sent(
        &self,
        request: &WorkerRecoveryScanRequest,
        observed_at: Timestamp,
        response: &mut WorkerRecoveryScanResponse,
    ) {
        let maximum_pages = request.maximum_pages as usize;
        let maximum_entries = MAX_RECOVERY_SCAN_ENTRIES;
        for world_id in &request.sent_worlds {
            if !self.switches.external_access_paused() {
                response.errors.push("external_access_resumed".to_owned());
                response.sent_complete = false;
                break;
            }
            let Some(world) = MoogleMailWorld::parse(world_id) else {
                response.errors.push("sent_world_invalid".to_owned());
                response.sent_complete = false;
                continue;
            };
            let Some(gateway) = self.mail.as_ref().and_then(|mail| mail.gateways.get(&world))
            else {
                response.errors.push("sent_capability_unavailable".to_owned());
                response.sent_complete = false;
                continue;
            };
            // 请求页数是配置上限内的子集；gateway 仍按自身硬上限校验。
            let pages = maximum_pages.min(gateway.maximum_pages());
            match gateway.scan_sent_since(world, request.cutoff_at, observed_at, pages).await {
                Ok(scan) => {
                    response.pages_scanned = response
                        .pages_scanned
                        .saturating_add(u32::try_from(scan.pages_scanned).unwrap_or(u32::MAX));
                    response.sent_complete &= scan.covers_cutoff;
                    let mut entries = scan.entries.into_iter();
                    let remaining = maximum_entries.saturating_sub(response.sent.len());
                    response.sent.extend(entries.by_ref().take(remaining).map(|entry| {
                        WorkerRecoverySentEntry {
                            world: world_id.clone(),
                            external_mail_id: entry.external_mail_id,
                            recipient: entry.recipient,
                            subject: entry.subject,
                            sent_at: entry.sent_at,
                        }
                    }));
                    if entries.next().is_some() {
                        response.sent_complete = false;
                        response.errors.push("recovery_scan_truncated".to_owned());
                    }
                }
                Err(error) => {
                    response.sent_complete = false;
                    response.errors.push(scan_error_code("sent_scan", &error));
                }
            }
        }
    }

    async fn scan_read_mail(
        &self,
        request: &WorkerRecoveryScanRequest,
        observed_at: Timestamp,
        response: &mut WorkerRecoveryScanResponse,
    ) {
        let maximum_pages = request.maximum_pages as usize;
        let maximum_entries = MAX_RECOVERY_SCAN_ENTRIES;
        for world_id in &request.read_mail_worlds {
            if !self.switches.external_access_paused() {
                response.errors.push("external_access_resumed".to_owned());
                response.read_mail_complete = false;
                break;
            }
            let Some(world) = MoogleMailWorld::parse(world_id) else {
                response.errors.push("read_mail_world_invalid".to_owned());
                response.read_mail_complete = false;
                continue;
            };
            let Some(gateway) = self.mail.as_ref().and_then(|mail| mail.gateways.get(&world))
            else {
                response.errors.push("read_mail_capability_unavailable".to_owned());
                response.read_mail_complete = false;
                continue;
            };
            let pages = maximum_pages.min(gateway.maximum_pages());
            match gateway.scan_read_mail_since(world, request.cutoff_at, observed_at, pages).await {
                Ok(scan) => {
                    response.pages_scanned = response
                        .pages_scanned
                        .saturating_add(u32::try_from(scan.pages_scanned).unwrap_or(u32::MAX));
                    response.read_mail_complete &= scan.covers_cutoff;
                    let mut entries = scan.entries.into_iter();
                    let remaining = maximum_entries.saturating_sub(response.read_mail.len());
                    response.read_mail.extend(entries.by_ref().take(remaining).map(|entry| {
                        WorkerRecoveryInboundEntry {
                            world: world_id.clone(),
                            external_mail_id: entry.external_mail_id,
                            sender: entry.sender,
                            subject: entry.subject,
                            received_at: entry.received_at,
                        }
                    }));
                    if entries.next().is_some() {
                        response.read_mail_complete = false;
                        response.errors.push("recovery_scan_truncated".to_owned());
                    }
                }
                Err(error) => {
                    response.read_mail_complete = false;
                    response.errors.push(scan_error_code("read_mail_scan", &error));
                }
            }
        }
    }

    async fn read_sent_details(
        &self,
        request: &WorkerRecoveryScanRequest,
        observed_at: Timestamp,
        response: &mut WorkerRecoveryScanResponse,
    ) {
        // 请求校验已把 sent_details 限制在 MAX_RECOVERY_SENT_DETAILS 以内，远小于条目上限。
        for detail in &request.sent_details {
            if !self.switches.external_access_paused() {
                response.sent_complete = false;
                response.errors.push("external_access_resumed".to_owned());
                break;
            }
            let Some(world) = MoogleMailWorld::parse(&detail.world) else {
                response.sent_complete = false;
                response.errors.push("sent_detail_world_invalid".to_owned());
                continue;
            };
            let Some(gateway) = self.mail.as_ref().and_then(|mail| mail.gateways.get(&world))
            else {
                response.sent_complete = false;
                response.errors.push("sent_capability_unavailable".to_owned());
                continue;
            };
            match gateway.read_sent(world, &detail.external_mail_id, observed_at).await {
                Ok(snapshot) => {
                    response.sent_details.push(WorkerSentLookupCandidate {
                        world: detail.world.clone(),
                        external_mail_id: snapshot.external_mail_id,
                        recipient: snapshot.recipient,
                        subject: snapshot.subject,
                        sent_at: Some(snapshot.sent_at),
                        remaining_credits: snapshot.remaining_credits,
                        cod_pending: snapshot.cod_pending,
                        remaining_equipment_ids: snapshot.remaining_equipment_ids,
                        collected: snapshot.collected,
                        observed_at: snapshot.observed_at,
                    });
                }
                Err(error) => {
                    response.sent_complete = false;
                    response.errors.push(scan_error_code("sent_detail", &error));
                }
            }
        }
    }

    async fn scan_forum(
        &self,
        request: &WorkerRecoveryScanRequest,
        response: &mut WorkerRecoveryScanResponse,
    ) {
        let maximum_entries = MAX_RECOVERY_SCAN_ENTRIES;
        // 没有目标时不需要读取论坛；未配置能力但有目标时明确报告不可用。
        if let Some(reader) = self.forum.as_ref() {
            'forum_targets: for target in &request.forum_threads {
                if !self.switches.external_access_paused() {
                    response.errors.push("external_access_resumed".to_owned());
                    break;
                }
                let Some(world) = World::from_name(&target.world) else {
                    response.errors.push("forum_world_invalid".to_owned());
                    continue;
                };
                match reader
                    .fetch_topic_since(
                        world,
                        target.thread_id.clone(),
                        None,
                        target.after_post_number,
                    )
                    .await
                {
                    Ok(scan) => {
                        if scan.validate().is_err() {
                            response.errors.push("forum_scan_invalid".to_owned());
                            continue;
                        }
                        match (scan.page_count, scan.page_limit) {
                            (Some(page_count), Some(page_limit)) if page_count > page_limit => {
                                response.errors.push("forum_scan_truncated".to_owned());
                            }
                            (Some(_), Some(_)) => {}
                            _ => response.errors.push("forum_scan_incomplete_metadata".to_owned()),
                        }
                        // 固定楼层页（目录续页与系统日志）在前、用户回帖在后；
                        // `ForumTopicScan::validate` 保证与预览帖子等长且一一对应。
                        for (post_number, post) in scan
                            .fixed_post_numbers
                            .iter()
                            .chain(scan.post_numbers.iter())
                            .zip(&scan.preview.posts)
                        {
                            if *post_number > target.after_post_number {
                                if response.forum.len() >= maximum_entries {
                                    response.errors.push("recovery_scan_truncated".to_owned());
                                    break 'forum_targets;
                                }
                                response.forum.push(WorkerRecoveryForumPost {
                                    world: target.world.clone(),
                                    thread_id: target.thread_id.clone(),
                                    post_id: post.post.id.clone(),
                                    post_number: *post_number,
                                });
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            kind = error.safe_kind(),
                            phase = "recovery_forum_scan",
                            "恢复核对读取论坛主题失败"
                        );
                        response.errors.push("forum_scan_failed".to_owned());
                    }
                }
            }
        } else if !request.forum_threads.is_empty() {
            response.errors.push("forum_capability_unavailable".to_owned());
        }
    }
}

/// 远端读取失败的稳定错误码：`{前缀}_configuration`、`{前缀}_timeout` 或 `{前缀}_failed`。
fn scan_error_code(prefix: &str, error: &MoogleMailError) -> String {
    let suffix = match error.category {
        MoogleMailErrorCategory::Configuration => "configuration",
        MoogleMailErrorCategory::SentScanTimeout => "timeout",
        _ => "failed",
    };
    format!("{prefix}_{suffix}")
}
