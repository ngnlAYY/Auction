//! Inbox 与 Read Mail 的完整扫描和增量前缀；成员关系读锁按段释放，详情读取得以推进。

use std::sync::{Arc, atomic::Ordering};
use std::{collections::HashSet, mem::size_of};

use auction_application::core::diagnostics::{DiagnosticContext, diagnostic_world};

use super::super::scope::{lock_incoming_segment, read_unavailable};
use super::segments::SegmentPlan;
use super::{
    INCOMING_SCAN_SEGMENT_PAGES, ListBytes, MoogleMailIncomingList, MoogleMailIncomingPrefix,
    validate_pages,
};
use crate::clients::metrics::MailLockWaitGuard;
use crate::clients::mooglemail::client::{MoogleMailClient, MoogleMailReadRound};
use crate::clients::mooglemail::parser::{MoogleMailParser, MoogleMailSummary};
use crate::clients::mooglemail::{
    MoogleMailCookie, MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation,
};
use crate::safe_diagnostics;

impl MoogleMailClient {
    /// Read Mail 只返回历史摘要；新入站业务必须来自 Inbox 窗口或既有持久待读账本。
    /// 整个分页过程与改变列表成员关系的详情 GET 互斥，而不占用 compose/资产 guard。
    pub(crate) async fn observe_incoming_list(
        &self,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        maximum_pages: usize,
        read_mail: bool,
    ) -> Result<Arc<MoogleMailIncomingList>, MoogleMailError> {
        let world = round.key.world;
        self.check_read_round(cookie, round).await?;
        let operation =
            if read_mail { MoogleMailOperation::ReadMail } else { MoogleMailOperation::Inbox };
        validate_pages(maximum_pages, world, operation)?;
        let membership = round.scope.membership_revision.load(Ordering::Acquire);
        let key = (read_mail, maximum_pages, membership);
        let cell = {
            let mut cells = round.epoch.lists.incoming.lock().map_err(|diagnostic_cause| {
                safe_diagnostics::warn(
                    "mooglemail_read",
                    "lock_inbox_cache",
                    safe_diagnostics::project(&diagnostic_cause),
                    DiagnosticContext {
                        world: diagnostic_world(world.as_str()),
                        ..Default::default()
                    },
                );
                read_unavailable(world)
            })?;
            cells.retain(|(_, _, revision), _| *revision == membership);
            if cells.len() >= 8 && !cells.contains_key(&key) {
                return Err(read_unavailable(world));
            }
            Arc::clone(cells.entry(key).or_default())
        };
        let list = cell
            .get_or_try_init(|| async {
                let mut summaries = Vec::new();
                let mut seen = HashSet::new();
                let mut complete = false;
                let mut bytes = ListBytes::default();
                // 按段释放成员关系读锁，避免整轮持锁拖住详情 GET。
                let mut plan = SegmentPlan::new(maximum_pages, INCOMING_SCAN_SEGMENT_PAGES);
                'segments: while let Some(pages) = plan.next_segment() {
                    let lock_wait = MailLockWaitGuard::start(
                        Arc::clone(&self.external_metrics),
                        world,
                        operation,
                        auction_application::external_metrics::MailLock::IncomingRead,
                    );
                    let segment = lock_incoming_segment(
                        &round.scope.incoming,
                        &round.scope.membership_revision,
                        membership,
                        world,
                    )
                    .await?;
                    lock_wait.acquired();
                    for page in pages {
                        let target = if read_mail {
                            self.read_mail_page(world, page)?
                        } else {
                            self.inbox_page(world, page)?
                        };
                        let document = self.get_in_round(&target, cookie, round).await?;
                        let parsed = if read_mail {
                            MoogleMailParser.scan_read_mail_page(&document, world, page, &mut seen)
                        } else {
                            MoogleMailParser.scan_inbox_page(&document, world, page, &mut seen)
                        };
                        let parsed = self.diagnose_parse(&target, &document, parsed).await?;
                        let previous_capacity = summaries.capacity();
                        let payload_bytes = parsed
                            .summaries
                            .iter()
                            .map(|summary| {
                                summary.external_mail_id.capacity()
                                    + summary.sender.capacity()
                                    + summary.subject.capacity()
                            })
                            .sum::<usize>();
                        summaries.extend(parsed.summaries);
                        bytes.reserve(
                            self,
                            payload_bytes
                                + (summaries.capacity() - previous_capacity)
                                    * size_of::<MoogleMailSummary>(),
                            world,
                        )?;
                        if !parsed.has_next_page {
                            complete = true;
                            break 'segments;
                        }
                    }
                    drop(segment);
                }
                self.check_read_round(cookie, round).await?;
                Ok::<_, MoogleMailError>(Arc::new(MoogleMailIncomingList {
                    summaries,
                    complete,
                    _bytes: bytes,
                }))
            })
            .await?;
        self.check_read_round(cookie, round).await?;
        Ok(Arc::clone(list))
    }

    /// 从已知 MID 锚点向下读取；读到锚点行后仍校验该页剩余行，页结束即停。缺锚点、重复、
    /// 锚点之后出现更大的 MID 或超限由状态机回退。
    ///
    /// 与完整列表共用成员关系读锁、分段释放、字节预算与读取屏障；每页使用独立去重集，
    /// 跨页重复交给前缀状态机判定，避免 parser 静默跳行被误认为连续前缀。
    pub(crate) async fn observe_incoming_prefix(
        &self,
        cookie: &MoogleMailCookie,
        round: &MoogleMailReadRound,
        maximum_pages: usize,
        read_mail: bool,
        anchor: &auction_application::mail::MailScanAnchor,
    ) -> Result<MoogleMailIncomingPrefix, MoogleMailError> {
        let world = round.key.world;
        self.check_read_round(cookie, round).await?;
        let operation =
            if read_mail { MoogleMailOperation::ReadMail } else { MoogleMailOperation::Inbox };
        validate_pages(maximum_pages, world, operation)?;
        if !anchor.validate() {
            return Err(MoogleMailError::new(
                MoogleMailOperation::Inbox,
                world,
                MoogleMailErrorCategory::Configuration,
                false,
            ));
        }
        let membership = round.scope.membership_revision.load(Ordering::Acquire);
        let mut scan = auction_application::mail::MailPrefixScan::new(anchor.clone());
        let mut summaries = Vec::new();
        let mut issue = None;
        let mut pages_scanned = 0;
        let mut list_complete = false;
        let mut older_seen = false;
        let mut bytes = ListBytes::default();
        let mut plan = SegmentPlan::new(maximum_pages, INCOMING_SCAN_SEGMENT_PAGES);
        'segments: while let Some(pages) = plan.next_segment() {
            let lock_wait = MailLockWaitGuard::start(
                Arc::clone(&self.external_metrics),
                world,
                operation,
                auction_application::external_metrics::MailLock::IncomingRead,
            );
            let segment = lock_incoming_segment(
                &round.scope.incoming,
                &round.scope.membership_revision,
                membership,
                world,
            )
            .await?;
            lock_wait.acquired();
            for page in pages {
                let target = if read_mail {
                    self.read_mail_page(world, page)?
                } else {
                    self.inbox_page(world, page)?
                };
                let document = self.get_in_round(&target, cookie, round).await?;
                // 每页独立去重；跨页重复由 MailPrefixScan 判定为 PageDiscontinuity。
                let mut page_seen = HashSet::new();
                let parsed = if read_mail {
                    MoogleMailParser.scan_read_mail_page(&document, world, page, &mut page_seen)
                } else {
                    MoogleMailParser.scan_inbox_page(&document, world, page, &mut page_seen)
                };
                let parsed = self.diagnose_parse(&target, &document, parsed).await?;
                let mut retained_summaries = 0;
                for (index, summary) in parsed.summaries.iter().enumerate() {
                    let had_anchor = scan.anchor_found();
                    match scan.observe(&summary.external_mail_id, summary.received_at) {
                        Ok(auction_application::mail::MailPrefixPage::Continue) => {
                            if !had_anchor {
                                retained_summaries = index + 1;
                            }
                        }
                        // 锚点之后出现严格更早分钟时，本页剩余行仍要校验（重复、顺序与更大的 MID）；
                        // 保留数在命中锚点行时已经定界，页结束后再停止翻页。
                        Ok(auction_application::mail::MailPrefixPage::Done) => {
                            older_seen = true;
                        }
                        Err(reason) => {
                            issue = Some(reason);
                            break;
                        }
                    }
                }
                let mut parsed_summaries = parsed.summaries;
                if issue.is_some() {
                    parsed_summaries.clear();
                } else {
                    parsed_summaries.truncate(retained_summaries);
                }
                // 只计实际保留的行：锚点之后的页行被截断丢弃，不能为它们在整个扫描期占用
                // 共享字节额度，否则大页会把干净的页数上限回退变成可重试读取错误。
                let retained_bytes = parsed_summaries
                    .iter()
                    .map(|summary| {
                        summary.external_mail_id.capacity()
                            + summary.sender.capacity()
                            + summary.subject.capacity()
                    })
                    .sum::<usize>();
                let previous_capacity = summaries.capacity();
                summaries.extend(parsed_summaries);
                bytes.reserve(
                    self,
                    retained_bytes
                        + (summaries.capacity() - previous_capacity)
                            * size_of::<MoogleMailSummary>(),
                    world,
                )?;
                pages_scanned += 1;
                if older_seen || issue.is_some() {
                    break 'segments;
                }

                if !parsed.has_next_page {
                    list_complete = true;
                    break 'segments;
                }
            }
            drop(segment);
        }
        self.check_read_round(cookie, round).await?;
        let page_limit = !older_seen && !list_complete && issue.is_none();
        let outcome = if let Some(reason) = issue {
            auction_application::mail::MailPrefixOutcome::Fallback(reason)
        } else {
            scan.finish(page_limit, list_complete)
        };
        let (anchor_found, newest, issue) = match outcome {
            auction_application::mail::MailPrefixOutcome::Complete { newest } => {
                (true, newest, None)
            }
            auction_application::mail::MailPrefixOutcome::Fallback(reason) => {
                tracing::debug!(
                    world = world.as_str(),
                    reason = reason.label(),
                    "MoogleMail 前缀扫描回退完整扫描"
                );
                summaries.clear();
                (false, None, Some(reason))
            }
        };
        Ok(MoogleMailIncomingPrefix {
            summaries,
            anchor_found,
            newest,
            issue,
            pages_scanned,
            _bytes: bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use auction_application::mail::{MailScanAnchor, MailScanReason};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::clients::mooglemail::{
        MoogleMailClient, MoogleMailClientConfig, MoogleMailCookie, MoogleMailWorld,
    };

    fn read_page_html(rows: &[(&str, &str)], next_page: Option<usize>) -> String {
        let mut body = String::from(
            "<!DOCTYPE html><html><body><div id=\"world_readout\"><div>Persistent</div></div>\
             <div id=\"mmail_outer\"><table id=\"mmail_list\">\
             <tr><th>From</th><th>Subject</th><th>Sent</th><th>Read</th></tr>",
        );
        for (mid, minute) in rows {
            body.push_str(&format!(
                "<tr onclick=\"document.location='https://hentaiverse.org/?s=Bazaar&amp;ss=mm&amp;filter=read&amp;mid={mid}'\">\
                 <td>Alice</td><td>auction</td><td>{minute}</td><td>{minute}</td></tr>"
            ));
        }
        body.push_str("</table><div id=\"mmail_pager\"><div><span>&lt; Prev</span></div>");
        if let Some(next) = next_page {
            body.push_str(&format!(
                "<div><a href=\"https://hentaiverse.org/?s=Bazaar&amp;ss=mm&amp;filter=read&amp;page={next}\">Next &gt;</a></div>"
            ));
        } else {
            body.push_str("<div><span>Next &gt;</span></div>");
        }
        body.push_str("</div></div></body></html>");
        body
    }

    async fn serve_pages(page0: String, page1: String) -> url::Url {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let p0 = page0.clone();
                let p1 = page1.clone();
                tokio::spawn(async move {
                    let mut buf = [0_u8; 2048];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.contains("page=1") { p1 } else { p0 };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}").parse().expect("url")
    }

    #[tokio::test]
    async fn incoming_prefix_continues_past_page_boundary_for_same_minute_anchor() {
        let page0 = read_page_html(
            &[("3123876", "2026-10-30 01:46"), ("3123875", "2026-10-30 01:46")],
            Some(1),
        );
        let cookie = MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
            .expect("fixture cookie");
        let anchor = MailScanAnchor::from_cursor("3123875").expect("anchor");

        // 正例：下一页首行同分钟且 MID <= 锚点、次行严格更早分钟，跨页扫完并成功收敛。
        let ok_page1 = read_page_html(
            &[("3123874", "2026-10-30 01:46"), ("3123873", "2026-10-30 01:45")],
            None,
        );
        let endpoint = serve_pages(page0.clone(), ok_page1).await;
        let client = MoogleMailClient::with_config(MoogleMailClientConfig {
            endpoint,
            maximum_response_bytes: 8 * 1024 * 1024,
            minimum_request_interval: Duration::from_millis(1),
            request_timeout: Duration::from_secs(5),
        })
        .expect("client");
        let round = client.read_round(&cookie, MoogleMailWorld::Main, true).expect("round");
        let prefix = client
            .observe_incoming_prefix(&cookie, &round, 4, true, &anchor)
            .await
            .expect("prefix ok");
        assert!(prefix.anchor_found);
        assert_eq!(prefix.pages_scanned, 2);
        assert_eq!(prefix.issue, None);
        assert_eq!(
            prefix.summaries.iter().map(|s| s.external_mail_id.as_str()).collect::<Vec<_>>(),
            vec!["3123876", "3123875"]
        );

        // 反例：第 0 页末尾同分钟命中锚点、第 1 页紧跟同分钟更大 MID 时必须继续翻页并捕获断层回退。
        let bad_page1 = read_page_html(&[("3123878", "2026-10-30 01:46")], None);
        let endpoint = serve_pages(page0, bad_page1).await;
        let client = MoogleMailClient::with_config(MoogleMailClientConfig {
            endpoint,
            maximum_response_bytes: 8 * 1024 * 1024,
            minimum_request_interval: Duration::from_millis(1),
            request_timeout: Duration::from_secs(5),
        })
        .expect("client");
        let round = client.read_round(&cookie, MoogleMailWorld::Main, true).expect("round");
        let prefix = client
            .observe_incoming_prefix(&cookie, &round, 4, true, &anchor)
            .await
            .expect("prefix fallback");
        assert!(!prefix.anchor_found);
        assert_eq!(prefix.issue, Some(MailScanReason::PageDiscontinuity));
        assert!(prefix.summaries.is_empty());
    }
}
