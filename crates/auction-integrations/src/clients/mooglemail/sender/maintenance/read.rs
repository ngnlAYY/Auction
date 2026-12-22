//! Read Mail 的维护观察：水位前缀加每日一次完整校验，只统计观察到数量。
//!
//! 水位与游标都不是已读或收取证明；完整枚举超限只告警，绝不阻断轮询。

use auction_application::external_metrics::{MailBudget, MailPhase};
use auction_application::mail::{
    MailScanAnchor, MailScanEvent, MailScanMode, MailScanOutcome, MailScanReason, MailScanStream,
    MailScanWatermark, numeric_mail_scan_id, plan_mail_scan,
};
use tokio::time::{Instant, timeout_at};

use super::super::scan::read_watermark;
use super::super::{MoogleMailSender, proof};
use crate::clients::mooglemail::{
    MoogleMailCookie, MoogleMailError, MoogleMailWorld, client::MoogleMailReadRound,
    parser::MoogleMailSummary,
};
use crate::safe_diagnostics;

impl MoogleMailSender {
    /// 已读历史列表与 Take/持久 pending 恢复共用数据；不得据此创建新入站命令。
    pub async fn scan_read_summaries(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
    ) -> Result<Vec<MoogleMailSummary>, MoogleMailError> {
        let deadline = Instant::now()
            .checked_add(self.verification_budget)
            .ok_or_else(|| proof::scan_timeout(world))?;
        let round = self.client.read_round(cookie, world, false)?;
        // 重启后的首个维护轮恢复持久检查点；作用域不匹配或损坏时回退完整校验。
        self.ensure_scan_checkpoint(cookie, world, MailScanStream::ReadMail).await;
        let checkpoint = self.scan_checkpoint(cookie, world, MailScanStream::ReadMail);
        let plan = plan_mail_scan(
            checkpoint.as_ref(),
            auction_time::Timestamp::now(),
            self.client.mail_scan_daily_full_interval(),
        );
        self.observe_scan(
            world,
            MailScanEvent::Plan {
                stream: MailScanStream::ReadMail,
                mode: plan.mode,
                reason: plan.reason,
            },
        );
        let shadow_anchor = checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.watermark.as_ref().map(MailScanWatermark::anchor));
        let mut prefix = None;
        if plan.mode == MailScanMode::Incremental
            && let Some(anchor) = plan.after.as_ref()
            && let Some(summaries) =
                self.try_incremental_read_prefix(cookie, world, &round, anchor, deadline).await?
        {
            return Ok(summaries);
        }
        if plan.mode == MailScanMode::Full
            && let Some(anchor) = shadow_anchor.as_ref()
        {
            // 完整校验轮同时观察前缀，供影子比较；失败只丢弃样本，不改变完整结果。
            let shadow_deadline = Instant::now()
                .checked_add(self.verification_budget / 3)
                .map_or(deadline, |limit| limit.min(deadline));
            if let Ok(scan) = timeout_at(
                shadow_deadline,
                self.client.observe_incoming_prefix(
                    cookie,
                    &round,
                    self.verification_pages,
                    true,
                    anchor,
                ),
            )
            .await
                && let Ok(scan) = scan
                && scan.anchor_found
            {
                prefix = Some(scan);
            }
        }
        // 计划外的完整枚举（前缀回退）以 requested_full 记录，不冒充每日校验。
        let verification_reason = if plan.mode == MailScanMode::Full {
            plan.reason
        } else {
            MailScanReason::RequestedFull
        };
        let shadow = shadow_anchor
            .as_ref()
            .map(|anchor| anchor.mail_id.as_str())
            .zip(prefix.as_ref().map(|prefix| prefix.summaries.as_slice()));
        self.finish_read_full_scan(cookie, world, &round, deadline, verification_reason, shadow)
            .await
    }

    /// 从水位锚点读前缀并返回锚点之后的新行；`None` 表示本轮须回退完整扫描。
    async fn try_incremental_read_prefix(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        round: &MoogleMailReadRound,
        anchor: &MailScanAnchor,
        deadline: Instant,
    ) -> Result<Option<Vec<MoogleMailSummary>>, MoogleMailError> {
        let scan = timeout_at(
            deadline,
            self.client.observe_incoming_prefix(
                cookie,
                round,
                self.verification_pages,
                true,
                anchor,
            ),
        )
        .await
        .map_err(safe_diagnostics::warn_map_world(
            "mooglemail_maintenance",
            "read_mail_prefix_timeout",
            world.as_str(),
            || proof::scan_timeout(world),
        ))??;
        if scan.anchor_found {
            self.observe_prefix(world, MailScanStream::ReadMail, MailScanOutcome::Complete, None);
            self.remember_scan(cookie, world, MailScanStream::ReadMail, scan.newest.clone(), false)
                .await;
            self.check_scan_deadline(deadline, world, MailPhase::ReadScan)?;
            let anchor_value = numeric_mail_scan_id(&anchor.mail_id).unwrap_or_default();
            return Ok(Some(
                scan.summaries
                    .into_iter()
                    .filter(|summary| {
                        numeric_mail_scan_id(&summary.external_mail_id)
                            .is_some_and(|value| value > anchor_value)
                    })
                    .collect(),
            ));
        }
        self.observe_prefix(world, MailScanStream::ReadMail, MailScanOutcome::Error, scan.issue);
        self.check_scan_deadline(deadline, world, MailPhase::ReadScan)?;
        Ok(None)
    }

    /// 完整枚举并推进水位；`shadow` 为锚点 MID 与同轮前缀行，只用于影子比较。
    async fn finish_read_full_scan(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        round: &MoogleMailReadRound,
        deadline: Instant,
        verification_reason: MailScanReason,
        shadow: Option<(&str, &[MoogleMailSummary])>,
    ) -> Result<Vec<MoogleMailSummary>, MoogleMailError> {
        let list = timeout_at(
            deadline,
            self.client.observe_incoming_list(cookie, round, self.verification_pages, true),
        )
        .await
        .map_err(|diagnostic_cause| {
            safe_diagnostics::warn_world(
                "mooglemail_maintenance",
                "read_inbox_list_timeout",
                &diagnostic_cause,
                world.as_str(),
            );
            self.observe_budget(world, MailPhase::ReadScan, MailBudget::Time);
            proof::scan_timeout(world)
        })??;
        self.check_scan_deadline(deadline, world, MailPhase::ReadScan)?;
        let (outcome, reason) = if list.complete {
            (MailScanOutcome::Complete, verification_reason)
        } else {
            (MailScanOutcome::PageLimit, MailScanReason::PageLimit)
        };
        self.observe_verification(world, MailScanStream::ReadMail, outcome, reason);
        if !list.complete {
            self.observe_budget(world, MailPhase::ReadScan, MailBudget::Pages);
            // 未完整即读满了全部页数上限；摘要条数单独记录，不冒充页数。
            tracing::warn!(
                world = world.as_str(),
                page_limit = self.verification_pages,
                summaries_observed = list.summaries.len(),
                "MoogleMail Read Mail 完整校验超过页数上限；仅告警并保留观察前缀"
            );
            // 超限仍保留已观察的最高 MID 作为下一轮前缀起点；它只缩短观察窗口，
            // 且每日校验时间已推进，不会每个维护轮都重扫整箱。旧于锚点的行不再重数。
            self.remember_scan(
                cookie,
                world,
                MailScanStream::ReadMail,
                read_watermark(&list.summaries),
                true,
            )
            .await;
            return Ok(list.summaries.clone());
        }
        self.remember_scan(
            cookie,
            world,
            MailScanStream::ReadMail,
            read_watermark(&list.summaries),
            true,
        )
        .await;
        if let Some((anchor_mail_id, prefix)) = shadow {
            let shadow = self.observe_shadow(
                world,
                MailScanStream::ReadMail,
                anchor_mail_id,
                list.summaries.iter().map(|summary| summary.external_mail_id.as_str()),
                prefix.iter().map(|summary| summary.external_mail_id.as_str()),
            );
            if !shadow.is_match() {
                tracing::warn!(
                    world = world.as_str(),
                    legacy_only = shadow.legacy_only,
                    candidate_only = shadow.candidate_only,
                    "MoogleMail Read Mail 水位前缀与完整枚举的新增 MID 集合不一致"
                );
            }
        }
        let summaries = list.summaries.clone();
        self.check_scan_deadline(deadline, world, MailPhase::ReadScan)?;
        Ok(summaries)
    }
}
