//! 发送前后共用的 Sent 分钟组扫描，始终受原页数、字节、截止点与读取屏障约束。

use std::{collections::HashSet, mem::size_of};

use auction_application::sent_baseline::SentBaselineReason;
use auction_time::Timestamp;
use tokio::time::Instant;

use super::{SentBoundary, SentBoundaryScan, SentOrder};
use crate::clients::mooglemail::{
    MoogleMailClient, MoogleMailCookie, MoogleMailError, MoogleMailErrorCategory,
    MoogleMailOperation, MoogleMailParser, MoogleMailSentSummary,
    client::{
        MoogleMailReadRound,
        reads::lists::{payload_bytes, validate_pages},
    },
};
use crate::safe_diagnostics;

impl MoogleMailClient {
    /// None 读取完整最新分钟组；Some 读取锚点及其完整分钟组，Empty 必须读到末页。
    pub(crate) async fn observe_sent_boundary(
        &self,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        maximum_pages: usize,
        boundary: Option<&SentBoundary>,
        deadline: Instant,
    ) -> Result<SentBoundaryScan, MoogleMailError> {
        let world = round.key.world;
        self.check_read_round(cookie, round).await?;
        validate_pages(maximum_pages, world, MoogleMailOperation::Sent)?;
        let mut result = SentBoundaryScan {
            summaries: Vec::new(),
            pages_scanned: 0,
            complete: false,
            bounded: false,
            issue: None,
            bytes: self.retain_list_bytes(0, world)?,
        };
        let mut order = SentOrder::default();
        let mut minute = boundary.and_then(SentBoundary::sent_at);
        for page in 0..maximum_pages {
            if Instant::now() >= deadline {
                return Err(MoogleMailError::transient(
                    MoogleMailOperation::Sent,
                    world,
                    MoogleMailErrorCategory::SentScanTimeout,
                ));
            }
            let target = self.sent_page(world, page)?;
            let document = self.get_in_round(&target, cookie, round).await?;
            // 各页独立解析，再校验跨页重复；位移不能被去重悄悄解释为连续前缀。
            let parsed = self
                .diagnose_parse(
                    &target,
                    &document,
                    MoogleMailParser.scan_sent_page(&document, world, page, &mut HashSet::new()),
                )
                .await?;
            if page == 0
                && let Some(first) = parsed.summaries.first()
            {
                minute = stop_minute(boundary, first.sent_at);
            }
            let previous_capacity = result.summaries.capacity();
            let payload = payload_bytes(&parsed.summaries);
            for summary in &parsed.summaries {
                let checked = order.observe(summary).and_then(|()| match boundary {
                    Some(boundary) => boundary.check_row(summary),
                    None => Ok(()),
                });
                if let Err(reason) = checked {
                    safe_diagnostics::warn_world(
                        "mooglemail_baseline",
                        "validate_page_order",
                        &reason,
                        world.as_str(),
                    );
                    // 分页重叠可补齐枚举；同页后续发现身份/时间前提失效时不能降级成可恢复问题。
                    if result.issue.is_none()
                        || result.issue == Some(SentBaselineReason::PageDiscontinuity)
                    {
                        result.issue = Some(reason);
                    }
                }
                if minute.is_some_and(|minute| summary.sent_at < minute) {
                    result.bounded = true;
                }
            }
            result.summaries.extend(parsed.summaries);
            result.bytes.merge(self.retain_list_bytes(
                payload
                    + (result.summaries.capacity() - previous_capacity)
                        * size_of::<MoogleMailSentSummary>(),
                world,
            )?);
            result.pages_scanned += 1;
            result.complete = !parsed.has_next_page;
            result.bounded |= result.complete;
            if result.bounded || result.issue.is_some() {
                break;
            }
        }
        self.check_read_round(cookie, round).await?;
        Ok(result)
    }
}

/// 扫描停止分钟。锚点邮件可能已从 Sent 消失、最新分钟组早于锚点分钟：取两者中较早的一个，
/// 保证最新分钟组跨页时也整组读完，发送前边界的最大 MID 不被低估。`Empty` 边界不设停止分钟，
/// 必须读到末页。
fn stop_minute(boundary: Option<&SentBoundary>, newest: Timestamp) -> Option<Timestamp> {
    match boundary {
        None => Some(newest),
        Some(boundary) => boundary.sent_at().map(|anchor| anchor.min(newest)),
    }
}

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;

    use super::stop_minute;
    use crate::clients::mooglemail::client::SentBoundary;

    #[test]
    fn stop_minute_never_skips_past_the_newest_minute_group() {
        let at = |minute| Timestamp::from_ymd_hms(2026, 11, 2, 4, minute, 0).expect("time");
        let anchor = SentBoundary::Mail {
            mail_id: "3125364".to_owned(),
            numeric_mid: 3125364,
            sent_at: at(25),
        };
        assert_eq!(stop_minute(None, at(34)), Some(at(34)));
        assert_eq!(stop_minute(Some(&anchor), at(34)), Some(at(25)));
        // 锚点已消失：当前最新分钟组早于锚点，仍须读完该组。
        assert_eq!(stop_minute(Some(&anchor), at(10)), Some(at(10)));
        assert_eq!(stop_minute(Some(&SentBoundary::Empty), at(34)), None);
    }
}
