//! Sent 列表摘要的有界扫描与单封实收状态读取；观测本身不证明投递成功。

use auction_application::external_metrics::{MailBudget, MailPhase};
use auction_application::mail::{
    MailScanAnchor, MailScanMode, MailScanOutcome, MailScanReason, MailScanStream,
};
use auction_time::Timestamp;
use tokio::time::{Instant, timeout_at};

use super::super::scan::{MaintenanceScanPlan, sent_watermark};
use super::super::{MoogleMailSender, proof};
use crate::clients::mooglemail::client::MoogleMailReadRound;
use crate::clients::mooglemail::{
    MoogleMailCookie, MoogleMailError, MoogleMailWorld,
    parser::{MoogleMailSentReceipt, MoogleMailSentSummary},
};
use crate::safe_diagnostics;

/// 一次 Sent 维护扫描的摘要与覆盖范围；前缀不能据此证明更旧条目缺席。
#[derive(Clone, Debug)]
pub struct ScannedSentSummaries {
    pub summaries: Vec<MoogleMailSentListEntry>,
    /// `None` 表示完整列表；`Some(at)` 表示所有 `sent_at >= at` 的条目已覆盖。
    pub covered_from: Option<Timestamp>,
    pub complete: bool,
    pub page_observation: Option<auction_application::mail::MailScanPageObservation>,
}

/// Sent 列表摘要；`collected` 只有读取详情后才可知。
#[derive(Clone, PartialEq, Eq)]
pub struct MoogleMailSentListEntry {
    pub external_mail_id: String,
    pub recipient: String,
    pub subject: String,
    pub sent_at: Timestamp,
}

auction_domain::redacted_debug!(MoogleMailSentListEntry {
    external_mail_id,
    "recipient" => "[REDACTED]",
    "subject" => "[REDACTED]",
    sent_at,
});

/// 单封 Sent 邮件的当前待领取状态。
#[derive(Clone, PartialEq, Eq)]
pub struct MoogleMailSentObservation {
    pub external_mail_id: String,
    /// 详情页完整收件人；列表投影不能作为最终身份。
    pub recipient: String,
    pub subject: String,
    pub remaining_credits: i64,
    pub cod_pending: i64,
    pub remaining_equipment_ids: Vec<String>,
    pub collected: bool,
    /// 详情正文的规范摘要；通知类恢复证明据此逐字比对，正文本身不返回。
    pub body_digest: [u8; 32],
    /// 正文末尾的服务端回执块（寄售领取判定逐项核对）；`body_digest` 仍是整页正文摘要。
    pub receipt: MoogleMailSentReceipt,
    /// 正文是否含系统退回附言。
    pub returned_notice: bool,
}

auction_domain::redacted_debug!(MoogleMailSentObservation {
    external_mail_id,
    "recipient" => "[REDACTED]",
    "subject" => "[REDACTED]",
    remaining_credits,
    cod_pending,
    remaining_equipment_ids,
    collected,
    body_digest,
    returned_notice,
    ..
});

impl MoogleMailSender {
    /// 有界扫描 Sent 列表，只返回摘要；逐封详情由调用方按需探查。
    ///
    /// 常规轮按持久水位读前缀，每日完整校验；前缀缺失、锚点消失或超限回退完整扫描。
    /// 前缀与水位都不是发送证明，旧候选缺席也不会被当作未发送。
    pub async fn scan_sent_summaries(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
    ) -> Result<ScannedSentSummaries, MoogleMailError> {
        let deadline = Instant::now()
            .checked_add(self.verification_budget)
            .ok_or_else(|| proof::scan_timeout(world))?;
        // 维护扫描允许复用共享读取轮次，不强制新的请求屏障。
        let round = self.client.read_round(cookie, world, false)?;
        let scan_plan = self.plan_maintenance_scan(cookie, world, MailScanStream::Sent).await;
        let MaintenanceScanPlan { plan, shadow_anchor } = &scan_plan;
        let mut prefix = None;
        if plan.mode == MailScanMode::Incremental
            && let Some(anchor) = plan.after.as_ref()
            && let Some(scanned) =
                self.try_incremental_sent_prefix(cookie, world, &round, anchor, deadline).await?
        {
            return Ok(scanned);
        }
        if plan.mode == MailScanMode::Full
            && let Some(anchor) = shadow_anchor.as_ref()
        {
            // 完整校验轮同时观察前缀，供影子比较；失败只丢弃样本，不改变完整结果。
            let shadow_deadline = self.shadow_deadline(deadline);
            if let Ok(Ok(scan)) = timeout_at(
                shadow_deadline,
                self.client.observe_sent_prefix_strict(
                    cookie,
                    &round,
                    self.verification_pages,
                    anchor,
                ),
            )
            .await
                && scan.bounded
            {
                prefix = Some(scan);
            }
        }
        let verification_reason = scan_plan.verification_reason();
        let shadow = shadow_anchor
            .as_ref()
            .map(|anchor| anchor.mail_id.as_str())
            .zip(prefix.as_ref().map(|prefix| prefix.summaries.as_slice()));
        self.finish_sent_full_scan(cookie, world, &round, deadline, verification_reason, shadow)
            .await
    }

    /// 从水位锚点读严格前缀；`None` 表示本轮须回退完整扫描，回退原因已记入指标。
    async fn try_incremental_sent_prefix(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        round: &MoogleMailReadRound,
        anchor: &MailScanAnchor,
        deadline: Instant,
    ) -> Result<Option<ScannedSentSummaries>, MoogleMailError> {
        match timeout_at(
            deadline,
            self.client.observe_sent_prefix_strict(cookie, round, self.verification_pages, anchor),
        )
        .await
        {
            Ok(Ok(scan))
                if scan.bounded
                    && scan.anchor_sent_at.is_some()
                    && scan.anchor_sent_at == anchor.observed_at =>
            {
                // 超时轮次不交付结果，也就不能推进水位；推进之后不再因超时丢弃本轮。
                self.check_scan_deadline(deadline, world, MailPhase::SentScan)?;
                self.observe_prefix(world, MailScanStream::Sent, MailScanOutcome::Complete, None);
                self.remember_scan(
                    cookie,
                    world,
                    MailScanStream::Sent,
                    sent_watermark(&scan.summaries),
                    false,
                )
                .await;
                return Ok(Some(ScannedSentSummaries {
                    summaries: sent_entries(&scan.summaries),
                    covered_from: anchor.observed_at,
                    complete: true,
                    page_observation: None,
                }));
            }
            Ok(Ok(_)) => {
                self.observe_prefix(
                    world,
                    MailScanStream::Sent,
                    MailScanOutcome::Error,
                    Some(MailScanReason::PageLimit),
                );
            }
            Ok(Err(failure)) => {
                self.observe_budget_error(world, MailPhase::SentScan, &failure.error);
                // 记录严格前缀的真实回退原因；只有读取类失败才计为 read_unavailable。
                self.observe_prefix(
                    world,
                    MailScanStream::Sent,
                    MailScanOutcome::Error,
                    Some(failure.reason),
                );
            }
            Err(tokio::time::error::Elapsed { .. }) => {
                self.observe_prefix(
                    world,
                    MailScanStream::Sent,
                    MailScanOutcome::Error,
                    Some(MailScanReason::ReadUnavailable),
                );
            }
        }
        self.check_scan_deadline(deadline, world, MailPhase::SentScan)?;
        Ok(None)
    }

    /// 完整枚举并推进水位；`shadow` 为锚点 MID 与同轮前缀行，只用于影子比较。
    async fn finish_sent_full_scan(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        round: &MoogleMailReadRound,
        deadline: Instant,
        verification_reason: MailScanReason,
        shadow: Option<(&str, &[MoogleMailSentSummary])>,
    ) -> Result<ScannedSentSummaries, MoogleMailError> {
        let list = timeout_at(
            deadline,
            self.client.observe_sent_list(cookie, round, self.verification_pages),
        )
        .await
        .map_err(|diagnostic_cause| {
            safe_diagnostics::warn_world(
                "mooglemail_maintenance",
                "read_sent_list_timeout",
                &diagnostic_cause,
                world.as_str(),
            );
            self.observe_budget(world, MailPhase::SentScan, MailBudget::Time);
            proof::scan_timeout(world)
        })??;
        self.check_scan_deadline(deadline, world, MailPhase::SentScan)?;
        if !list.complete {
            self.observe_budget(world, MailPhase::SentScan, MailBudget::Pages);
            self.observe_verification(
                world,
                MailScanStream::Sent,
                MailScanOutcome::PageLimit,
                MailScanReason::PageLimit,
            );
            // 页数受限只推进可见水位，保留完整校验待重试。
            self.remember_scan(
                cookie,
                world,
                MailScanStream::Sent,
                sent_watermark(&list.summaries),
                false,
            )
            .await;
            return Ok(ScannedSentSummaries {
                summaries: sent_entries(&list.summaries),
                covered_from: None,
                complete: false,
                page_observation: self.sent_page_observation(
                    cookie,
                    world,
                    list.pages_scanned,
                    self.verification_pages,
                ),
            });
        }
        let summaries = sent_entries(&list.summaries);
        self.check_scan_deadline(deadline, world, MailPhase::SentScan)?;
        self.observe_verification(
            world,
            MailScanStream::Sent,
            MailScanOutcome::Complete,
            verification_reason,
        );
        self.remember_scan(
            cookie,
            world,
            MailScanStream::Sent,
            sent_watermark(&list.summaries),
            true,
        )
        .await;
        if let Some((anchor_mail_id, prefix)) = shadow {
            let shadow = self.observe_shadow(
                world,
                MailScanStream::Sent,
                anchor_mail_id,
                list.summaries.iter().map(|summary| summary.external_mail_id.as_str()),
                prefix.iter().map(|summary| summary.external_mail_id.as_str()),
            );
            if !shadow.is_match() {
                tracing::warn!(
                    world = world.as_str(),
                    legacy_only = shadow.legacy_only,
                    candidate_only = shadow.candidate_only,
                    "MoogleMail Sent 水位前缀与完整枚举的新增 MID 集合不一致"
                );
            }
        }
        Ok(ScannedSentSummaries {
            summaries,
            covered_from: None,
            complete: true,
            page_observation: self.sent_page_observation(
                cookie,
                world,
                list.pages_scanned,
                self.verification_pages,
            ),
        })
    }

    /// 只读枚举 `floor`（分钟精度）及之后的全部 Sent 摘要，供寄售派发复核。
    ///
    /// 与 `scan_sent_summaries` 的区别：不读取也不推进扫描水位、检查点与每日完整校验时间，
    /// 因此不受发信与巡检推进水位的影响，也不改变巡检下一轮的覆盖范围。结果的
    /// `covered_from` 恒为 `floor`；`complete` 为假表示页数上限内没有读到 `floor` 之前。
    pub(crate) async fn read_sent_since(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        floor: Timestamp,
    ) -> Result<ScannedSentSummaries, MoogleMailError> {
        let deadline = Instant::now()
            .checked_add(self.verification_budget)
            .ok_or_else(|| proof::scan_timeout(world))?;
        let round = self.client.read_round(cookie, world, false)?;
        let scan = timeout_at(
            deadline,
            self.client.observe_sent_since(cookie, &round, self.verification_pages, floor),
        )
        .await
        .map_err(safe_diagnostics::warn_map_world(
            "mooglemail_maintenance",
            "read_sent_since_timeout",
            world.as_str(),
            || proof::scan_timeout(world),
        ))??;
        proof::check_deadline(deadline, world)?;
        Ok(ScannedSentSummaries {
            summaries: sent_entries(&scan.summaries),
            covered_from: Some(floor),
            complete: scan.bounded,
            page_observation: None,
        })
    }

    fn sent_page_observation(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        pages_scanned: usize,
        page_limit: usize,
    ) -> Option<auction_application::mail::MailScanPageObservation> {
        let persisted = cookie.persisted_credential()?;
        let pages_scanned = u32::try_from(pages_scanned).ok()?;
        let page_limit = u32::try_from(page_limit).ok()?;
        ((1..=page_limit).contains(&pages_scanned) && page_limit <= 1_000).then(|| {
            auction_application::mail::MailScanPageObservation {
                credential_id: persisted.id,
                credential_version: persisted.version,
                world_id: world.as_str().to_owned(),
                endpoint_scope: self.client.endpoint_scope().to_owned(),
                pages_scanned,
                page_limit,
                observed_at: Timestamp::now(),
            }
        })
    }

    /// 读取单封 Sent 的实收状态；读取失败由调用方保留上一轮证据。
    pub async fn inspect_sent(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        summary: &MoogleMailSentListEntry,
        _observed_at: Timestamp,
    ) -> Result<MoogleMailSentObservation, MoogleMailError> {
        let deadline = Instant::now()
            .checked_add(self.verification_budget)
            .ok_or_else(|| proof::scan_timeout(world))?;
        let result = timeout_at(deadline, async {
            let round = self.client.read_round(cookie, world, false)?;
            let detail = self.client.sent_detail(world, &summary.external_mail_id)?;
            let document = self.client.get_in_round(&detail, cookie, &round).await?;
            let parser_summary = MoogleMailSentSummary {
                external_mail_id: summary.external_mail_id.clone(),
                world,
                recipient: summary.recipient.clone(),
                subject: summary.subject.clone(),
                sent_at: summary.sent_at,
            };
            let proof = self
                .client
                .diagnose_parse(
                    &detail,
                    &document,
                    self.parser.parse_sent_content_proof(&document, &parser_summary),
                )
                .await?;
            let collected = proof.remaining_credits == 0
                && proof.cod_pending == 0
                && proof.remaining_equipment_ids.is_empty();
            self.client.check_read_round(cookie, &round).await?;
            Ok(MoogleMailSentObservation {
                external_mail_id: proof.external_mail_id,
                recipient: proof.recipient,
                subject: proof.subject,
                remaining_credits: proof.remaining_credits,
                cod_pending: proof.cod_pending,
                remaining_equipment_ids: proof.remaining_equipment_ids,
                collected,
                body_digest: proof.body_digest,
                receipt: proof.receipt,
                returned_notice: proof.returned_notice,
            })
        })
        .await
        .map_err(safe_diagnostics::warn_map_world(
            "mooglemail_maintenance",
            "read_sent_state_timeout",
            world.as_str(),
            || proof::scan_timeout(world),
        ))?;
        proof::check_deadline(deadline, world)?;
        result
    }
}

fn sent_entries(
    summaries: &[crate::clients::mooglemail::parser::MoogleMailSentSummary],
) -> Vec<MoogleMailSentListEntry> {
    summaries
        .iter()
        .map(|summary| MoogleMailSentListEntry {
            external_mail_id: summary.external_mail_id.clone(),
            recipient: summary.recipient.clone(),
            subject: summary.subject.clone(),
            sent_at: summary.sent_at,
        })
        .collect()
}
