//! 组合 HTML 提取、领域名称识别和 header 状态，保持来源大类交叉校验。

use auction_application::consignment::MailEquipmentTradeStatus;
use auction_application::mail::EquipmentSourceDetailCode as EquipmentParseError;

use super::super::model::EquipmentFacts;
use super::header::{EquipmentTradeStatus, parse_header};
use super::html::extract_equipment_page;
use super::identity::parse_identity;

pub(crate) fn parse_equipment_page(
    body: &[u8],
    external_equipment_id: &str,
) -> Result<EquipmentFacts, EquipmentParseError> {
    parse_with_status(body, external_equipment_id).map(|(facts, _)| facts)
}

/// 寄件收件用的三态交易状态；页面其余内容按同一解析器校验，“没有标记”与“不可交易”分开。
pub(crate) fn parse_equipment_trade_status(
    body: &[u8],
    external_equipment_id: &str,
) -> Result<MailEquipmentTradeStatus, EquipmentParseError> {
    parse_with_status(body, external_equipment_id).map(|(_, status)| match status {
        EquipmentTradeStatus::Tradeable => MailEquipmentTradeStatus::Tradeable,
        EquipmentTradeStatus::Soulbound => MailEquipmentTradeStatus::Soulbound,
        EquipmentTradeStatus::Unspecified => MailEquipmentTradeStatus::Unspecified,
    })
}

fn parse_with_status(
    body: &[u8],
    external_equipment_id: &str,
) -> Result<(EquipmentFacts, EquipmentTradeStatus), EquipmentParseError> {
    let fields = extract_equipment_page(body)?;
    let header = parse_header(&fields.header)?;
    let identity = parse_identity(&fields.name)?;
    if identity.category != header.category {
        return Err(EquipmentParseError::CategoryMismatch);
    }
    let facts = EquipmentFacts {
        external_equipment_id: external_equipment_id.to_owned(),
        name: fields.name,
        category: header.category.as_str().to_owned(),
        // 快照的历史 type 字段仍保存完整基础名，领域种类和护甲部位在名称解析中独立存在。
        base_name: identity.kind.name,
        quality: identity.quality,
        prefix: identity.prefix,
        suffix: identity.suffix,
        level: header.level,
        tradeable: header.trade_status.is_tradeable(),
        stats: fields.stats,
    };
    Ok((facts, header.trade_status))
}

#[cfg(test)]
mod tests {
    use auction_application::consignment::MailEquipmentTradeStatus;

    use super::parse_equipment_trade_status;

    /// “页面没有交易状态标记”不得并入“不可交易”：后者会触发不可逆退件。
    #[test]
    fn trade_status_keeps_missing_marker_apart_from_soulbound() {
        for (marker, expected) in [
            ("Tradeable", MailEquipmentTradeStatus::Tradeable),
            ("Soulbound", MailEquipmentTradeStatus::Soulbound),
            ("", MailEquipmentTradeStatus::Unspecified),
        ] {
            let body = format!(
                r#"<html><body><div class="showequip"><div>Legendary Radiant Phase Robe of Niflheim</div><div><div class="eqt">Cloth Armor Level 405 {marker}</div><div class="eq"><div class="ex"><div title="Base: 197"><div>Attack Accuracy</div><div>+<span>43.16</span></div></div></div></div></div></div></body></html>"#
            );
            assert_eq!(
                parse_equipment_trade_status(body.as_bytes(), "1"),
                Ok(expected),
                "{marker}"
            );
        }
    }
}
