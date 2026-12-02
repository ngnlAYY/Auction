//! Sent 列表的完整扫描、增量前缀与严格前缀；前缀按分钟降序与唯一锚点校验。

use std::sync::Arc;
use std::{collections::HashSet, mem::size_of};

use auction_application::core::diagnostics::{DiagnosticContext, diagnostic_world};
use auction_application::mail::{MailScanAnchor, MailScanReason};
use auction_time::Timestamp;

use super::super::MoogleMailReadRound;
use super::super::scope::read_unavailable;
use super::{ListBytes, MoogleMailSentList, MoogleMailSentPrefix, validate_pages};
use crate::clients::mooglemail::client::MoogleMailClient;
use crate::clients::mooglemail::parser::{MoogleMailParser, MoogleMailSentSummary};
use crate::clients::mooglemail::{
    MoogleMailCookie, MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation,
    MoogleMailWorld,
};
use crate::safe_diagnostics;

/// Sent 前缀的严格顺序状态：分钟降序，同分钟 MID 可任意排列；锚点必须唯一且时间一致。
struct SentPrefixState {
    anchor_mail_id: String,
    anchor_at: Timestamp,
    seen: HashSet<String>,
    previous_at: Option<Timestamp>,
    anchor_found: bool,
    older_seen: bool,
    anchor_sent_at: Option<Timestamp>,
}

impl SentPrefixState {
    fn new(anchor: &MailScanAnchor) -> Result<Self, MailScanReason> {
        let anchor_at = anchor.observed_at.ok_or(MailScanReason::InvalidMid)?;
        Ok(Self {
            anchor_mail_id: anchor.mail_id.clone(),
            anchor_at,
            seen: HashSet::new(),
            previous_at: None,
            anchor_found: false,
            older_seen: false,
            anchor_sent_at: None,
        })
    }

    fn observe(&mut self, mail_id: &str, sent_at: Timestamp) -> Result<(), MailScanReason> {
        if sent_at.timestamp_nanos_opt().is_none() {
            return Err(MailScanReason::InvalidMid);
        }
        if !self.seen.insert(mail_id.to_owned()) {
            return Err(MailScanReason::PageDiscontinuity);
        }
        if self.previous_at.is_some_and(|previous| sent_at > previous) {
            return Err(MailScanReason::OrderViolation);
        }
        self.previous_at = Some(sent_at);
        if self.anchor_found {
            if sent_at < self.anchor_at {
                self.older_seen = true;
            }
            return Ok(());
        }
        if mail_id == self.anchor_mail_id {
            if sent_at != self.anchor_at {
                return Err(MailScanReason::AnchorChanged);
            }
            self.anchor_found = true;
            self.anchor_sent_at = Some(sent_at);
            return Ok(());
        }
        // 锚点之前只允许同一分钟的更小/更大 MID；遇到更旧分钟即证明锚点缺失。
        if sent_at < self.anchor_at {
            return Err(MailScanReason::AnchorMissing);
        }
        Ok(())
    }

    /// 扫描结束后的结论。先判页数上限：上限内既没读到锚点之后的更早分钟、也没到真实末页时，
    /// 锚点是否缺失无从判定；只有读到末页仍未见锚点才是 `AnchorMissing`。
    fn finish(&self, page_limit_reached: bool) -> Result<(), MailScanReason> {
        if page_limit_reached && !self.older_seen {
            return Err(MailScanReason::PageLimit);
        }
        if !self.anchor_found {
            return Err(MailScanReason::AnchorMissing);
        }
        Ok(())
    }
}

fn strict_prefix_error(world: MoogleMailWorld, reason: MailScanReason) -> MoogleMailError {
    let category = if reason == MailScanReason::PageLimit {
        MoogleMailErrorCategory::SentScanPageLimit
    } else {
        MoogleMailErrorCategory::ProtocolDrift
    };
    tracing::warn!(
        world = world.as_str(),
        reason = reason.label(),
        "MoogleMail Sent 严格前缀异常，回退完整扫描"
    );
    MoogleMailError::new(MoogleMailOperation::Sent, world, category, false)
}

/// 严格前缀失败：`reason` 是维护指标记录的闭集原因，`error` 保留原分类供预算指标使用。
/// 任何失败都只让调用方回退完整扫描，不构成发送或缺席证明。
pub(crate) struct SentPrefixFailure {
    pub(crate) reason: MailScanReason,
    pub(crate) error: MoogleMailError,
}

impl SentPrefixFailure {
    /// 前缀前提失效（锚点缺失或变化、顺序或分页异常、超限）：记录真实原因。
    fn premise(world: MoogleMailWorld, reason: MailScanReason) -> Self {
        Self { reason, error: strict_prefix_error(world, reason) }
    }
}

/// 读取、解析、字节预算或读取屏障失败：本轮不能给出前缀结论。
impl From<MoogleMailError> for SentPrefixFailure {
    fn from(error: MoogleMailError) -> Self {
        Self { reason: MailScanReason::ReadUnavailable, error }
    }
}

impl MoogleMailClient {
    /// 同一轮次完整 Sent 摘要只解析一次；履约逐 MID 读取不重复扫描全网列表。
    pub(crate) async fn observe_sent_list(
        &self,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        maximum_pages: usize,
    ) -> Result<Arc<MoogleMailSentList>, MoogleMailError> {
        let world = round.key.world;
        self.check_read_round(cookie, round).await?;
        validate_pages(maximum_pages, world, MoogleMailOperation::Sent)?;
        let cell = {
            let mut cells = round.epoch.lists.sent.lock().map_err(|diagnostic_cause| {
                safe_diagnostics::warn(
                    "mooglemail_read",
                    "lock_sent_cache",
                    safe_diagnostics::project(&diagnostic_cause),
                    DiagnosticContext {
                        world: diagnostic_world(world.as_str()),
                        ..Default::default()
                    },
                );
                read_unavailable(world)
            })?;
            if cells.len() >= 8 && !cells.contains_key(&maximum_pages) {
                return Err(read_unavailable(world));
            }
            Arc::clone(cells.entry(maximum_pages).or_default())
        };
        let list = cell
            .get_or_try_init(|| async {
                let mut summaries = Vec::new();
                let mut seen = HashSet::new();
                let mut pages_scanned = 0;
                let mut complete = false;
                let mut bytes = ListBytes::default();
                for page in 0..maximum_pages {
                    let target = self.sent_page(world, page)?;
                    let document = self.get_in_round(&target, cookie, round).await?;
                    let parsed = self
                        .diagnose_parse(
                            &target,
                            &document,
                            MoogleMailParser.scan_sent_page(&document, world, page, &mut seen),
                        )
                        .await?;
                    let previous_capacity = summaries.capacity();
                    let payload_bytes = parsed
                        .summaries
                        .iter()
                        .map(|summary| {
                            summary.external_mail_id.capacity()
                                + summary.recipient.capacity()
                                + summary.subject.capacity()
                        })
                        .sum::<usize>();
                    summaries.extend(parsed.summaries);
                    // 逐页计费，不能先积累整箱摘要后才检查内存上限。
                    bytes.reserve(
                        self,
                        payload_bytes
                            + (summaries.capacity() - previous_capacity)
                                * size_of::<MoogleMailSentSummary>(),
                        world,
                    )?;
                    pages_scanned += 1;
                    if !parsed.has_next_page {
                        complete = true;
                        break;
                    }
                }
                self.check_read_round(cookie, round).await?;
                Ok::<_, MoogleMailError>(Arc::new(MoogleMailSentList {
                    summaries,
                    pages_scanned,
                    complete,
                    _bytes: bytes,
                }))
            })
            .await?;
        self.check_read_round(cookie, round).await?;
        Ok(Arc::clone(list))
    }

    /// 从最新页向下扫描，直到越过基线边界或末页。
    ///
    /// 列表按 `sent_at` 降序（实测连续 60 行不递增）；任一基线邮件 R 在捕获基线时已存在，
    /// 之后创建的邮件必然排在 R 之前，因此读到第一行比 R 更旧时即可停止。同分钟并列的行
    /// 全部读完才停止，避免并列顺序丢失新邮件。结果不写入轮次缓存，仍受页数、字节与
    /// 读取屏障约束。
    pub(crate) async fn observe_sent_prefix(
        &self,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        maximum_pages: usize,
        baseline: &HashSet<String>,
    ) -> Result<Arc<MoogleMailSentPrefix>, MoogleMailError> {
        let world = round.key.world;
        self.check_read_round(cookie, round).await?;
        validate_pages(maximum_pages, world, MoogleMailOperation::Sent)?;
        let mut summaries = Vec::new();
        let mut seen = HashSet::new();
        let mut bytes = ListBytes::default();
        let mut boundary = None;
        let mut anchor_sent_at = None;
        let mut bounded = false;
        for page in 0..maximum_pages {
            let target = self.sent_page(world, page)?;
            let document = self.get_in_round(&target, cookie, round).await?;
            let parsed = self
                .diagnose_parse(
                    &target,
                    &document,
                    MoogleMailParser.scan_sent_page(&document, world, page, &mut seen),
                )
                .await?;
            let previous_capacity = summaries.capacity();
            let payload_bytes = parsed
                .summaries
                .iter()
                .map(|summary| {
                    summary.external_mail_id.capacity()
                        + summary.recipient.capacity()
                        + summary.subject.capacity()
                })
                .sum::<usize>();
            let mut stopped = false;
            for summary in parsed.summaries {
                if boundary.is_some_and(|stop_at| summary.sent_at < stop_at) {
                    stopped = true;
                    break;
                }
                if boundary.is_none() && baseline.contains(&summary.external_mail_id) {
                    boundary = Some(summary.sent_at);
                    anchor_sent_at = Some(summary.sent_at);
                }
                summaries.push(summary);
            }
            bytes.reserve(
                self,
                payload_bytes
                    + (summaries.capacity() - previous_capacity)
                        * size_of::<MoogleMailSentSummary>(),
                world,
            )?;
            if stopped {
                bounded = true;
                break;
            }
            if !parsed.has_next_page {
                bounded = true;
                break;
            }
        }
        self.check_read_round(cookie, round).await?;
        Ok(Arc::new(MoogleMailSentPrefix { summaries, bounded, anchor_sent_at, _bytes: bytes }))
    }

    /// 维护专用严格前缀：校验锚点、整页/跨页时间与 MID 连续；任何异常都携带闭集原因返回，
    /// 由调用方记录并回退完整扫描。
    ///
    /// 每页使用独立去重集：页内重复仍按协议漂移失败，跨页重复交给前缀状态机判定为
    /// `PageDiscontinuity`，与 Inbox/Read Mail 前缀口径一致。
    pub(crate) async fn observe_sent_prefix_strict(
        &self,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        maximum_pages: usize,
        anchor: &MailScanAnchor,
    ) -> Result<Arc<MoogleMailSentPrefix>, SentPrefixFailure> {
        let world = round.key.world;
        self.check_read_round(cookie, round).await?;
        validate_pages(maximum_pages, world, MoogleMailOperation::Sent)?;
        if !anchor.validate() || anchor.observed_at.is_none() {
            return Err(SentPrefixFailure::premise(world, MailScanReason::InvalidCheckpoint));
        }
        let mut scan = SentPrefixState::new(anchor)
            .map_err(|reason| SentPrefixFailure::premise(world, reason))?;
        let mut summaries = Vec::new();
        let mut bytes = ListBytes::default();
        let mut page_limit_reached = false;
        for page in 0..maximum_pages {
            let target = self.sent_page(world, page)?;
            let document = self.get_in_round(&target, cookie, round).await?;
            let mut page_seen = HashSet::new();
            let parsed = self
                .diagnose_parse(
                    &target,
                    &document,
                    MoogleMailParser.scan_sent_page_strict(&document, world, page, &mut page_seen),
                )
                .await?;
            let previous_capacity = summaries.capacity();
            let payload_bytes = parsed
                .summaries
                .iter()
                .map(|summary| {
                    summary.external_mail_id.capacity()
                        + summary.recipient.capacity()
                        + summary.subject.capacity()
                })
                .sum::<usize>();
            for summary in parsed.summaries {
                scan.observe(&summary.external_mail_id, summary.sent_at)
                    .map_err(|reason| SentPrefixFailure::premise(world, reason))?;
                // 锚点后只保留同分钟行；更旧行仍用于顺序校验但不进入覆盖结果。
                if !scan.anchor_found || summary.sent_at >= scan.anchor_at {
                    summaries.push(summary);
                }
            }
            bytes.reserve(
                self,
                payload_bytes
                    + (summaries.capacity() - previous_capacity)
                        * size_of::<MoogleMailSentSummary>(),
                world,
            )?;
            if scan.anchor_found {
                // 锚点后同分钟的行可能跨页；必须继续到看到严格更早分钟或真实末页。
                if scan.older_seen || !parsed.has_next_page {
                    break;
                }
            } else if !parsed.has_next_page {
                break;
            }
            if page + 1 == maximum_pages {
                page_limit_reached = true;
            }
        }
        scan.finish(page_limit_reached)
            .map_err(|reason| SentPrefixFailure::premise(world, reason))?;
        self.check_read_round(cookie, round).await?;
        Ok(Arc::new(MoogleMailSentPrefix {
            summaries,
            bounded: true,
            anchor_sent_at: scan.anchor_sent_at,
            _bytes: bytes,
        }))
    }
}

#[cfg(test)]
mod sent_prefix_tests {
    use std::time::Duration;

    use auction_application::mail::{MailScanAnchor, MailScanReason};
    use auction_test_support::mooglemail::MailDouble;
    use auction_time::Timestamp;

    use super::{SentPrefixFailure, SentPrefixState};
    use crate::clients::mooglemail::{
        MoogleMailClient, MoogleMailClientConfig, MoogleMailCookie, MoogleMailError,
        MoogleMailErrorCategory, MoogleMailOperation, MoogleMailWorld,
    };

    #[test]
    fn same_minute_lower_mid_is_allowed_but_time_reversal_is_not() {
        let at = Timestamp::from_ymd_hms(2026, 11, 7, 6, 10, 0).expect("time");
        let mut state = SentPrefixState::new(&MailScanAnchor {
            mail_id: "100".to_owned(),
            observed_at: Some(at),
        })
        .expect("anchor time");
        assert!(state.observe("99", at).is_ok(), "同分钟更小 MID 可以出现在锚点前");
        assert!(state.observe("100", at).is_ok());
        assert!(state.observe("98", at - auction_time::Duration::minutes(10)).is_ok());
        assert!(state.older_seen);
        assert!(state.observe("101", at).is_err(), "时间上升必须回退");
    }

    #[test]
    fn older_minute_before_anchor_is_anchor_missing() {
        let at = Timestamp::from_ymd_hms(2026, 11, 7, 6, 10, 0).expect("time");
        let mut state = SentPrefixState::new(&MailScanAnchor {
            mail_id: "100".to_owned(),
            observed_at: Some(at),
        })
        .expect("anchor time");
        assert!(state.observe("99", at - auction_time::Duration::minutes(10)).is_err());
    }

    fn anchor(mail_id: &str, at: auction_time::Timestamp) -> MailScanAnchor {
        MailScanAnchor { mail_id: mail_id.to_owned(), observed_at: Some(at) }
    }

    #[test]
    fn cross_page_duplicate_and_anchor_time_change_keep_their_reasons() {
        let at = Timestamp::from_ymd_hms(2026, 11, 7, 6, 10, 0).expect("time");
        let mut state = SentPrefixState::new(&anchor("100", at)).expect("anchor time");
        assert!(state.observe("101", at).is_ok());
        assert_eq!(state.observe("101", at), Err(MailScanReason::PageDiscontinuity));

        let mut state = SentPrefixState::new(&anchor("100", at)).expect("anchor time");
        assert_eq!(
            state.observe("100", at - auction_time::Duration::minutes(1)),
            Err(MailScanReason::AnchorChanged)
        );
    }

    #[test]
    fn page_limit_is_decided_before_anchor_missing() {
        let at = Timestamp::from_ymd_hms(2026, 11, 7, 6, 10, 0).expect("time");
        let state = SentPrefixState::new(&anchor("100", at)).expect("anchor time");
        // 上限内没读到锚点：缺失与否无从判定，记为超限；读到真实末页才是锚点缺失。
        assert_eq!(state.finish(true), Err(MailScanReason::PageLimit));
        assert_eq!(state.finish(false), Err(MailScanReason::AnchorMissing));

        let mut state = SentPrefixState::new(&anchor("100", at)).expect("anchor time");
        assert!(state.observe("100", at).is_ok());
        assert_eq!(state.finish(true), Err(MailScanReason::PageLimit));
        assert_eq!(state.finish(false), Ok(()));
        assert!(state.observe("99", at - auction_time::Duration::minutes(1)).is_ok());
        assert_eq!(state.finish(true), Ok(()));
    }

    #[test]
    fn read_failures_are_reported_as_read_unavailable() {
        let error = MoogleMailError::new(
            MoogleMailOperation::Sent,
            MoogleMailWorld::Main,
            MoogleMailErrorCategory::RemoteTemporary,
            true,
        );
        let failure = SentPrefixFailure::from(error);
        assert_eq!(failure.reason, MailScanReason::ReadUnavailable);
        assert_eq!(failure.error.category, MoogleMailErrorCategory::RemoteTemporary);

        let failure = SentPrefixFailure::premise(MoogleMailWorld::Main, MailScanReason::PageLimit);
        assert_eq!(failure.error.category, MoogleMailErrorCategory::SentScanPageLimit);
        let failure =
            SentPrefixFailure::premise(MoogleMailWorld::Main, MailScanReason::AnchorMissing);
        assert_eq!(failure.error.category, MoogleMailErrorCategory::ProtocolDrift);
    }

    /// 替身 main 世界 Sent 第 0 页带有指向未采集页的 Next 链接：页数上限 1 即复现超限。
    #[tokio::test]
    async fn strict_prefix_reports_page_limit_or_missing_anchor_against_the_double() {
        let server = MailDouble::start().await.expect("loopback server");
        let client = MoogleMailClient::with_config(MoogleMailClientConfig {
            endpoint: server.endpoint(),
            maximum_response_bytes: 8 * 1024 * 1024,
            minimum_request_interval: Duration::from_millis(1),
            request_timeout: Duration::from_secs(5),
        })
        .expect("loopback client");
        let cookie = MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
            .expect("fixture cookie");
        // 比所有采集行都旧的锚点：第 0 页全部是锚点之前的新邮件。
        let old = Timestamp::from_ymd_hms(2020, 1, 1, 0, 0, 0).expect("time");
        let anchor = anchor("1", old);

        let round = client.read_round(&cookie, MoogleMailWorld::Main, true).expect("read round");
        let failure = client
            .observe_sent_prefix_strict(&cookie, &round, 1, &anchor)
            .await
            .err()
            .expect("上限内未见锚点");
        assert_eq!(failure.reason, MailScanReason::PageLimit);
        assert_eq!(failure.error.category, MoogleMailErrorCategory::SentScanPageLimit);

        // 采集页按真实末页回放后，读到末页仍未见锚点才是锚点缺失。
        server.set_captured_pages_complete(true);
        let round = client.read_round(&cookie, MoogleMailWorld::Main, true).expect("read round");
        let failure = client
            .observe_sent_prefix_strict(&cookie, &round, 1, &anchor)
            .await
            .err()
            .expect("末页仍未见锚点");
        assert_eq!(failure.reason, MailScanReason::AnchorMissing);
    }
}
