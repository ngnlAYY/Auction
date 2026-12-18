//! 装备页面的 HTML 结构和属性提取；不推断名称语义、装备大类或交易资格。

use std::collections::BTreeMap;

use auction_application::mail::EquipmentSourceDetailCode as EquipmentParseError;
use auction_domain::valid_text;
use scraper::{ElementRef, Html, Selector};

use super::super::model::EquipmentStat;
use super::stats::normalize_stat_value;
use crate::clients::mooglemail::normalize_text;
use crate::html::static_selector;
use crate::safe_diagnostics;

/// 固定源码 selector 的借用集合；每个 selector 在各自调用点只解析一次，错误仍按页面结构
/// 错误返回，不缓存外部正文。
struct EquipmentSelectors {
    panel: &'static Selector,
    children: &'static Selector,
    header: &'static Selector,
    equipment: &'static Selector,
    main: &'static Selector,
    groups: &'static Selector,
}

fn equipment_selectors() -> Result<EquipmentSelectors, ()> {
    Ok(EquipmentSelectors {
        panel: static_selector!("equipment_fetch", "build_equipment_selectors", "div.showequip")?,
        children: static_selector!(
            "equipment_fetch",
            "build_equipment_selectors",
            "div.showequip > div"
        )?,
        header: static_selector!("equipment_fetch", "build_equipment_selectors", ".eqt")?,
        equipment: static_selector!("equipment_fetch", "build_equipment_selectors", ".eq")?,
        main: static_selector!("equipment_fetch", "build_equipment_selectors", ".eq > div")?,
        groups: static_selector!("equipment_fetch", "build_equipment_selectors", ".ex, .ep")?,
    })
}

/// HTML 提供的原始字段，身份语义与 header 状态由独立模块校验。
pub(super) struct EquipmentPageFields {
    pub(super) name: String,
    pub(super) header: String,
    pub(super) stats: BTreeMap<String, EquipmentStat>,
}

pub(super) fn extract_equipment_page(
    body: &[u8],
) -> Result<EquipmentPageFields, EquipmentParseError> {
    let document = std::str::from_utf8(body).map_err(safe_diagnostics::warn_map(
        "equipment_fetch",
        "decode_equipment_page",
        || EquipmentParseError::PageStructure,
    ))?;
    let document = Html::parse_document(document);
    let selectors = equipment_selectors().map_err(safe_diagnostics::error_map(
        "equipment_fetch",
        "read_equipment_selectors",
        || EquipmentParseError::PageStructure,
    ))?;
    let mut panels = document.select(selectors.panel);
    let panel = panels.next().ok_or(EquipmentParseError::PageStructure)?;
    if panels.next().is_some() {
        return Err(EquipmentParseError::PageStructure);
    }
    let mut children = panel.select(selectors.children);
    let name_element = children.next().ok_or(EquipmentParseError::PageStructure)?;
    let details = children.next().ok_or(EquipmentParseError::PageStructure)?;
    let name = element_text(name_element);
    if !valid_text(&name, 512) {
        return Err(EquipmentParseError::InvalidName);
    }
    let mut headers = details.select(selectors.header);
    let header = headers.next().ok_or(EquipmentParseError::PageStructure)?;
    if headers.next().is_some() {
        return Err(EquipmentParseError::PageStructure);
    }
    let header = element_text(header);
    let stats = parse_stats(details, &selectors)?;
    Ok(EquipmentPageFields { name, header, stats })
}

fn parse_stats(
    panel: ElementRef<'_>,
    selectors: &EquipmentSelectors,
) -> Result<BTreeMap<String, EquipmentStat>, EquipmentParseError> {
    if !panel.value().classes().any(|class| class == "eq")
        && panel.select(selectors.equipment).next().is_none()
    {
        return Err(EquipmentParseError::PageStructure);
    }
    let mut stats = BTreeMap::new();
    // 主属性只允许来自 `.eq` 的直接子项；`.ex`/`.ep` 内的 title 属于分组属性，必须由
    // 下方行解析器处理，否则会把 `Attack Accuracy +32.16` 误当成值在前的主属性。
    for element in panel.select(selectors.main) {
        if element.value().classes().any(|class| matches!(class, "ex" | "ep")) {
            continue;
        }
        let text = stat_value_text(element);
        let title = element.value().attr("title");
        // 普通说明或锻造提示可有自己的 title；只有 Base 声明或值在前的文本才是主属性。
        // 已识别主属性缺失/损坏 Base 不能被当成可选说明静默丢弃。
        if !declares_base(title) && !starts_stat_value(&text) {
            continue;
        }
        let base = title.and_then(parse_base).ok_or(EquipmentParseError::InvalidAttributes)?;
        let (name, value) = parse_main_stat(&text).ok_or(EquipmentParseError::InvalidAttributes)?;
        insert_stat(&mut stats, name, value, Some(base))?;
    }
    for group in panel.select(selectors.groups) {
        let mut rows = group.children().filter_map(ElementRef::wrap);
        let group_name = if group.value().classes().any(|class| class == "ep") {
            let heading = rows.next().ok_or(EquipmentParseError::InvalidAttributes)?;
            let name = element_text(heading);
            if heading.children().any(|child| ElementRef::wrap(child).is_some())
                || !valid_text(&name, 128)
                || declares_base(heading.value().attr("title"))
                || has_stat_marker(&name)
            {
                return Err(EquipmentParseError::InvalidAttributes);
            }
            Some(name)
        } else {
            None
        };
        for row in rows {
            let mut elements = row.children().filter_map(ElementRef::wrap);
            let name_element = elements.next();
            let value_element = elements.next();
            let title = row.value().attr("title");
            // 无分组说明可省略；分组标题之后的属性行不能缺列、单位或声明的 Base。
            if group_name.is_none()
                && value_element.is_none()
                && !declares_base(title)
                && !has_stat_marker(&element_text(row))
            {
                continue;
            }
            let (Some(name_element), Some(value_element)) = (name_element, value_element) else {
                return Err(EquipmentParseError::InvalidAttributes);
            };
            let unit_element = elements.next();
            if elements.next().is_some() {
                return Err(EquipmentParseError::InvalidAttributes);
            }
            let name = element_text(name_element);
            let value = normalize_stat_value(&stat_value_text(value_element))
                .ok_or(EquipmentParseError::InvalidAttributes)?;
            if let Some(unit_element) = unit_element {
                let unit = element_text(unit_element);
                if unit != "%" && unit != "x" {
                    return Err(EquipmentParseError::InvalidAttributes);
                }
            }
            let base = if declares_base(title) {
                Some(title.and_then(parse_base).ok_or(EquipmentParseError::InvalidAttributes)?)
            } else {
                None
            };
            // 元素名在法伤与减伤等分组内可重名；只有同一完整属性键重复才拒绝。
            let name = match &group_name {
                Some(group_name) => format!("{group_name} / {name}"),
                None => name,
            };
            insert_stat(&mut stats, name, value, base)?;
        }
    }
    if stats.is_empty() {
        return Err(EquipmentParseError::InvalidAttributes);
    }
    Ok(stats)
}

/// 元素内多个文本节点按空白分隔后再规范化；紧凑 HTML 的相邻 span 不能把名称与数值粘成一个词。
fn element_text(element: ElementRef<'_>) -> String {
    let mut joined = String::new();
    for text in element.text() {
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(text);
    }
    normalize_text(joined)
}

/// 数值字段可能把符号与数值拆成相邻文本节点（如 `+<span>43.16</span>` 或主属性
/// `+<span>885 Void Damage</span>`）；按原顺序直接拼接，不插入合成空格，否则合法数值会变成
/// `+ 43.16` / `+ 885 Void Damage` 被拒绝。标签字段仍由 [`element_text`] 分隔节点。
fn stat_value_text(element: ElementRef<'_>) -> String {
    normalize_text(element.text().collect::<String>())
}

fn declares_base(title: Option<&str>) -> bool {
    title.is_some_and(|title| title.trim().starts_with("Base:"))
}

fn has_stat_marker(text: &str) -> bool {
    text.split_whitespace().any(starts_stat_value)
}

fn starts_stat_value(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'+' | b'-'))
        && bytes.next().is_some_and(|byte| byte.is_ascii_digit() || byte == b'.')
}

fn insert_stat(
    stats: &mut BTreeMap<String, EquipmentStat>,
    name: String,
    value: String,
    base: Option<f64>,
) -> Result<(), EquipmentParseError> {
    if !valid_text(&name, 128) || stats.insert(name, EquipmentStat { value, base }).is_some() {
        return Err(EquipmentParseError::InvalidAttributes);
    }
    if stats.len() > 256 {
        return Err(EquipmentParseError::InvalidAttributes);
    }
    Ok(())
}

fn parse_main_stat(value: &str) -> Option<(String, String)> {
    let mut fields = value.splitn(2, char::is_whitespace);
    let raw_value = fields.next()?;
    let name = normalize_text(fields.next()?.to_owned());
    let normalized = normalize_stat_value(raw_value)?;
    if !normalized.starts_with('+') || !valid_text(&name, 128) {
        return None;
    }
    Some((name, normalized))
}

fn parse_base(value: &str) -> Option<f64> {
    let value = value.trim().strip_prefix("Base:")?.trim();
    let parsed = value.parse::<f64>().ok()?;
    parsed.is_finite().then_some(parsed).filter(|value| (0.0..=1_000_000.0).contains(value))
}

#[cfg(test)]
mod tests {
    use auction_application::mail::EquipmentSourceDetailCode as EquipmentParseError;

    use super::{
        declares_base, extract_equipment_page, has_stat_marker, parse_base, parse_main_stat,
        starts_stat_value,
    };

    fn page(inner: &str) -> Vec<u8> {
        format!("<html><body><div class=\"showequip\">{inner}</div></body></html>").into_bytes()
    }

    fn err(body: &[u8]) -> EquipmentParseError {
        match extract_equipment_page(body) {
            Err(error) => error,
            Ok(_) => panic!("应当失败"),
        }
    }

    #[test]
    fn extracts_main_and_grouped_stats() {
        let body = page(
            r#"<div>Peerless Axe</div><div><div class="eqt">Soulbound</div><div class="eq">
            <div title="Base: 12.5">+13.7 Attack Damage</div><div title="plain note">just text</div>
            <div class="ex"><div><span>Fire</span><span>+1,200</span><span>%</span></div></div>
            <div class="ep"><div>Mitigation</div><div title="Base: 3"><span>Fire</span><span>+2.5</span></div></div>
            </div></div>"#,
        );
        let fields = extract_equipment_page(&body).expect("解析");
        assert_eq!(fields.name, "Peerless Axe");
        assert_eq!(fields.header, "Soulbound");
        assert_eq!(fields.stats["Attack Damage"].value, "+13.7");
        assert_eq!(fields.stats["Attack Damage"].base, Some(12.5));
        assert_eq!(fields.stats["Fire"].value, "+1200");
        assert_eq!(fields.stats["Fire"].base, None);
        assert_eq!(fields.stats["Mitigation / Fire"].value, "+2.5");
        assert_eq!(fields.stats["Mitigation / Fire"].base, Some(3.0));
        assert_eq!(fields.stats.len(), 3);
    }

    #[test]
    fn extracts_values_split_across_nested_text_nodes() {
        let body = page(
            r#"<div>Legendary Radiant Phase Robe of Niflheim</div><div><div class="eqt">Cloth Armor &nbsp; &nbsp; Level 405 &nbsp; &nbsp; <span>Tradeable</span></div><div class="eq">
            <div class="ex">
              <div title="Base: 197"><div>Attack Accuracy</div><div>+<span>43.16</span></div></div>
              <div title="Base: 180"><div>Physical Mitigation</div><div>+<span>4.23</span></div><div> %</div></div>
              <div><div>Magic Damage</div><div>+<span>73.88</span></div></div>
            </div>
            <div class="ep ep1"><div>Spell Damage</div><div><div>Cold</div><div>+<span>59.82</span></div></div></div>
            <div class="ep ep3"><div>Primary Attributes</div><div title="Base: 177"><div>Agility</div><div>+<span>77.25</span></div></div></div>
            </div></div>"#,
        );
        let fields = extract_equipment_page(&body).expect("解析");
        assert_eq!(fields.name, "Legendary Radiant Phase Robe of Niflheim");
        assert_eq!(fields.header, "Cloth Armor Level 405 Tradeable");
        assert_eq!(fields.stats["Attack Accuracy"].value, "+43.16");
        assert_eq!(fields.stats["Attack Accuracy"].base, Some(197.0));
        assert_eq!(fields.stats["Physical Mitigation"].value, "+4.23");
        assert_eq!(fields.stats["Physical Mitigation"].base, Some(180.0));
        assert_eq!(fields.stats["Magic Damage"].value, "+73.88");
        assert_eq!(fields.stats["Magic Damage"].base, None);
        assert_eq!(fields.stats["Spell Damage / Cold"].value, "+59.82");
        assert_eq!(fields.stats["Primary Attributes / Agility"].value, "+77.25");
        assert_eq!(fields.stats["Primary Attributes / Agility"].base, Some(177.0));
        assert_eq!(fields.stats.len(), 5);
    }

    #[test]
    fn extracts_split_main_stat_from_weapon_page() {
        let body = page(
            r#"<div>Legendary Ethereal Willow Staff of the Curse-weaver</div><div>
            <div class="eq">
              <div class="eqt">Staff &nbsp; &nbsp; Level 427 &nbsp; &nbsp; <span>Tradeable</span></div>
              <div class="eqr"><span>Condition: 100%</span> &nbsp; &nbsp; <span>Energy: N/A</span></div>
              <div class="eqc">Burden: None &nbsp; &nbsp; Interference: None</div>
              <div><span>Ether Tap</span>: <span>39% chance (5 turns)</span></div>
              <div title="Base: 195">+<span>885 Void Damage</span></div>
              <div><span>Void Strike (50%)</span></div>
              <div class="ex">
                <div title="Base: 183"><div>Magic Damage</div><div>+<span>584.0</span></div></div>
                <div title="Base: 197"><div>Magic Accuracy</div><div>+<span>173.3</span></div></div>
                <div title="Base: 176"><div>Magic Crit Damage</div><div>+<span>0.22</span></div><div> x</div></div>
                <div title="Base: 180"><div>Counter-resist</div><div>+<span>11.10</span></div><div> %</div></div>
              </div>
              <div class="ep ep3"><div>Spell Damage</div>
                <div title="Base: 179"><div>Elec</div><div>+<span>21.83</span></div></div>
                <div title="Base: 189"><div>Wind</div><div>+<span>23.12</span></div></div>
                <div title="Base: 182"><div>Dark</div><div>+<span>46.14</span></div></div>
              </div>
              <div class="ep ep3"><div>Proficiency</div>
                <div title="Base: 196"><div>Elemental</div><div>+<span>79.69</span></div></div>
                <div title="Base: 194"><div>Forbidden</div><div>+<span>78.92</span></div></div>
                <div title="Base: 184"><div>Deprecating</div><div>+<span>242.5</span></div></div>
              </div>
              <div class="ep ep2"><div>Primary Attributes</div>
                <div title="Base: 172"><div>Intelligence</div><div>+<span>52.72</span></div></div>
                <div title="Base: 182"><div>Wisdom</div><div>+<span>84.47</span></div></div>
              </div>
            </div></div>"#,
        );
        let fields = extract_equipment_page(&body).expect("解析");
        assert_eq!(fields.name, "Legendary Ethereal Willow Staff of the Curse-weaver");
        assert_eq!(fields.header, "Staff Level 427 Tradeable");
        assert_eq!(fields.stats["Void Damage"].value, "+885");
        assert_eq!(fields.stats["Void Damage"].base, Some(195.0));
        assert_eq!(fields.stats["Magic Damage"].value, "+584.0");
        assert_eq!(fields.stats["Magic Crit Damage"].value, "+0.22");
        assert_eq!(fields.stats["Magic Crit Damage"].base, Some(176.0));
        assert_eq!(fields.stats["Counter-resist"].value, "+11.10");
        assert_eq!(fields.stats["Spell Damage / Elec"].value, "+21.83");
        assert_eq!(fields.stats["Proficiency / Deprecating"].value, "+242.5");
        assert_eq!(fields.stats["Primary Attributes / Wisdom"].value, "+84.47");
        assert_eq!(fields.stats.len(), 13);
    }

    #[test]
    fn rejects_malformed_pages_fail_closed() {
        let ok_details = r#"<div><div class="eqt">H</div><div class="eq"><div title="Base: 1">+1 A</div></div></div>"#;
        let cases: Vec<(Vec<u8>, EquipmentParseError)> = vec![
            (vec![0xff, 0xfe], EquipmentParseError::PageStructure),
            (b"<html></html>".to_vec(), EquipmentParseError::PageStructure),
            (page("<div>Name</div>"), EquipmentParseError::PageStructure),
            (page(&format!("<div></div>{ok_details}")), EquipmentParseError::InvalidName),
            (
                format!("<div class=\"showequip\"><div>N</div>{ok_details}</div><div class=\"showequip\"></div>")
                    .into_bytes(),
                EquipmentParseError::PageStructure,
            ),
            (
                page(r#"<div>N</div><div><div class="eq"><div title="Base: 1">+1 A</div></div></div>"#),
                EquipmentParseError::PageStructure,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">a</div><div class="eqt">b</div><div class="eq"></div></div>"#),
                EquipmentParseError::PageStructure,
            ),
            (page(r#"<div>N</div><div><div class="eqt">H</div><p>x</p></div>"#), EquipmentParseError::PageStructure),
            // 缺失或损坏的 Base、空属性集、重复键、坏单位、分组缺列
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div>+1 A</div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div title="Base: x">+1 A</div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div title="note">hi</div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div title="Base: 1">+1 A</div><div title="Base: 2">+2 A</div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div class="ex"><div><span>F</span><span>+1</span><span>z</span></div></div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div class="ex"><div><span>F</span><span>+1</span><span>%</span><span>%</span></div></div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div class="ex"><div title="Base: 1"><span>F</span></div></div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div class="ex"><div><span>F</span><span>1</span></div></div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            // ep 分组：缺标题、标题含子元素/Base/数值标记
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div class="ep"></div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div class="ep"><div><b>G</b></div><div><span>F</span><span>+1</span></div></div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
            (
                page(r#"<div>N</div><div><div class="eqt">H</div><div class="eq"><div class="ep"><div>G +1</div><div><span>F</span><span>+1</span></div></div></div></div>"#),
                EquipmentParseError::InvalidAttributes,
            ),
        ];
        for (index, (body, expected)) in cases.iter().enumerate() {
            assert_eq!(&err(body), expected, "case {index}");
        }
    }

    #[test]
    fn stat_helpers_classify_text() {
        assert!(declares_base(Some("  Base: 1")));
        assert!(!declares_base(Some("note")) && !declares_base(None));
        for (text, expected) in
            [("+1", true), ("-.5", true), ("+", false), ("+a", false), ("1", false), ("", false)]
        {
            assert_eq!(starts_stat_value(text), expected, "{text}");
        }
        assert!(has_stat_marker("Attack +3 x") && !has_stat_marker("Attack"));
        assert_eq!(parse_main_stat("+1,000 Max HP"), Some(("Max HP".into(), "+1000".into())));
        for bad in ["-5 A", "+5", "5 A", "+x A"] {
            assert_eq!(parse_main_stat(bad), None, "{bad}");
        }
        assert_eq!(parse_base(" Base: 2.5 "), Some(2.5));
        for bad in ["2.5", "Base: -1", "Base: 1000001", "Base: NaN", "Base: inf", "Base:"] {
            assert_eq!(parse_base(bad), None, "{bad}");
        }
    }
}
