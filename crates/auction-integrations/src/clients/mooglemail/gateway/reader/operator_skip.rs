//! 人工跳过清单在详情 GET 之前的过滤，以及整页失败时的 MID 定位日志。
//!
//! 保护的不变量：4（被跳过邮件不发详情 GET，不改变远端已读状态，也没有任何外部写入）、
//! 6（清单查询失败整页失败关闭；寄售形状邮件即使在清单里也不过滤，口径是 [`list_is_candidate`]，
//! 只把列表投影可认出的系统结算退件行排除在外）、7（日志只含世界、MID 与错误分类，不含正文、
//! 发件人、主题）。

use std::collections::{HashMap, HashSet, VecDeque};

use auction_application::mail::MAIL_POLL_SUBJECT_DIGEST_PREFIX;
use auction_application::settlement::system_returned_settlement_list_row;

use super::ReadJournalContext;
use super::consignment_candidate::list_is_candidate;
use super::error::read_journal_unavailable;
use crate::clients::mooglemail::error::{MoogleMailError, MoogleMailErrorCategory};
use crate::clients::mooglemail::parser::MoogleMailSummary;
use crate::clients::mooglemail::protocol::MoogleMailWorld;
use crate::safe_diagnostics;

/// 恢复窗口里待读行的列表身份（发件人、主题）：待读行的主题只存摘要，判断寄售形状必须用
/// 本轮重新读到的列表行。
pub(super) type LiveListIdentities = HashMap<String, (String, String)>;

/// 窗口内应跳过详情 GET 的 MID：在清单内，且按列表投影不是寄售形状。
///
/// 清单查询失败按 `read_journal_unavailable` 整页失败；列表身份无法判断形状时（摘要主题又没有
/// 本轮列表行）不过滤，照常读取详情。
pub(super) async fn skipped_mail_ids(
    journal: Option<ReadJournalContext<'_>>,
    world: MoogleMailWorld,
    window: &VecDeque<MoogleMailSummary>,
    live: &LiveListIdentities,
) -> Result<HashSet<String>, MoogleMailError> {
    let Some((store, claim)) = journal else { return Ok(HashSet::new()) };
    if window.is_empty() {
        return Ok(HashSet::new());
    }
    let listed = window.iter().map(|summary| summary.external_mail_id.clone()).collect();
    let skipped = store
        .skipped_reads(claim.clone(), world.as_str().to_owned(), listed)
        .await
        .map_err(safe_diagnostics::warn_map("mooglemail_read", "skipped_reads", || {
            read_journal_unavailable(world)
        }))?;
    let mut eligible = HashSet::with_capacity(skipped.len());
    for summary in window.iter().filter(|summary| skipped.contains(&summary.external_mail_id)) {
        if non_candidate_shape(summary, live) {
            eligible.insert(summary.external_mail_id.clone());
        } else {
            tracing::warn!(
                world_id = world.as_str(),
                external_mail_id = %summary.external_mail_id,
                "人工跳过清单命中寄售形状或无法判断形状的邮件，不过滤，仍读取详情"
            );
        }
    }
    Ok(eligible)
}

fn non_candidate_shape(summary: &MoogleMailSummary, live: &LiveListIdentities) -> bool {
    let (sender, subject) = if summary.subject.starts_with(MAIL_POLL_SUBJECT_DIGEST_PREFIX) {
        match live.get(&summary.external_mail_id) {
            Some((sender, subject)) => (sender.as_str(), subject.as_str()),
            None => return false,
        }
    } else {
        (summary.sender.as_str(), summary.subject.as_str())
    };
    // 系统结算退件行的列表主题被截断、解析不出义务 ID，会被 list_is_candidate 归入候选；它由
    // 结算 owner 处理，不是寄售邮件。放行跳过，让这类行在详情解析或处理中确定性失败时仍有出口。
    !list_is_candidate(sender, subject) || system_returned_settlement_list_row(sender, subject)
}

/// 整页读取因某封邮件中止时记录其 MID，供操作员用 `auction-cli mail skip-message` 定位。
pub(super) fn warn_page_aborted(
    world: MoogleMailWorld,
    external_mail_id: &str,
    category: MoogleMailErrorCategory,
) {
    tracing::warn!(
        world_id = world.as_str(),
        external_mail_id = %external_mail_id,
        category = ?category,
        "详情读取或解析失败，整页读取中止，游标不前进"
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use auction_time::Timestamp;

    use super::non_candidate_shape;
    use crate::clients::mooglemail::MoogleMailWorld;
    use crate::clients::mooglemail::parser::MoogleMailSummary;

    fn summary(sender: &str, subject: &str) -> MoogleMailSummary {
        MoogleMailSummary {
            external_mail_id: "900001".to_owned(),
            world: MoogleMailWorld::Main,
            sender: sender.to_owned(),
            subject: subject.to_owned(),
            received_at: Timestamp::UNIX_EPOCH,
            received_minute_raw: "1970-01-01 00:00".to_owned(),
            world_marker: None,
        }
    }

    #[test]
    fn candidate_shaped_mail_is_never_skippable() {
        let live = HashMap::new();
        assert!(non_candidate_shape(&summary("Someone", "hello"), &live));
        assert!(!non_candidate_shape(&summary("Someone", "consign"), &live));
        assert!(!non_candidate_shape(&summary("MoogleMail", "[RTS] consign"), &live));
        // 截断的结算退件行解析不出义务 ID，但按基名可认出，不属于寄售。
        assert!(non_candidate_shape(
            &summary("MoogleMail", "[RTS] Auction payment request [f3b1"),
            &live
        ));
    }

    #[test]
    fn digest_subject_is_judged_from_the_live_list_row_or_not_at_all() {
        let digest = summary("Someone", "sha256:  aa");
        let mut live = HashMap::new();
        assert!(!non_candidate_shape(&digest, &live), "没有本轮列表行时不得过滤");
        live.insert("900001".to_owned(), ("Someone".to_owned(), "hello".to_owned()));
        assert!(non_candidate_shape(&digest, &live));
        live.insert("900001".to_owned(), ("Someone".to_owned(), "consign".to_owned()));
        assert!(!non_candidate_shape(&digest, &live));
    }
}
