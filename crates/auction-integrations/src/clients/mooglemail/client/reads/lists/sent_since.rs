//! 按时间下界只读枚举 Sent 前缀：从最新页向旧页读到早于下界的行或真实末页，供寄售派发复核。
//!
//! 不依赖任何扫描水位或基线，也不写轮次缓存；只凭列表自身的分钟降序判定覆盖，
//! 顺序或分页异常一律失败，页数用尽时如实报告未覆盖（不变量 6）。

use std::collections::HashSet;

use auction_time::Timestamp;

use super::super::MoogleMailReadRound;
use super::{ListBytes, MoogleMailSentPrefix, payload_bytes, validate_pages};
use crate::clients::mooglemail::client::MoogleMailClient;
use crate::clients::mooglemail::parser::{MoogleMailParser, MoogleMailSentSummary};
use crate::clients::mooglemail::{
    MoogleMailCookie, MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation,
};

impl MoogleMailClient {
    /// 返回全部 `sent_at >= floor` 的 Sent 摘要；`bounded` 为真才表示这些行已枚举完
    /// （读到了早于 `floor` 的行或真实末页）。
    ///
    /// 列表按分钟降序：出现时间上升或跨页重复 MID 时无法证明没有漏行，按协议漂移失败，
    /// 由调用方按“无法确定”处理并稍后重读。
    pub(crate) async fn observe_sent_since(
        &self,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        maximum_pages: usize,
        floor: Timestamp,
    ) -> Result<MoogleMailSentPrefix, MoogleMailError> {
        let world = round.key.world;
        self.check_read_round(cookie, round).await?;
        validate_pages(maximum_pages, world, MoogleMailOperation::Sent)?;
        let mut summaries = Vec::new();
        let mut seen = HashSet::new();
        let mut bytes = ListBytes::default();
        let mut previous_at = None;
        let mut bounded = false;
        for page in 0..maximum_pages {
            let target = self.sent_page(world, page)?;
            let document = self.get_in_round(&target, cookie, round).await?;
            let parsed = self
                .diagnose_parse(
                    &target,
                    &document,
                    MoogleMailParser.scan_sent_page_strict(&document, world, page, &mut seen),
                )
                .await?;
            let previous_capacity = summaries.capacity();
            let payload = payload_bytes(&parsed.summaries);
            let mut older_seen = false;
            for summary in parsed.summaries {
                if previous_at.is_some_and(|previous| summary.sent_at > previous) {
                    return Err(MoogleMailError::terminal(
                        MoogleMailOperation::Sent,
                        world,
                        MoogleMailErrorCategory::ProtocolDrift,
                    ));
                }
                previous_at = Some(summary.sent_at);
                // 更旧的行只参与顺序校验，不进入结果。
                if summary.sent_at < floor {
                    older_seen = true;
                } else {
                    summaries.push(summary);
                }
            }
            bytes.reserve_rows::<MoogleMailSentSummary>(
                self,
                payload,
                summaries.capacity() - previous_capacity,
                world,
            )?;
            if older_seen || !parsed.has_next_page {
                bounded = true;
                break;
            }
        }
        self.check_read_round(cookie, round).await?;
        Ok(MoogleMailSentPrefix { summaries, bounded, anchor_sent_at: None, _bytes: bytes })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use auction_test_support::mooglemail::MailDouble;
    use auction_time::Timestamp;

    use crate::clients::mooglemail::test_support::loopback_client;
    use crate::clients::mooglemail::{MoogleMailCookie, MoogleMailWorld};

    /// 下界晚于全部行：读到第一行更旧的即覆盖，结果为空，不翻页。下界很早：页数上限内没读到
    /// 下界之前也没到末页时如实报告未覆盖；到真实末页才算覆盖。
    #[tokio::test]
    async fn coverage_needs_an_older_row_or_the_real_last_page() {
        let server = MailDouble::start().await.expect("loopback server");
        let client = loopback_client(server.endpoint(), Duration::from_secs(5));
        let cookie = MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
            .expect("fixture cookie");
        let world = MoogleMailWorld::Main;

        let future = Timestamp::from_ymd_hms(2100, 1, 1, 0, 0, 0).expect("time");
        let round = client.read_round(&cookie, world, true).expect("read round");
        let scan = client.observe_sent_since(&cookie, &round, 1, future).await.expect("读取");
        assert!(scan.bounded, "第 0 页已出现更旧的行");
        assert!(scan.summaries.is_empty());
        assert_eq!(server.read_requests(), 1, "不翻页");

        // 替身 main 世界 Sent 第 0 页带有指向未采集页的 Next 链接。
        let old = Timestamp::from_ymd_hms(2020, 1, 1, 0, 0, 0).expect("time");
        let round = client.read_round(&cookie, world, true).expect("read round");
        let scan = client.observe_sent_since(&cookie, &round, 1, old).await.expect("读取");
        assert!(!scan.bounded, "页数用尽且未见更旧的行：未覆盖");

        server.set_captured_pages_complete(true);
        let round = client.read_round(&cookie, world, true).expect("read round");
        let scan = client.observe_sent_since(&cookie, &round, 1, old).await.expect("读取");
        assert!(scan.bounded, "真实末页");
        assert!(!scan.summaries.is_empty());
        assert!(scan.summaries.iter().all(|summary| summary.sent_at >= old));
    }
}
