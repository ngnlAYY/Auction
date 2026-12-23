//! 退件清单期望：被系统退回的装备邮件应当带着什么。

/// 原发送冻结的资产身份；读不出的项为空。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenSendAssets<'a> {
    pub credits: Option<i64>,
    pub cod: Option<i64>,
    /// 冻结的规范装备 EID；有任何一项读不出时整体为空。
    pub equipment_ids: Option<Vec<&'a str>>,
}

/// RTS 观察到的资产；读不出的项为空。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnedAssets<'a> {
    pub credits: Option<i64>,
    pub cod: Option<i64>,
    /// 每个附件的规范 EID；Credits 等非装备附件没有规范 EID。
    pub item_eids: Vec<Option<&'a str>>,
}

/// 退件清单是否符合“原发送那一封被系统退回”的期望。
///
/// 保护不变量 4、6：领取带 COD 的邮件会让 Bot 付款，所以退件的 COD 必须确定为 0（退回时
/// COD 清零），原发送的 COD 只要求可读、不参与相等比较；装备 EID 集合必须与原发送相等且
/// 非空（空集合是现金形状或读不出，现金腿不在接管范围内）；Credits 必须可读且相等。
/// 任何一项读不出都不成立，由调用方隔离。
pub fn returned_manifest_matches(
    frozen: &FrozenSendAssets<'_>,
    returned: &ReturnedAssets<'_>,
) -> bool {
    let Some(frozen_ids) = &frozen.equipment_ids else { return false };
    let Some(mut observed) = returned.item_eids.iter().copied().collect::<Option<Vec<&str>>>()
    else {
        return false;
    };
    let mut expected = frozen_ids.clone();
    expected.sort_unstable();
    observed.sort_unstable();
    !expected.is_empty()
        && expected == observed
        && frozen.cod.is_some()
        && frozen.credits.is_some()
        && returned.credits == frozen.credits
        && returned.cod == Some(0)
}

#[cfg(test)]
mod tests {
    use super::{FrozenSendAssets, ReturnedAssets, returned_manifest_matches};

    fn frozen(credits: i64, cod: i64, ids: &[&'static str]) -> FrozenSendAssets<'static> {
        FrozenSendAssets {
            credits: Some(credits),
            cod: Some(cod),
            equipment_ids: Some(ids.to_vec()),
        }
    }

    fn returned(credits: i64, cod: i64, eids: &[Option<&'static str>]) -> ReturnedAssets<'static> {
        ReturnedAssets { credits: Some(credits), cod: Some(cod), item_eids: eids.to_vec() }
    }

    /// 五种腿形状：三种装备腿通过；载体、卖款与退款带 Credits 附件（无规范 EID）不通过。
    #[test]
    fn only_equipment_legs_meet_the_returned_expectation() {
        // main 装备 COD：原发送 COD 为成交价，退件 COD 为 0。
        assert!(returned_manifest_matches(
            &frozen(0, 101, &["77"]),
            &returned(0, 0, &[Some("77")])
        ));
        // isekai 装备交付与撤回寄还：0 / 0 / 一件装备。
        assert!(returned_manifest_matches(&frozen(0, 0, &["77"]), &returned(0, 0, &[Some("77")])));
        // isekai 付款载体：Credits 1、COD P+1、无装备；退件带一个 Credits 附件。
        assert!(!returned_manifest_matches(&frozen(1, 102, &[]), &returned(1, 0, &[None])));
        // 卖款 / 退款：Credits N、无装备。
        assert!(!returned_manifest_matches(&frozen(96, 0, &[]), &returned(96, 0, &[None])));
        // 现金合成形状（无附件、0/0）：空集合不成立。
        assert!(!returned_manifest_matches(&frozen(0, 0, &[]), &returned(0, 0, &[])));
    }

    #[test]
    fn cod_must_be_zero_and_readable() {
        let sent = frozen(0, 101, &["77"]);
        assert!(!returned_manifest_matches(&sent, &returned(0, 101, &[Some("77")])));
        assert!(!returned_manifest_matches(&sent, &returned(0, 1, &[Some("77")])));
        let mut unread = returned(0, 0, &[Some("77")]);
        unread.cod = None;
        assert!(!returned_manifest_matches(&sent, &unread));
        // 原发送的 COD 读不出同样不成立。
        let mut frozen_unread = frozen(0, 101, &["77"]);
        frozen_unread.cod = None;
        assert!(!returned_manifest_matches(&frozen_unread, &returned(0, 0, &[Some("77")])));
    }

    #[test]
    fn credits_must_be_equal_and_readable() {
        let sent = frozen(0, 0, &["77"]);
        assert!(!returned_manifest_matches(&sent, &returned(5, 0, &[Some("77")])));
        let mut unread = returned(0, 0, &[Some("77")]);
        unread.credits = None;
        assert!(!returned_manifest_matches(&sent, &unread));
        let mut frozen_unread = frozen(0, 0, &["77"]);
        frozen_unread.credits = None;
        assert!(!returned_manifest_matches(&frozen_unread, &returned(0, 0, &[Some("77")])));
    }

    #[test]
    fn equipment_set_must_be_equal() {
        let sent = frozen(0, 0, &["77", "78"]);
        // 顺序无关。
        assert!(returned_manifest_matches(&sent, &returned(0, 0, &[Some("78"), Some("77")])));
        // 多一件、少一件、换一件。
        assert!(!returned_manifest_matches(
            &sent,
            &returned(0, 0, &[Some("77"), Some("78"), Some("79")])
        ));
        assert!(!returned_manifest_matches(&sent, &returned(0, 0, &[Some("77")])));
        assert!(!returned_manifest_matches(&sent, &returned(0, 0, &[Some("77"), Some("79")])));
        // 含没有规范 EID 的附件。
        assert!(!returned_manifest_matches(&sent, &returned(0, 0, &[Some("77"), None])));
        // 冻结的装备清单读不出。
        let mut unreadable = frozen(0, 0, &[]);
        unreadable.equipment_ids = None;
        assert!(!returned_manifest_matches(&unreadable, &returned(0, 0, &[Some("77")])));
    }
}
