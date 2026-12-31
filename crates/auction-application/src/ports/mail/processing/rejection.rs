//! 装备投稿整封退回时写入拒收说明的原因闭集。

auction_domain::closed_enum! {
    [all, parse = from_code]
    /// 装备投稿被整封退回的原因闭集。
    ///
    /// 过滤器、起拍价解析与入站处理器只产出本枚举，入队时经 [`Self::as_str`] 写成
    /// `auction_equipment_rejected` 说明信的 `result_code` 与入站决定的 `reason_code`；通知模板表
    /// 的结果码闭集由 [`Self::ALL`] 派生，发送端按本枚举穷举渲染说明文案，原因与持久化值只在此
    /// 声明一处。持久化值逐字不可改写；只追加不删除，已入队的历史结果码仍需被发送前解码与资产
    /// 冲突排除识别。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum EquipmentRejectionReason {
        /// 装备来源明确无效、读回身份不符或快照未通过校验；与说明信模板同名的通用原因。
        Unverified => "auction_equipment_rejected",
        /// 起拍价指令无法解析，或默认价、附件数量、附件 ID 不合法。
        StartPriceInvalid => "start_price_invalid",
        /// 已不再产生，保留给历史投递。
        StartPriceMissing => "start_price_missing",
        /// 同一附件出现多条起拍价指令。
        StartPriceDuplicate => "start_price_duplicate",
        /// 指令中的装备 key 与附件不符。
        StartPriceIdentityMismatch => "start_price_identity_mismatch",
        /// 指令引用了未随信附带的装备。
        StartPriceAttachmentNotFound => "start_price_attachment_not_found",
        /// 品质不满足硬性门槛（含早鸟窗口的品质列表）。
        QualityNotAllowed => "quality_not_allowed",
        PrefixNotAllowed => "prefix_not_allowed",
        SuffixNotAllowed => "suffix_not_allowed",
        CategoryNotAllowed => "category_not_allowed",
        EquipmentTypeNotAllowed => "equipment_type_not_allowed",
        /// 等级缺失或超出配置的上下限。
        LevelNotAllowed => "level_not_allowed",
        /// 外部装备 ID 已登记且不满足复用条件。
        EquipmentConflict => "auction_equipment_conflict",
        /// 装备属性不是过滤器能识别的结构。
        AttributesInvalid => "attributes_invalid",
        /// 收件目标在新赛季开始前拒收装备。
        SeasonIntakeClosed => "season_intake_closed",
        TradeableRequired => "tradeable_required",
        /// 发件账号在录入事务内处于黑名单。
        SellerBlacklisted => "seller_blacklisted",
        /// 世界当前没有接收投稿的场次（如唯一的 Draft 已取消且未建立后继）。
        IntakeUnavailable => "auction_intake_unavailable",
    }
}

/// 拒收说明信点名的一件装备；字段都来自本封来信或其装备页，不含装备 key。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedEquipment {
    pub external_equipment_id: String,
    /// 装备页没有读出来时未知，说明信只写编号。
    pub name: Option<String>,
}

/// 说明信最多逐件列出的数量，超出部分只写件数，避免超长来信撑大正文。
const MAX_LISTED_EQUIPMENT: usize = 20;

/// 说明信里单个名称的字节上限；真实装备名远短于此，超长时只写编号。
const MAX_LISTED_NAME_BYTES: usize = 128;

impl EquipmentRejectionReason {
    /// 说明信附带的装备清单；没有可点名的装备时为 `None`。
    ///
    /// 清单在入队时冻结进投递载荷，重发与 Sent 核对都读同一份文本。再次上拍不合格的装备一次列全；
    /// 其他原因的检查在第一件不合格处停止，标题如实说明，避免卖家误以为其余装备都已通过。
    pub fn equipment_detail(self, equipment: &[RejectedEquipment]) -> Option<String> {
        if equipment.is_empty() {
            return None;
        }
        let mut lines = vec![
            if self == Self::EquipmentConflict {
                "Items that cannot be accepted:"
            } else {
                "First item that did not pass (checking stopped there):"
            }
            .to_owned(),
        ];
        lines.extend(equipment.iter().take(MAX_LISTED_EQUIPMENT).map(|item| {
            match item.name.as_deref().filter(|name| printable_name(name)) {
                Some(name) => format!("- {name} (equipment ID {})", item.external_equipment_id),
                None => format!("- Equipment ID {}", item.external_equipment_id),
            }
        }));
        let remaining = equipment.len().saturating_sub(MAX_LISTED_EQUIPMENT);
        if remaining > 0 {
            lines.push(format!("- and {remaining} more"));
        }
        Some(lines.join("\n"))
    }
}

/// 名称可以原样写进游戏邮件：可见 ASCII 与空格，且不含会被当成标记的括号；否则只写编号。
fn printable_name(name: &str) -> bool {
    auction_domain::valid_text(name, MAX_LISTED_NAME_BYTES)
        && name.chars().all(|character| {
            (character.is_ascii_graphic() || character == ' ')
                && !matches!(character, '[' | ']' | '<' | '>')
        })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{EquipmentRejectionReason, RejectedEquipment};
    use crate::ports::mail::valid_notification_body;

    fn rejected(external_equipment_id: &str, name: Option<&str>) -> RejectedEquipment {
        RejectedEquipment {
            external_equipment_id: external_equipment_id.to_owned(),
            name: name.map(str::to_owned),
        }
    }

    /// 清单写明名称与编号；名称未知或含标记字符时只写编号，正文始终满足冻结正文的格式。
    #[test]
    fn equipment_detail_names_each_item() {
        let conflict = EquipmentRejectionReason::EquipmentConflict
            .equipment_detail(&[
                rejected("900000001", Some("Legendary Ethereal Great Mace of the Vampire")),
                rejected("900000002", None),
                rejected("900000003", Some("[url]x[/url]")),
            ])
            .expect("有装备就有清单");
        assert_eq!(
            conflict,
            "Items that cannot be accepted:\n\
             - Legendary Ethereal Great Mace of the Vampire (equipment ID 900000001)\n\
             - Equipment ID 900000002\n\
             - Equipment ID 900000003"
        );
        let first = EquipmentRejectionReason::QualityNotAllowed
            .equipment_detail(&[rejected("900000001", Some("Superior Rapier"))])
            .expect("有装备就有清单");
        assert!(first.starts_with("First item that did not pass"), "{first}");
        for detail in [conflict, first] {
            assert!(valid_notification_body(Some(&detail)), "{detail}");
        }
        assert_eq!(EquipmentRejectionReason::SellerBlacklisted.equipment_detail(&[]), None);
    }

    #[test]
    fn equipment_detail_is_bounded() {
        let name = "A".repeat(128);
        let equipment = (0..1000)
            .map(|index| rejected(&(900_000_000 + index).to_string(), Some(&name)))
            .collect::<Vec<_>>();
        let detail = EquipmentRejectionReason::EquipmentConflict
            .equipment_detail(&equipment)
            .expect("有装备就有清单");
        assert!(detail.ends_with("- and 980 more"), "{detail}");
        assert!(valid_notification_body(Some(&detail)));
    }

    /// 持久化值逐字固定：线上已有 `auction_equipment_conflict`、`auction_equipment_rejected`、
    /// `start_price_attachment_not_found` 与 `start_price_invalid` 的历史行，改名会让它们无法识别。
    #[test]
    fn persisted_codes_are_frozen_in_order() {
        assert_eq!(
            EquipmentRejectionReason::ALL.map(EquipmentRejectionReason::as_str),
            [
                "auction_equipment_rejected",
                "start_price_invalid",
                "start_price_missing",
                "start_price_duplicate",
                "start_price_identity_mismatch",
                "start_price_attachment_not_found",
                "quality_not_allowed",
                "prefix_not_allowed",
                "suffix_not_allowed",
                "category_not_allowed",
                "equipment_type_not_allowed",
                "level_not_allowed",
                "auction_equipment_conflict",
                "attributes_invalid",
                "season_intake_closed",
                "tradeable_required",
                "seller_blacklisted",
                "auction_intake_unavailable",
            ]
        );
    }

    #[test]
    fn codes_round_trip_and_stay_within_the_text_bound() {
        let codes = EquipmentRejectionReason::ALL
            .into_iter()
            .map(EquipmentRejectionReason::as_str)
            .collect::<HashSet<_>>();
        assert_eq!(codes.len(), EquipmentRejectionReason::ALL.len(), "结果码不得重复");
        for reason in EquipmentRejectionReason::ALL {
            assert_eq!(EquipmentRejectionReason::from_code(reason.as_str()), Some(reason));
            assert!(auction_domain::valid_text(reason.as_str(), 256), "{reason:?}");
        }
        for unknown in ["", "unknown_reason", "Quality_Not_Allowed", "quality_not_allowed "] {
            assert_eq!(EquipmentRejectionReason::from_code(unknown), None, "{unknown}");
        }
    }
}
