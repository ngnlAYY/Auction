//! 前缀分页扫描与水位推进。

use std::collections::HashSet;

use auction_time::Timestamp;

use super::observe::numeric_mail_scan_id;
use super::plan::{MailScanAnchor, MailScanReason, MailScanWatermark};

/// 单行观测的推进结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailPrefixPage {
    /// 尚未跨越锚点所在分钟，需要继续读取后续行与下一页。
    Continue,
    /// 已在锚点之后见到严格更早的分钟；本页剩余行仍会校验，随后可停止翻页。
    Done,
}

/// 前缀扫描的最终结论；`Complete` 只表示“更新的 MID 已全部枚举”。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailPrefixOutcome {
    /// 到达锚点；`newest` 是本轮观察到的最新 MID，没有新行时为 `None`（保持原水位）。
    Complete { newest: Option<MailScanWatermark> },
    /// 前缀不连续或超限；调用方必须完整扫描。
    Fallback(MailScanReason),
}

/// 有界前缀扫描状态机。
///
/// 列表按时间降序返回；任何时间上升、重复 MID 或未遇锚点就跨过边界都终止为回退。
/// 锚点行本身必须存在且时间一致；否则不能证明“所有更新的邮件都在本前缀中”。
#[derive(Debug)]
pub struct MailPrefixScan {
    pub(super) anchor: MailScanAnchor,
    pub(super) anchor_value: u128,
    pub(super) anchor_observed_at: Option<Timestamp>,
    pub(super) older_seen: bool,
    pub(super) previous_at: Option<Timestamp>,
    pub(super) seen: HashSet<String>,
    pub(super) newest: Option<MailScanWatermark>,
    pub(super) found_anchor: bool,
}

impl MailPrefixScan {
    /// 锚点无效时仍返回实例，`finish` 给出 `InvalidMid` 回退。
    pub fn new(anchor: MailScanAnchor) -> Self {
        let anchor_value = anchor.numeric().unwrap_or_default();
        Self {
            anchor,
            anchor_value,
            anchor_observed_at: None,
            older_seen: false,
            previous_at: None,
            seen: HashSet::new(),
            newest: None,
            found_anchor: false,
        }
    }

    /// 是否已读到锚点行；调用方据此在本页结束后停止翻页。
    pub fn anchor_found(&self) -> bool {
        self.found_anchor
    }

    /// 按列表顺序推进一行；错误只否定前缀连续性，不直接改写业务状态。
    pub fn observe(
        &mut self,
        mail_id: &str,
        observed_at: Timestamp,
    ) -> Result<MailPrefixPage, MailScanReason> {
        if !self.anchor.validate() || observed_at.timestamp_nanos_opt().is_none() {
            return Err(MailScanReason::InvalidMid);
        }
        let value = numeric_mail_scan_id(mail_id).ok_or(MailScanReason::InvalidMid)?;
        if !self.seen.insert(mail_id.to_owned()) {
            return Err(MailScanReason::PageDiscontinuity);
        }
        if let Some(previous) = self.previous_at
            && observed_at > previous
        {
            // 列表必须按时间降序；同分钟并列允许，上升意味着翻页位移。
            return Err(MailScanReason::OrderViolation);
        }
        self.previous_at = Some(observed_at);

        if self.found_anchor {
            // 锚点之后只允许更旧的 MID：同分钟并列时远端不保证 MID 顺序，更大的 MID 出现在
            // 锚点之后说明“更新的邮件都在锚点之前”不成立，不能给出完整前缀结论。
            if value > self.anchor_value {
                return Err(MailScanReason::PageDiscontinuity);
            }
            if self.anchor_observed_at.is_some_and(|anchor_at| observed_at < anchor_at) {
                self.older_seen = true;
                return Ok(MailPrefixPage::Done);
            }
            return Ok(MailPrefixPage::Continue);
        }
        if value > self.anchor_value {
            let observed = MailScanWatermark { mail_id: mail_id.to_owned(), observed_at };
            if self.newest.as_ref().is_none_or(|current| {
                numeric_mail_scan_id(&current.mail_id).is_none_or(|current| value > current)
            }) {
                self.newest = Some(observed);
            }
            return Ok(MailPrefixPage::Continue);
        }
        if value == self.anchor_value {
            if self.anchor.mail_id != mail_id {
                return Err(MailScanReason::InvalidMid);
            }
            if self.anchor.observed_at.is_some_and(|expected| expected != observed_at) {
                return Err(MailScanReason::AnchorChanged);
            }
            self.found_anchor = true;
            self.anchor_observed_at = Some(observed_at);
            // 同分钟可能跨页边界，必须见到严格更早分钟才返回 `Done`。
            return Ok(MailPrefixPage::Continue);
        }
        // 同分钟并列时远端不保证 MID 顺序：更小的 MID 可以排在锚点行之前，继续向后找锚点。
        if self.anchor.observed_at.is_some_and(|anchor_at| observed_at >= anchor_at) {
            return Ok(MailPrefixPage::Continue);
        }
        // 已经读到比锚点更旧的邮件却从未看到锚点行：前缀缺口不能猜测补齐。
        Err(MailScanReason::AnchorMissing)
    }

    /// 页数耗尽或列表结束时收尾；未找到锚点或页数上限内未跨过锚点分钟一律回退。
    pub fn finish(self, page_limit_reached: bool, list_complete: bool) -> MailPrefixOutcome {
        if !self.anchor.validate() {
            return MailPrefixOutcome::Fallback(MailScanReason::InvalidMid);
        }
        if page_limit_reached && (!self.found_anchor || !self.older_seen) {
            return MailPrefixOutcome::Fallback(MailScanReason::PageLimit);
        }
        if !self.found_anchor {
            return MailPrefixOutcome::Fallback(if list_complete {
                MailScanReason::AnchorMissing
            } else {
                MailScanReason::ReadUnavailable
            });
        }
        if !self.older_seen && !list_complete {
            return MailPrefixOutcome::Fallback(MailScanReason::ReadUnavailable);
        }
        MailPrefixOutcome::Complete { newest: self.newest }
    }
}

/// 水位只前进；不同轮次的较高 MID 才能替换旧值。
pub fn advance_mail_scan_watermark(
    previous: Option<&MailScanWatermark>,
    newest: &MailScanWatermark,
) -> MailScanWatermark {
    let Some(previous) = previous.filter(|previous| previous.validate()) else {
        return newest.clone();
    };
    if !newest.validate() {
        return previous.clone();
    }
    let (Some(previous_value), Some(newest_value)) =
        (numeric_mail_scan_id(&previous.mail_id), numeric_mail_scan_id(&newest.mail_id))
    else {
        return previous.clone();
    };
    if newest_value > previous_value { newest.clone() } else { previous.clone() }
}
