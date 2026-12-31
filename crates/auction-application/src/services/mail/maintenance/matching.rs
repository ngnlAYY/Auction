//! Sent/Take 恢复的纯比对：冻结发送、恢复后状态、通知主题与领取资产是否与原尝试一致。

use crate::ports::delivery::DeliverySendExpectation;
use crate::ports::mail::maintenance::strip_list_truncation;
use crate::ports::mail::{
    MoogleMailboxInboxAssets, MoogleMailboxSentEntry, MoogleMailboxSentState,
    MoogleMailboxUnprovenSend, mail_recipient_is_list_projection, sent_list_minute_start,
};
use crate::ports::recovery::subject_is_list_projection;

pub(super) fn frozen_entry_matches(
    candidate: &MoogleMailboxUnprovenSend,
    expectation: &DeliverySendExpectation,
    entry: &MoogleMailboxSentEntry,
    now: auction_time::Timestamp,
) -> bool {
    candidate.world_id == expectation.world_id
        && mail_recipient_is_list_projection(&entry.recipient, &expectation.recipient)
        && subject_is_list_projection(&entry.subject, &expectation.subject)
        // 列表时间仅精确到分钟，发送通常在开始的同一分钟完成，开始围栏按分钟起点比较。
        // 同分钟更早的同内容邮件由详情唯一匹配、MID 绑定唯一和存储侧整分钟歧义检查排除。
        && entry.sent_at >= sent_list_minute_start(candidate.sending_at)
        && entry.sent_at <= candidate.outcome_recorded_at
        && entry.sent_at <= now
}

pub(super) fn frozen_state_matches(
    expectation: &DeliverySendExpectation,
    state: &MoogleMailboxSentState,
) -> bool {
    let (Some(expected), Some(observed)) = (&expectation.credential, &state.observation_credential)
    else {
        return false;
    };
    // 重启可改变当前 owner generation；原凭据 ID/version 不得改变，当前 generation 由存储锁验。
    expected.credential_id == observed.credential_id
        && expected.credential_version == observed.credential_version
        && state.recipient.eq_ignore_ascii_case(&expectation.recipient)
        && state.subject == expectation.subject
        && state.body_digest == expectation.body_digest
        && state.cod_pending == expectation.cod
        && state.remaining_credits == expectation.credits
        && state.remaining_equipment_ids == expectation.equipment_ids
}

pub(super) fn same_send_content(
    left: &DeliverySendExpectation,
    right: &DeliverySendExpectation,
) -> bool {
    let same_credential = match (&left.credential, &right.credential) {
        (Some(left), Some(right)) => {
            left.credential_id == right.credential_id
                && left.credential_version == right.credential_version
        }
        _ => false,
    };
    same_credential
        && left.world_id == right.world_id
        && left.recipient.eq_ignore_ascii_case(&right.recipient)
        && left.subject == right.subject
        && left.body_digest == right.body_digest
        && left.credits == right.credits
        && left.cod == right.cod
        && left.equipment_ids == right.equipment_ids
}

/// 恢复仅接受尚未领取的完整冻结资产矩阵；领取后原 Credits/COD 已不可从剩余值证明。
pub(super) fn recovered_state_matches(
    candidate: &MoogleMailboxUnprovenSend,
    state: &MoogleMailboxSentState,
) -> bool {
    if !state.recipient.eq_ignore_ascii_case(&candidate.recipient)
        || state.collected
        || state.cod_pending != candidate.cod
        || state.remaining_credits != candidate.credits
        || state.remaining_equipment_ids != candidate.attachment_ids
    {
        return false;
    }
    match candidate.template.as_str() {
        "settlement_payment_carrier" => {
            candidate.credits == 1 && candidate.attachment_ids.is_empty()
        }
        "settlement_seller_payout" | "settlement_buyer_refund" => {
            candidate.credits > 0 && candidate.cod == 0 && candidate.attachment_ids.is_empty()
        }
        "settlement_winner_equipment_cod" | "settlement_equipment_handoff" => {
            candidate.credits == 0 && candidate.attachment_ids.len() == 1
        }
        _ => false,
    }
}

pub(super) fn sent_matches(
    candidate: &MoogleMailboxUnprovenSend,
    entry: &MoogleMailboxSentEntry,
) -> bool {
    // Sent 列表标题会被服务端截断到固定长度；只比较可证明的 UUID 前缀，完整标题由详情确认。
    mail_recipient_is_list_projection(&entry.recipient, &candidate.recipient)
        && reference_is_subject_projection(&entry.subject, &candidate.reference)
}

pub(super) fn reference_is_subject_projection(subject: &str, reference: &str) -> bool {
    let Some(start) = subject.find('[') else { return false };
    let tail = &subject[start + 1..];
    // 列表页按字节截断时末尾可能残留替换符或省略号，它们不属于可证明的引用前缀。
    let prefix = strip_list_truncation(tail.split(']').next().unwrap_or(tail).trim()).trim_end();
    prefix.len() >= 6 && reference.starts_with(prefix)
}

/// 结算退件 Take 的重排同样只接受原完整资产，但现金退件可以只有 Credits、没有装备附件；空资产
/// 永远不算“仍在未领”。
pub(super) fn return_take_assets_match(
    candidate: &MoogleMailboxUnprovenSend,
    present: &MoogleMailboxInboxAssets,
) -> bool {
    if (candidate.attachment_ids.is_empty() && candidate.credits == 0)
        || candidate.attachment_ids.len() != present.equipment_ids.len()
        || candidate.credits != present.credits
        || candidate.cod != present.cod
    {
        return false;
    }
    let mut expected = candidate.attachment_ids.iter().collect::<std::collections::HashSet<_>>();
    expected.len() == candidate.attachment_ids.len()
        && present.equipment_ids.iter().all(|id| expected.remove(id))
}

/// 重排只接受未发生部分领取的原完整资产；集合比较不依赖远端顺序，也不接受重复 ID。
pub(super) fn take_assets_match(
    candidate: &MoogleMailboxUnprovenSend,
    present: &MoogleMailboxInboxAssets,
) -> bool {
    !candidate.attachment_ids.is_empty() && return_take_assets_match(candidate, present)
}

#[cfg(test)]
mod tests {
    use super::reference_is_subject_projection;

    const REFERENCE: &str = "3f2a1b9c-0000-4000-8000-000000000001";

    #[test]
    fn truncated_list_subject_still_projects_the_reference() {
        for subject in [
            "Auction payment request [3f2a1b9c\u{2026}",
            "Auction payment request [3f2a1b9c...",
            "Auction payment request [3f2a1b9c\u{FFFD}\u{2026}",
            // 列表页固定长度截断、不带任何标记的写法。
            "Auction payment request [3f2a1b9c-0",
            "Auction payment request [3f2a1b9c-0000-4000-8000-000000000001]",
        ] {
            assert!(reference_is_subject_projection(subject, REFERENCE), "{subject}");
        }
        // 剥离标记后不足 6 字节或前缀不符时仍不匹配。
        assert!(!reference_is_subject_projection(
            "Auction payment request [3f2a\u{2026}",
            REFERENCE
        ));
        assert!(!reference_is_subject_projection(
            "Auction payment request [aaaaaaaa\u{2026}",
            REFERENCE
        ));
    }
}
