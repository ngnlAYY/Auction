//! 增量扫描计划、进程内检查点与收件窗口选择。
//!
//! 检查点只决定“是否需要完整校验”，提交游标仍由 claim 持有；前缀扫描只缩小
//! 观察范围，窗口内容仍需逐封详情解析与既有证明流程。

use std::collections::{HashSet, VecDeque};

use auction_application::mail::{
    MAX_MAIL_POLL_BATCH_SIZE, MailScanAnchor, MailScanEvent, MailScanOutcome, MailScanReason,
    MailScanStream, MailScanWatermark, plan_mail_scan,
};
use auction_time::Timestamp;

use super::super::super::client::MoogleMailReadRound;
use super::error::read_journal_unavailable;
use super::window::{
    RecoveryPass, RecoveryRows, admissible_rows_behind_cursor, incoming_window_rows,
    incoming_window_with_behind_cursor, new_mail_ids,
};
use super::{MoogleMailGateway, ReadJournalContext};
use crate::clients::mooglemail::error::MoogleMailError;
use crate::clients::mooglemail::gateway::protocol_error;
use crate::clients::mooglemail::parser::MoogleMailSummary;
use crate::clients::mooglemail::protocol::{
    MoogleMailCookie, MoogleMailOperation, MoogleMailWorld,
};
use crate::clients::mooglemail::scan_checkpoint::advance_scan_checkpoint;
use crate::safe_diagnostics;

/// 游标之前的行（晚到的玩家来信、系统退件）能否并入窗口所需的上下文。
#[derive(Clone, Copy)]
pub(super) struct BehindCursorAdmission<'a> {
    /// 读取日志；没有时无法判断是否已入站，不放行。
    pub(super) journal: Option<ReadJournalContext<'a>>,
    /// 寄售收件门控是否打开：打开时寄售退件由候选路径处理，一并放行。
    pub(super) consignment_candidates: bool,
}

impl MoogleMailGateway {
    fn scan_plan(
        &self,
        world: MoogleMailWorld,
        stream: MailScanStream,
    ) -> auction_application::mail::MailScanPlan {
        let checkpoint = self
            .scan_checkpoints
            .lock()
            .ok()
            .and_then(|checkpoints| checkpoints.get(&(world, stream)).cloned());
        plan_mail_scan(
            checkpoint.as_ref(),
            Timestamp::now(),
            self.client.mail_scan_daily_full_interval(),
        )
    }

    /// 只推进进程内检查点；水位不是提交游标，轮询仍以 claim.cursor_value 为锚点。
    fn record_scan_checkpoint(
        &self,
        world: MoogleMailWorld,
        stream: MailScanStream,
        newest: Option<MailScanWatermark>,
        observed_at: Timestamp,
        full: bool,
    ) {
        let Ok(mut checkpoints) = self.scan_checkpoints.lock() else {
            tracing::warn!("MoogleMail 扫描检查点锁不可用；本轮结果照常返回");
            return;
        };
        let key = (world, stream);
        let checkpoint =
            advance_scan_checkpoint(checkpoints.get(&key), newest, full.then_some(observed_at));
        checkpoints.insert(key, checkpoint);
    }

    fn observe_scan(&self, world: MoogleMailWorld, event: MailScanEvent) {
        self.scan_observer.observe(world.as_str(), event);
    }

    /// 目标已知的恢复读取：读到最低待读 MID 即停；锚点缺失时回退完整枚举并保持失败关闭。
    ///
    /// `pass.whole` 只为找回前缀之外的行：不用锚点，超过页数上限时交出已读到的行，仍缺的行由
    /// 调用方按缺少列表证据处理。
    pub(super) async fn recovery_rows(
        &self,
        world: MoogleMailWorld,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        pass: RecoveryPass,
        anchor: Option<&MailScanAnchor>,
    ) -> Result<RecoveryRows, MoogleMailError> {
        let RecoveryPass { read_mail, whole } = pass;
        let stream = if read_mail { MailScanStream::ReadMail } else { MailScanStream::Inbox };
        if let Some(anchor) = anchor.filter(|_| !whole) {
            let scan = self
                .client
                .observe_incoming_prefix(
                    cookie,
                    round,
                    self.config.maximum_pages,
                    read_mail,
                    anchor,
                )
                .await?;
            if scan.anchor_found {
                self.observe_scan(
                    world,
                    MailScanEvent::Prefix {
                        stream,
                        outcome: MailScanOutcome::Complete,
                        reason: None,
                    },
                );
                tracing::debug!(
                    world = world.as_str(),
                    stream = stream.label(),
                    pages_scanned = scan.pages_scanned,
                    "MoogleMail 恢复读取在最低待读 MID 处停止"
                );
                return Ok(RecoveryRows::Prefix(scan));
            }
            self.observe_scan(
                world,
                MailScanEvent::Prefix {
                    stream,
                    outcome: MailScanOutcome::Error,
                    reason: scan.issue,
                },
            );
        }
        let list = self
            .client
            .observe_incoming_list(cookie, round, self.config.maximum_pages, read_mail)
            .await?;
        let (outcome, reason) = if list.complete {
            (MailScanOutcome::Complete, MailScanReason::RequestedFull)
        } else if whole {
            (MailScanOutcome::PageLimit, MailScanReason::PageLimit)
        } else {
            return Err(protocol_error(world, MoogleMailOperation::Inbox));
        };
        self.observe_scan(world, MailScanEvent::Verification { stream, outcome, reason });
        Ok(RecoveryRows::Full(list))
    }

    /// 优先从前缀构建窗口；每日校验、缺锚点或超限才完整枚举。
    ///
    /// 窗口内容仍需业务幂等；水位缺失或分页位移时立即回退完整扫描。
    pub(super) async fn select_incoming_window(
        &self,
        world: MoogleMailWorld,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        cursor: Option<&str>,
        limit: usize,
        admission: BehindCursorAdmission<'_>,
    ) -> Result<VecDeque<MoogleMailSummary>, MoogleMailError> {
        let plan = self.scan_plan(world, MailScanStream::Inbox);
        self.observe_scan(
            world,
            MailScanEvent::Plan {
                stream: MailScanStream::Inbox,
                mode: plan.mode,
                reason: plan.reason,
            },
        );
        let anchor = cursor.and_then(MailScanAnchor::from_cursor);
        let mut prefix = None;
        if let Some(anchor) = anchor.as_ref() {
            let scan = self
                .client
                .observe_incoming_prefix(cookie, round, self.config.maximum_pages, false, anchor)
                .await?;
            if scan.anchor_found {
                self.observe_scan(
                    world,
                    MailScanEvent::Prefix {
                        stream: MailScanStream::Inbox,
                        outcome: MailScanOutcome::Complete,
                        reason: None,
                    },
                );
                tracing::debug!(
                    world = world.as_str(),
                    pages_scanned = scan.pages_scanned,
                    "MoogleMail 收件前缀扫描在锚点处停止"
                );
                prefix = Some(scan);
            } else {
                let reason = scan.issue.unwrap_or(MailScanReason::ReadUnavailable);
                self.observe_scan(
                    world,
                    MailScanEvent::Prefix {
                        stream: MailScanStream::Inbox,
                        outcome: MailScanOutcome::Error,
                        reason: Some(reason),
                    },
                );
            }
        }
        // `NoWatermark`（例如空列表或上次超限）仍可用持久游标做前缀；
        // 只有首次、检查点损坏、从未校验或每日到期才需要完整枚举。
        let verification_due = matches!(
            plan.reason,
            MailScanReason::NoCheckpoint
                | MailScanReason::InvalidCheckpoint
                | MailScanReason::NoFullVerification
                | MailScanReason::DailyVerification
                | MailScanReason::RequestedFull
        );
        if !verification_due && let Some(prefix) = prefix {
            self.record_scan_checkpoint(
                world,
                MailScanStream::Inbox,
                prefix.newest.clone(),
                round.observed_at(),
                false,
            );
            return self.incoming_window(world, admission, &prefix.summaries, cursor, limit).await;
        }
        let full = match self
            .client
            .observe_incoming_list(cookie, round, self.config.maximum_pages, false)
            .await
        {
            Ok(full) => full,
            Err(error) => {
                if let Some(prefix) = prefix {
                    // 每日校验读取失败只告警；前缀已经证明比游标更新的窗口完整。
                    // 完整校验失败也计为一次校验尝试：否则每个轮询轮都会立刻重试同一
                    // 失败的全量扫描。水位保持为空，不推进游标。
                    self.record_scan_checkpoint(
                        world,
                        MailScanStream::Inbox,
                        None,
                        round.observed_at(),
                        true,
                    );
                    self.observe_scan(
                        world,
                        MailScanEvent::Verification {
                            stream: MailScanStream::Inbox,
                            outcome: MailScanOutcome::Error,
                            reason: plan.reason,
                        },
                    );
                    tracing::warn!(
                        world = world.as_str(),
                        "MoogleMail 完整校验读取失败；沿用已确认的前缀窗口"
                    );
                    return self
                        .incoming_window(world, admission, &prefix.summaries, cursor, limit)
                        .await;
                }
                return Err(error);
            }
        };
        let outcome =
            if full.complete { MailScanOutcome::Complete } else { MailScanOutcome::PageLimit };
        // 计划外的完整枚举（前缀缺失回退）以 requested_full 记录，不冒充每日校验。
        let verification_reason =
            if verification_due { plan.reason } else { MailScanReason::RequestedFull };
        self.observe_scan(
            world,
            MailScanEvent::Verification {
                stream: MailScanStream::Inbox,
                outcome,
                reason: if full.complete { verification_reason } else { MailScanReason::PageLimit },
            },
        );
        let watermark = if full.complete {
            // 只有能通过自身校验的首行才能当水位；未校验的 MID/时间会把检查点写成无效状态。
            full.summaries
                .first()
                .map(|summary| MailScanWatermark {
                    mail_id: summary.external_mail_id.clone(),
                    observed_at: summary.received_at,
                })
                .filter(MailScanWatermark::validate)
        } else {
            // 未到末页的枚举不能推进“已完整扫描”的水位；只更新校验时间。
            None
        };
        // 超限也算一次校验尝试；避免每个轮询轮都重扫同一超长列表。
        self.record_scan_checkpoint(
            world,
            MailScanStream::Inbox,
            watermark,
            round.observed_at(),
            true,
        );
        if !full.complete {
            // 超过页数上限只告警；若前缀已确认窗口完整则继续轮询，否则维持原失败关闭。
            if let Some(prefix) = &prefix {
                return self
                    .incoming_window(world, admission, &prefix.summaries, cursor, limit)
                    .await;
            }
            return Err(protocol_error(world, MoogleMailOperation::Inbox));
        }
        if let Some(prefix) = &prefix {
            self.compare_incoming_shadow(world, &full.summaries, &prefix.summaries, cursor);
        }
        self.incoming_window(world, admission, &full.summaries, cursor, limit).await
    }

    /// 游标之后的新邮件窗口，并入被游标挡住、本地尚无入站事实的行：玩家来信与系统结算退件；
    /// 寄售收件门控打开时也包括寄售退件。
    ///
    /// MID 不随到达时间单调：玩家来信可能带着小于游标的 MID 晚到，退件沿用原邮件的 MID；晚到的
    /// 注册或投稿、买家退回或付款违约召回的邮件只有这样才能入站（不变量 5：是否处理过以持久
    /// 入站事实为准，不靠游标推断）。没有读取日志的入口无法判断是否已入站，不放行；入站事实
    /// 查询失败整页失败关闭（不变量 6）。前缀只观察到游标行为止，列表时间比游标行更旧的行由
    /// 启动后首轮与每日的完整枚举覆盖。
    async fn incoming_window(
        &self,
        world: MoogleMailWorld,
        admission: BehindCursorAdmission<'_>,
        rows: &[MoogleMailSummary],
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<VecDeque<MoogleMailSummary>, MoogleMailError> {
        let candidates =
            admissible_rows_behind_cursor(rows, cursor, admission.consignment_candidates);
        let Some((store, claim)) = admission.journal.filter(|_| !candidates.is_empty()) else {
            return Ok(incoming_window_rows(rows, cursor, limit));
        };
        let listed: Vec<String> =
            candidates.iter().map(|summary| summary.external_mail_id.clone()).collect();
        let mut recorded = HashSet::with_capacity(listed.len());
        for chunk in listed.chunks(usize::from(MAX_MAIL_POLL_BATCH_SIZE)) {
            recorded.extend(store.recorded_reads(claim.clone(), chunk.to_vec()).await.map_err(
                safe_diagnostics::warn_map("mooglemail_read", "recorded_reads", || {
                    read_journal_unavailable(world)
                }),
            )?);
        }
        let behind: Vec<MoogleMailSummary> = candidates
            .into_iter()
            .filter(|summary| !recorded.contains(&summary.external_mail_id))
            .cloned()
            .collect();
        if !behind.is_empty() {
            tracing::info!(
                world_id = world.as_str(),
                behind_cursor = behind.len(),
                "MoogleMail 收件窗口放行游标之前尚未入站的邮件"
            );
        }
        Ok(incoming_window_with_behind_cursor(rows, cursor, limit, behind))
    }

    fn compare_incoming_shadow(
        &self,
        world: MoogleMailWorld,
        legacy: &[MoogleMailSummary],
        candidate: &[MoogleMailSummary],
        cursor: Option<&str>,
    ) {
        let legacy = new_mail_ids(legacy, cursor);
        let candidate = new_mail_ids(candidate, cursor);
        let shadow = auction_application::mail::compare_mail_scan_mids(&legacy, &candidate);
        self.observe_scan(
            world,
            MailScanEvent::Shadow {
                stream: MailScanStream::Inbox,
                outcome: MailScanOutcome::Complete,
                mid_sets_equal: shadow.is_match(),
            },
        );
        if !shadow.is_match() {
            tracing::warn!(
                world = world.as_str(),
                legacy_only = shadow.legacy_only,
                candidate_only = shadow.candidate_only,
                "MoogleMail 增量窗口与完整枚举的新增 MID 集合不一致"
            );
        }
    }
}
