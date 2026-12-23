//! 预览阻断项的类别与三种对账意图的有效集合。
//!
//! 三种写操作需要证明的事情不同：首次开户与追加额度会写 opening 来源，须证明新额度不来自别人
//! 的钱；零额复核不发行、不划拨，只把状态写回 `ready`，前提与现金门相同。在途收款只挡首次开户：
//! 追加额度逐笔按面额预留并登记，零额复核不挡。类别在阻断项产生时给出，不靠事后解析字符串。
//! 没有列入其他类别的阻断一律归 `Proof`，新增的阻断默认挡住写来源的对账（不变量 6）。

use std::collections::BTreeMap;

use auction_application::settlement::FundingBlocks;

/// 阻断项类别；声明顺序即严格程度，同一阻断项被多处给出时取靠前的一类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum BlockerClass {
    /// 账户结构或数据完整性冲突、未知的资金占用：任何对账都拒绝。
    Structural,
    /// 责任或外部结果未证明：拒绝写来源的对账，不拒绝零额复核。
    Proof,
    /// 写来源会打破其归属证明的在途成交（边界链完整的未认证寄售成交）。
    Attribution,
    /// 已外发未入账的拍卖 COD 及其召回派生项：只挡首次开户。追加额度不挡，逐笔按面额预留并登记；
    /// 零额复核不挡。
    Collection,
    /// 只在首次开户时成立的旧责任前提。
    Opening,
}

impl BlockerClass {
    /// 已有账户追加额度是否被这一类阻断。
    ///
    /// 在途收款不挡：它的面额计入预留，从观察现金里先扣出，并与新来源同事务登记为收款预留事实；
    /// COD 实收的寄出边界只对有这条事实的付款放行，其余付款仍被最近一次 opening 来源挡住
    /// （不变量 6）。
    pub(super) fn blocks_add_funds(self) -> bool {
        matches!(self, Self::Structural | Self::Proof | Self::Attribution)
    }

    /// 已有账户零额复核是否被这一类阻断：正向清单，只有结构类。
    pub(super) fn blocks_reverify(self) -> bool {
        matches!(self, Self::Structural)
    }
}

/// 带类别的阻断项收集器；按阻断码去重并保持字典序。
#[derive(Default)]
pub(super) struct Blockers {
    entries: BTreeMap<String, BlockerClass>,
}

impl Blockers {
    pub(super) fn push(&mut self, class: BlockerClass, code: String) {
        self.entries
            .entry(code)
            .and_modify(|current| *current = (*current).min(class))
            .or_insert(class);
    }

    /// 返回首次开户的全集与已有账户两种意图的有效集合，三者都已排序去重。
    pub(super) fn finish(self) -> (Vec<String>, FundingBlocks) {
        let mut blocks = FundingBlocks::default();
        let mut open = Vec::with_capacity(self.entries.len());
        for (code, class) in self.entries {
            if class.blocks_add_funds() {
                blocks.add_funds.push(code.clone());
            }
            if class.blocks_reverify() {
                blocks.reverify.push(code.clone());
            }
            open.push(code);
        }
        (open, blocks)
    }
}

#[cfg(test)]
mod tests {
    use super::{BlockerClass, Blockers};

    /// 类别 × 三种意图的有效集合：首次开户全挡；追加额度不挡在途收款与 opening；
    /// 零额复核只挡 structural。
    #[test]
    fn effective_sets_follow_the_class_table() {
        let table = [
            (BlockerClass::Structural, "funding_outcome_unknown", true, true),
            (BlockerClass::Proof, "delivery:\"d1\":outcome_unknown", true, false),
            (BlockerClass::Attribution, "consignment_sale:c1:uncertified", true, false),
            (BlockerClass::Collection, "lot:\"l1\":payment_collection_unclosed", false, false),
            (BlockerClass::Opening, "lot:\"l2\":legacy_seller_unsettled", false, false),
        ];
        let mut blockers = Blockers::default();
        for (class, code, _, _) in table {
            blockers.push(class, code.to_owned());
        }
        let (open, blocks) = blockers.finish();
        let mut every: Vec<_> = table.iter().map(|row| row.1.to_owned()).collect();
        every.sort();
        assert_eq!(open, every, "首次开户看全集");
        for (class, code, add_funds, reverify) in table {
            assert_eq!(class.blocks_add_funds(), add_funds, "{class:?}");
            assert_eq!(class.blocks_reverify(), reverify, "{class:?}");
            assert_eq!(blocks.add_funds.iter().any(|item| item == code), add_funds, "{code}");
            assert_eq!(blocks.reverify.iter().any(|item| item == code), reverify, "{code}");
        }
        assert!(blocks.add_funds.is_sorted() && blocks.reverify.is_sorted());
    }

    /// 同一阻断码被多处给出时去重，并取更严的一类，与给出顺序无关。
    #[test]
    fn duplicate_codes_keep_the_strictest_class() {
        for order in [
            [BlockerClass::Collection, BlockerClass::Proof],
            [BlockerClass::Proof, BlockerClass::Collection],
        ] {
            let mut blockers = Blockers::default();
            for class in order {
                blockers.push(class, "lot:\"l1\":recovery_blocked".to_owned());
            }
            blockers.push(BlockerClass::Structural, "funding_outcome_unknown".to_owned());
            blockers.push(BlockerClass::Structural, "funding_outcome_unknown".to_owned());
            let (open, blocks) = blockers.finish();
            assert_eq!(open.len(), 2);
            assert_eq!(blocks.add_funds.len(), 2, "降级不得发生：{order:?}");
            assert_eq!(blocks.reverify, vec!["funding_outcome_unknown".to_owned()]);
        }
    }
}
