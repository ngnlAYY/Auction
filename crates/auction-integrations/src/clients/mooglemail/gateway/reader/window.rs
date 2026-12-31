//! 收件列表窗口选择的纯函数：游标边界、最旧优先上限与恢复锚点。

use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
};

use auction_application::mail::MailScanAnchor;
use auction_application::settlement::SYSTEM_RETURN_SENDER;
use auction_application::settlement::system_returned_consignment_list_row;
use auction_application::settlement::system_returned_settlement_list_row;

use super::super::super::client::{MoogleMailIncomingList, MoogleMailIncomingPrefix};
use crate::clients::mooglemail::parser::MoogleMailSummary;

/// 与完整枚举共用的窗口选择：游标之前的行不进入窗口；超过上限时保留最旧窗口，
/// 让未处理的旧邮件在下一轮优先提交，而不是被新邮件挤出游标。
pub(super) fn incoming_window_rows(
    rows: &[MoogleMailSummary],
    cursor: Option<&str>,
    limit: usize,
) -> VecDeque<MoogleMailSummary> {
    if limit == 0 {
        return VecDeque::new();
    }
    // 先确定窗口下标，最后只克隆保留的行：逐行 push/pop 会为随后被挤出的行复制
    // 发件人/标题字符串（含大正文摘要），在长列表上放大临时内存。
    let anchor = cursor.and_then(auction_application::mail::numeric_mail_scan_id);
    // 同分钟内远端不保证 MID 顺序，MID 更小的行后面仍可能跟着更新的邮件：
    // 命中游标行后仍须扫完游标所在分钟，直到严格更早分钟才停止，避免漏掉同分钟后续更大 MID。
    let mut window: VecDeque<&MoogleMailSummary> = VecDeque::with_capacity(limit.min(rows.len()));
    let mut cursor_observed_at = None;
    for summary in rows {
        if cursor_observed_at.is_some_and(|cursor_at| summary.received_at < cursor_at) {
            break;
        }
        if cursor.is_some_and(|value| value == summary.external_mail_id) {
            cursor_observed_at = Some(summary.received_at);
            continue;
        }
        if anchor.is_some_and(|anchor| {
            auction_application::mail::numeric_mail_scan_id(&summary.external_mail_id)
                .is_some_and(|value| value <= anchor)
        }) {
            continue;
        }
        window.push_back(summary);
        if window.len() > limit {
            window.pop_front();
        }
    }
    window.into_iter().cloned().collect()
}

/// 被游标挡在窗口外、仍可能尚未处理的行：MID 不大于游标的玩家来信，以及列表投影是结算退件的
/// 系统退件；寄售收件门控打开（`consignment_candidates`）时也包括寄售退件。
///
/// MID 不随到达时间单调，[`incoming_window_rows`] 永远不会选中这两类行：
/// - 玩家来信：线上有来信到达时 MID 已远小于游标（比早它数周到达的邮件还小），只按游标取舍
///   会让它永久留在未读列表里、不处理也不告警。
/// - 系统退件：沿用原邮件的 MID、只刷新列表时间，原邮件寄出后只要处理过更新的来信就落在游标
///   之前。
///
/// 这里不受游标行时间的截断限制；调用方须按入站事实去掉已经处理过的行（人工跳过后仍留在未读
/// 列表的邮件也会被挑出）。没有十进制游标时所有行都归普通窗口，返回空。
///
/// 其余系统发件人的行不放行：旧路径会把带资产的未知系统退件判为不安全处置并停住整个收件；
/// 门控关闭时寄售退件没有 owner，同样留在游标之前等门控打开。
pub(super) fn admissible_rows_behind_cursor<'a>(
    rows: &'a [MoogleMailSummary],
    cursor: Option<&str>,
    consignment_candidates: bool,
) -> Vec<&'a MoogleMailSummary> {
    let Some(anchor) = cursor.and_then(auction_application::mail::numeric_mail_scan_id) else {
        return Vec::new();
    };
    rows.iter()
        .filter(|summary| {
            auction_application::mail::numeric_mail_scan_id(&summary.external_mail_id)
                .is_some_and(|value| value <= anchor)
                && (summary.sender != SYSTEM_RETURN_SENDER
                    || system_returned_settlement_list_row(&summary.sender, &summary.subject)
                    || (consignment_candidates
                        && system_returned_consignment_list_row(&summary.sender, &summary.subject)))
        })
        .collect()
}

/// 把游标之前尚无入站事实的行并入窗口。它们排在窗口末尾（处理时反向遍历，即最先处理）并优先
/// 占用上限：完成前缀的末项仍是最新的普通邮件，提交时游标照常前进；只完成游标之前的行时游标
/// 保持不变。超过上限时与普通窗口一样保留最旧的行。
pub(super) fn incoming_window_with_behind_cursor(
    rows: &[MoogleMailSummary],
    cursor: Option<&str>,
    limit: usize,
    mut behind: Vec<MoogleMailSummary>,
) -> VecDeque<MoogleMailSummary> {
    let excess = behind.len().saturating_sub(limit);
    behind.drain(..excess);
    let mut window = incoming_window_rows(rows, cursor, limit - behind.len());
    window.extend(behind);
    window
}

/// 恢复窗口使用的列表观测：命中已知最低待读 MID 的前缀，或完整枚举回退。
pub(super) enum RecoveryRows {
    Prefix(MoogleMailIncomingPrefix),
    Full(Arc<MoogleMailIncomingList>),
}

impl RecoveryRows {
    pub(super) fn summaries(&self) -> &[MoogleMailSummary] {
        match self {
            Self::Prefix(scan) => &scan.summaries,
            Self::Full(list) => &list.summaries,
        }
    }
}

/// 恢复读取的一次列表枚举；`whole` 为假时止于最低待读 MID。
#[derive(Clone, Copy)]
pub(super) struct RecoveryPass {
    pub(super) read_mail: bool,
    pub(super) whole: bool,
}

static RECOVERY_PASSES: [RecoveryPass; 4] = [
    RecoveryPass { read_mail: false, whole: false },
    RecoveryPass { read_mail: true, whole: false },
    RecoveryPass { read_mail: false, whole: true },
    RecoveryPass { read_mail: true, whole: true },
];

/// 恢复待读行时依次枚举的列表：先查 Inbox，再查 Read Mail；调用方在待读行全部定位后停止。
///
/// MID 不随到达时间单调：比最低待读 MID 更早到达、MID 却更大的待读行不在前缀里。门控打开时寄售
/// 分流必须拿到它的原主题，否则整页一直停在 pending，所以再完整枚举两表。
pub(super) fn recovery_passes(consignment_candidates: bool) -> &'static [RecoveryPass] {
    if consignment_candidates { &RECOVERY_PASSES } else { &RECOVERY_PASSES[..2] }
}

/// 目标已知的最小 MID 是自然下界：读到它即可停止，更新邮件仍在本前缀中。
pub(super) fn pending_anchor(window: &VecDeque<MoogleMailSummary>) -> Option<MailScanAnchor> {
    window
        .iter()
        .filter_map(|summary| {
            auction_application::mail::numeric_mail_scan_id(&summary.external_mail_id)
                .map(|value| (value, summary.external_mail_id.as_str()))
        })
        .min_by_key(|(value, _)| *value)
        .and_then(|(_, mail_id)| MailScanAnchor::from_cursor(mail_id))
}

/// 比较完整枚举与前缀的“新增”MID 集合；游标之前的历史行不参与。
pub(super) fn new_mail_ids(rows: &[MoogleMailSummary], cursor: Option<&str>) -> HashSet<String> {
    let anchor = cursor.and_then(auction_application::mail::numeric_mail_scan_id);
    rows.iter()
        .filter(|summary| {
            anchor.is_none_or(|anchor| {
                auction_application::mail::numeric_mail_scan_id(&summary.external_mail_id)
                    .is_some_and(|value| value > anchor)
            })
        })
        .map(|summary| summary.external_mail_id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;

    use super::*;
    use crate::clients::mooglemail::MoogleMailWorld;

    fn summary(id: &str, minute: u32) -> MoogleMailSummary {
        MoogleMailSummary {
            external_mail_id: id.to_owned(),
            world: MoogleMailWorld::Main,
            sender: "sender".to_owned(),
            subject: format!("subject-{id}"),
            received_at: Timestamp::from_ymd_hms(2026, 11, 4, 12, minute, 0).unwrap(),
            received_minute_raw: format!("2026-11-04 12:{minute:02}"),
            world_marker: Some(MoogleMailWorld::Main),
        }
    }

    fn rows() -> Vec<MoogleMailSummary> {
        vec![
            summary("105", 9),
            summary("104", 8),
            summary("103", 7),
            summary("100", 6),
            summary("99", 5),
        ]
    }

    #[test]
    fn window_stops_at_known_cursor_without_reading_older_rows() {
        let window = incoming_window_rows(&rows(), Some("103"), 10);
        assert_eq!(
            window.iter().map(|summary| summary.external_mail_id.as_str()).collect::<Vec<_>>(),
            vec!["105", "104"],
            "游标之前的行不进入窗口"
        );
    }

    #[test]
    fn window_limits_keep_oldest_backlog_for_next_round() {
        let window = incoming_window_rows(&rows(), Some("99"), 2);
        assert_eq!(
            window.iter().map(|summary| summary.external_mail_id.as_str()).collect::<Vec<_>>(),
            vec!["103", "100"],
            "超过上限时保留最旧窗口；未进入窗口的新邮件仍大于游标，下一轮重新可见"
        );
    }

    #[test]
    fn window_keeps_newer_row_after_same_minute_lower_mid() {
        // 同分钟可能乱序：MID 102 之后仍出现更新的 104，不能在第 102 行提前截断。
        let rows = vec![summary("106", 9), summary("102", 9), summary("104", 9), summary("103", 9)];
        let window = incoming_window_rows(&rows, Some("103"), 10);
        assert_eq!(
            window.iter().map(|summary| summary.external_mail_id.as_str()).collect::<Vec<_>>(),
            vec!["106", "104"]
        );
    }

    #[test]
    fn window_keeps_same_minute_newer_mid_after_cursor() {
        let rows = vec![summary("106", 9), summary("103", 9), summary("104", 9), summary("102", 8)];
        let window = incoming_window_rows(&rows, Some("103"), 10);
        assert_eq!(
            window.iter().map(|summary| summary.external_mail_id.as_str()).collect::<Vec<_>>(),
            vec!["106", "104"]
        );
    }

    fn returned(id: &str, minute: u32) -> MoogleMailSummary {
        MoogleMailSummary {
            sender: "MoogleMail".to_owned(),
            subject: "[RTS] Auction payment request [0f3c".to_owned(),
            ..summary(id, minute)
        }
    }

    fn ids(window: &VecDeque<MoogleMailSummary>) -> Vec<&str> {
        window.iter().map(|summary| summary.external_mail_id.as_str()).collect()
    }

    /// MID 不随到达时间单调：游标之前的玩家来信与结算退件行不进普通窗口，也不受游标行时间截断；
    /// 并入后排在窗口末尾（最先处理）并优先占用上限。
    #[test]
    fn rows_behind_cursor_join_the_window_and_are_processed_first() {
        let rows = vec![
            returned("90", 10),
            // 晚到的玩家来信：列表时间最新之一，MID 却小于游标。
            summary("93", 10),
            summary("105", 9),
            returned("98", 9),
            summary("104", 8),
            summary("100", 6),
            returned("95", 3),
        ];
        assert_eq!(ids(&incoming_window_rows(&rows, Some("100"), 10)), vec!["105", "104"]);
        let behind = admissible_rows_behind_cursor(&rows, Some("100"), false);
        assert_eq!(
            behind.iter().map(|summary| summary.external_mail_id.as_str()).collect::<Vec<_>>(),
            vec!["90", "93", "98", "100", "95"],
            "玩家来信与结算退件都挑出，含比游标行更旧的行；游标行自身由入站事实过滤"
        );
        assert!(
            admissible_rows_behind_cursor(&rows, None, true).is_empty(),
            "没有游标时都归普通窗口"
        );
        assert!(
            admissible_rows_behind_cursor(&rows, Some("80"), true).is_empty(),
            "MID 大于游标的行归普通窗口"
        );

        let unrecorded = vec![returned("90", 10), summary("93", 10), returned("95", 3)];
        let window = incoming_window_with_behind_cursor(&rows, Some("100"), 10, unrecorded.clone());
        assert_eq!(ids(&window), vec!["105", "104", "90", "93", "95"]);
        let window = incoming_window_with_behind_cursor(&rows, Some("100"), 4, unrecorded.clone());
        assert_eq!(
            ids(&window),
            vec!["104", "90", "93", "95"],
            "游标之前的行优先占用上限，其余留给最旧的新邮件"
        );
        let window = incoming_window_with_behind_cursor(&rows, Some("100"), 1, unrecorded);
        assert_eq!(ids(&window), vec!["95"]);
    }

    /// 系统发件人的行只放行来源可认的退件：寄售退件跟随寄售收件门控，其他系统退信任何时候都
    /// 不放行；玩家来信不受门控影响。
    #[test]
    fn system_rows_behind_cursor_follow_the_gate() {
        let consignment = MoogleMailSummary {
            subject: "[RTS] Consignment equipment withdra".to_owned(),
            ..returned("96", 9)
        };
        let reminder = MoogleMailSummary {
            subject: "[RTS] Auction payment overdue".to_owned(),
            ..returned("97", 9)
        };
        let rows = vec![consignment, reminder, returned("98", 8), summary("95", 7)];
        let picked = |gate| {
            admissible_rows_behind_cursor(&rows, Some("100"), gate)
                .iter()
                .map(|summary| summary.external_mail_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(picked(false), vec!["98", "95"], "门控关闭时寄售退件没有 owner，不放行");
        assert_eq!(picked(true), vec!["96", "98", "95"]);
    }

    #[test]
    fn new_mail_ids_exclude_cursor_and_older_rows() {
        let ids = new_mail_ids(&rows(), Some("100"));
        assert_eq!(ids, HashSet::from(["105".to_owned(), "104".to_owned(), "103".to_owned()]));
        let all = new_mail_ids(&rows(), None);
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn prefix_scan_falls_back_when_cursor_disappears() {
        let mut scan = auction_application::mail::MailPrefixScan::new(
            MailScanAnchor::from_cursor("101").unwrap(),
        );
        assert_eq!(
            scan.observe("105", Timestamp::from_ymd_hms(2026, 11, 4, 12, 9, 0).unwrap()),
            Ok(auction_application::mail::MailPrefixPage::Continue)
        );
        assert_eq!(
            scan.observe("100", Timestamp::from_ymd_hms(2026, 11, 4, 12, 6, 0).unwrap()),
            Err(auction_application::mail::MailScanReason::AnchorMissing),
            "跨过锚点却未见到锚点行时必须回退完整扫描"
        );
    }
}
