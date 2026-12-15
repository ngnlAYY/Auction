//! 结算退件的来源认证：只有系统发件人 `MoogleMail` 以 `[RTS] ` + 原 canonical 结算主题退回的
//! 邮件是结算退件。义务 ID 可由公开的 auction/lot ID 推出，不能单独作为来源证明。

use auction_domain::{SettlementId, SettlementObligationKind};
use uuid::Uuid;

use crate::ports::settlement::fulfillment::canonical_settlement_fulfillment_subject;

/// MoogleMail 系统退信的发件人；精确比较、不忽略大小写，玩家不能使用这个名字发信。
pub const SYSTEM_RETURN_SENDER: &str = "MoogleMail";

/// 系统退信加在原主题前的前缀（ASCII 小写形式）。
const RETURNED_SUBJECT_PREFIX: &str = "[rts] ";

/// 结算邮件 canonical 主题的基名（ASCII 小写），与 `canonical_settlement_fulfillment_subject`
/// 的四种主题一一对应。
const SETTLEMENT_SUBJECT_BASES: [&str; 4] = [
    "auction equipment delivery",
    "auction payment request",
    "auction seller payout",
    "auction buyer refund",
];

/// 发件人恰为系统且主题为 `[RTS] ` + canonical 结算主题时，返回主题里的义务 ID。主题按 ASCII
/// 不区分大小写比较，UUID 必须是规范小写形式；无前缀主题、玩家自拟的同名主题与其他系统退信
/// 都返回 `None`。寄售主题（`Consignment ...`，见 `consignment_source`）的基名不在四个拍卖基名内，
/// 同样返回 `None`，由寄售识别函数另行认证。
pub fn system_returned_settlement_obligation_id(sender: &str, subject: &str) -> Option<Uuid> {
    if sender != SYSTEM_RETURN_SENDER {
        return None;
    }
    let lowered = subject.to_ascii_lowercase();
    let (base, encoded) = lowered.strip_prefix(RETURNED_SUBJECT_PREFIX)?.rsplit_once(" [")?;
    let encoded = encoded.strip_suffix(']')?;
    if !SETTLEMENT_SUBJECT_BASES.contains(&base) {
        return None;
    }
    let obligation_id = Uuid::parse_str(encoded).ok()?;
    // `to_ascii_lowercase` 只改 ASCII 字节且保持长度；原主题的 UUID 片段必须与规范小写逐字相同，
    // 不能让大写 hex 借整条主题折叠混过“UUID 必须规范小写”的来源认证。
    let encoded_start = subject.len().checked_sub(encoded.len() + 1)?;
    let encoded_is_canonical =
        subject.get(encoded_start..encoded_start + encoded.len()) == Some(encoded);
    (encoded_is_canonical && !obligation_id.is_nil() && obligation_id.to_string() == encoded)
        .then_some(obligation_id)
}

/// 列表行是否为系统结算退件的投影：发件人恰为系统，主题是 `[RTS] ` 加四种结算主题基名之一。
///
/// 列表主题按 35 字节截断，义务 ID 通常不完整，这里不解析也不认证义务 ID；四个基名加前缀与
/// 其后的 ` [` 都不超过 35 字节，截断切不到基名。只用于决定是否读取详情与能否人工跳过，来源
/// 认证仍由详情完整主题上的 [`system_returned_settlement_obligation_id`] 完成。
pub fn system_returned_settlement_list_row(sender: &str, list_subject: &str) -> bool {
    if sender != SYSTEM_RETURN_SENDER {
        return false;
    }
    let lowered = list_subject.to_ascii_lowercase();
    let Some(rest) = lowered.strip_prefix(RETURNED_SUBJECT_PREFIX) else {
        return false;
    };
    SETTLEMENT_SUBJECT_BASES.iter().any(|base| {
        rest.strip_prefix(base).is_some_and(|tail| tail.is_empty() || tail.starts_with(" ["))
    })
}

/// 系统退件的主题是否恰为该义务种类的 canonical 主题加 `[RTS] ` 前缀（ASCII 不区分大小写）；
/// 比 [`system_returned_settlement_obligation_id`] 更严格，同时绑定义务种类。
pub fn system_return_matches_obligation(
    sender: &str,
    subject: &str,
    kind: SettlementObligationKind,
    obligation_id: Uuid,
) -> bool {
    sender == SYSTEM_RETURN_SENDER
        && canonical_settlement_fulfillment_subject(kind, SettlementId::from_uuid(obligation_id))
            .is_some_and(|canonical| subject.eq_ignore_ascii_case(&format!("[RTS] {canonical}")))
}

#[cfg(test)]
mod tests {
    use auction_domain::SettlementId;
    use uuid::Uuid;

    use super::{
        RETURNED_SUBJECT_PREFIX, SETTLEMENT_SUBJECT_BASES, SYSTEM_RETURN_SENDER,
        system_returned_settlement_list_row, system_returned_settlement_obligation_id,
    };
    use crate::ports::settlement::returns::consignment_source::{
        ConsignmentSubjectKind, canonical_consignment_subject,
    };

    /// 寄售主题基名与拍卖四个基名不相交，拍卖识别函数对任何寄售主题返回 `None`：
    /// 寄售退件不会被拍卖 owner 当作“本地不存在的退款”（不变量 6：来源失败关闭）。
    #[test]
    fn consignment_subjects_are_disjoint_from_auction_and_unrecognized() {
        let obligation = SettlementId::from_uuid(Uuid::from_u128(7));
        for kind in ConsignmentSubjectKind::ALL {
            let base = kind.base().to_ascii_lowercase();
            assert!(base.starts_with("consignment "), "{base}");
            assert!(!SETTLEMENT_SUBJECT_BASES.contains(&base.as_str()), "{base}");
            let subject = canonical_consignment_subject(kind, obligation);
            assert!(
                system_returned_settlement_obligation_id(
                    SYSTEM_RETURN_SENDER,
                    &format!("[RTS] {subject}")
                )
                .is_none(),
                "{subject}"
            );
        }
    }

    /// 列表主题按 35 字节截断后仍能认出结算退件行；玩家发件人、其他系统退信与寄售退件都不算。
    #[test]
    fn list_row_survives_truncation_and_rejects_other_returns() {
        for base in SETTLEMENT_SUBJECT_BASES {
            assert!(RETURNED_SUBJECT_PREFIX.len() + base.len() + 2 <= 35, "{base}");
        }
        let id = Uuid::from_u128(0x0f3c_2a1b_4d5e_6f70_8192_a3b4_c5d6_e7f8);
        let full = format!("[RTS] Auction equipment delivery [{id}]");
        let truncated = &full[..35];
        assert!(system_returned_settlement_list_row(SYSTEM_RETURN_SENDER, &full));
        assert!(system_returned_settlement_list_row(SYSTEM_RETURN_SENDER, truncated));
        assert!(
            system_returned_settlement_obligation_id(SYSTEM_RETURN_SENDER, truncated).is_none()
        );
        assert!(!system_returned_settlement_list_row("Player", truncated));
        assert!(!system_returned_settlement_list_row(
            SYSTEM_RETURN_SENDER,
            "[RTS] Auction payment overdue"
        ));
        assert!(!system_returned_settlement_list_row(SYSTEM_RETURN_SENDER, "[RTS] consign"));
        assert!(!system_returned_settlement_list_row(
            SYSTEM_RETURN_SENDER,
            "Auction equipment delivery [0f3c2a1b"
        ));
    }

    /// 基名按 ASCII 忽略大小写比较，但主题里的 UUID 必须是规范小写；大写 hex 不能通过来源认证。
    #[test]
    fn returned_subject_requires_canonical_lowercase_uuid() {
        let id = Uuid::from_u128(0x0f3c_2a1b_4d5e_6f70_8192_a3b4_c5d6_e7f8);
        let canonical = format!("[RTS] Auction buyer refund [{id}]");
        assert_eq!(
            system_returned_settlement_obligation_id(SYSTEM_RETURN_SENDER, &canonical),
            Some(id)
        );
        let uppercase =
            format!("[RTS] Auction buyer refund [{}]", id.to_string().to_ascii_uppercase());
        assert_eq!(
            system_returned_settlement_obligation_id(SYSTEM_RETURN_SENDER, &uppercase),
            None
        );
    }
}
