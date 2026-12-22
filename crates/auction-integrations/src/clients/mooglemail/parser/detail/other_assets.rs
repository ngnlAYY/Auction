//! 收件详情附件清单中“既非装备也非 Credits”的条目认定。
//!
//! 仓库没有真实的带道具、材料或 Hath 的收件详情夹具：形态按撰写页的道具钩子与装备、Credits 条目的
//! 同构布局推断，只认下面两种闭集。推断不成立时条目仍是协议漂移，整页失败关闭（不变量 6）；认定
//! 结果只用于整封退回，不授权领取，也不参与任何金额或装备身份判断。

use super::parse_canonical_credits;
use crate::clients::mooglemail::protocol::valid_line;

/// 撰写页真实夹具中道具条目的两种悬停钩子：前者用于消耗品，后者用于材料、战利品与护符。
const ITEM_HOOKS: [&str; 2] = ["common.show_itemc_box(", "common.show_itemr_box("];

/// 条目是否确定为其他资产：带道具钩子，或无钩子但文本是 `<数量>x <名称>`、`<数量> Hath`。
///
/// 无钩子的裸名称可能是钩子改版后的装备，不完整的 Credits 文本可能是金额改版，两者都不得当作
/// 其他资产吞掉；钩子不是道具钩子时同理。
pub(super) fn is_other_asset(hook: Option<&str>, text: &str) -> bool {
    if !valid_line(text, 512, false) || text.to_ascii_lowercase().contains("credits") {
        return false;
    }
    if let Some(hook) = hook {
        let hook = hook.trim_start();
        return ITEM_HOOKS.iter().any(|prefix| hook.starts_with(prefix))
            && !hook.contains("equips.set(");
    }
    let Some((amount, name)) = text.split_once(' ') else { return false };
    let amount = match amount.strip_suffix('x') {
        Some(amount) => amount,
        None if name == "Hath" => amount,
        None => return false,
    };
    !name.is_empty() && parse_canonical_credits(amount).is_some_and(|amount| amount > 0)
}

#[cfg(test)]
mod tests {
    use super::is_other_asset;

    #[test]
    fn only_item_hooks_and_counted_text_are_other_assets() {
        let hook = "common.show_itemc_box(10,-40,'item',this,'left',11191)";
        assert!(is_other_asset(Some(hook), "Health Draught"));
        let material = concat!(
            "common.show_itemr_box(10,-40,'item',this,'left','High-Grade Metals',",
            "'Some materials scavenged from fallen adventurers by a monster.','Material')"
        );
        assert!(is_other_asset(Some(material), "High-Grade Metals"));
        for text in ["5x Health Potion", "1,000x Low-Grade Metals", "3 Hath", "3x Hath"] {
            assert!(is_other_asset(None, text), "{text}");
        }
        for (hook, text) in [
            (None, "Fixture Blade"),
            (None, "0x Health Potion"),
            (None, "05x Health Potion"),
            (None, "5 Health Potion"),
            (None, "5x"),
            (None, "Hath"),
            (None, "1,00 Credits"),
            (None, "5x Bonus credits"),
            (None, ""),
            (Some(hook), ""),
            (Some("equips.set(1)"), "Fixture Blade"),
            (Some("common.show_popup_box(1)"), "Fixture Blade"),
            (Some("common.show_itemr_box(1);equips.set(1)"), "Fixture Blade"),
        ] {
            assert!(!is_other_asset(hook, text), "{hook:?} {text}");
        }
    }
}
