//! MoogleMail HTML/JavaScript 中的装备 key 提取与严格 JSON 访问。

use std::collections::{HashMap, HashSet};

use scraper::Html;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserializer, de};

use super::executable_javascript;
use crate::clients::mooglemail::parser::{JsonText, detail_error, read_selector};
use crate::clients::mooglemail::protocol::{MoogleMailEquipmentKey, valid_hex_key};
use crate::clients::mooglemail::{
    MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation, MoogleMailWorld,
};
use crate::safe_diagnostics;

pub(crate) fn equipment_keys(
    document: &Html,
    body: &str,
    wanted: &HashSet<String>,
    world: MoogleMailWorld,
) -> Result<HashMap<String, MoogleMailEquipmentKey>, MoogleMailError> {
    let keys = equipment_keys_partial(document, body, wanted, world)?;
    if keys.len() != wanted.len() || wanted.iter().any(|id| !keys.contains_key(id)) {
        return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
    }
    Ok(keys)
}

/// 与 [`equipment_keys`] 相同的单次扫描，但允许个别附件读不出 key：缺失项由调用方标记未判，
/// 避免为每个缺失 ID 重扫整段正文与全部脚本（正文与附件数都由对方控制，扫描量会线性放大）。
pub(crate) fn equipment_keys_partial(
    document: &Html,
    body: &str,
    wanted: &HashSet<String>,
    world: MoogleMailWorld,
) -> Result<HashMap<String, MoogleMailEquipmentKey>, MoogleMailError> {
    let mut keys = body_equipment_keys(body, wanted);
    let mut script_keys = HashMap::new();
    let script_selector = read_selector!("script", MoogleMailOperation::Detail, world)?;
    for script in document.select(script_selector) {
        let source = script.text().collect::<String>();
        let Some(masked) = executable_javascript(&source) else {
            return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
        };
        // 只解析目标字段所属的最内层对象；外层 JavaScript 函数体不是 JSON。
        // 目标位置按遮罩后的括号栈定位，字段和对象仍由严格 JSON 解码器验证。
        for start in equipment_root_candidates(&source, &masked, wanted) {
            let candidate = &source[start..];
            let (found, saw_wanted) = decode_equipment_root(candidate, wanted).map_err(
                safe_diagnostics::warn_map_world(
                    "mooglemail_read",
                    "decode_equipment_script",
                    world.as_str(),
                    || detail_error(world, MoogleMailErrorCategory::ProtocolDrift),
                ),
            )?;
            if !saw_wanted {
                continue;
            }
            for (equipment_id, key) in found {
                // 同一 key 的重复声明是同一事实；只有矛盾值失败关闭。
                if script_keys
                    .insert(equipment_id, key.clone())
                    .is_some_and(|previous| previous != key)
                {
                    return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
                }
            }
        }
    }
    // 脚本 key 是站点事实，覆盖与之不一致的正文提示；缺脚本 key 时才退回正文唯一 key。
    // 不一致是发件人改写链接的信号：读取不再失败，只留一条不含 key 的脱敏诊断。
    let body_contradicts_script = script_keys
        .iter()
        .any(|(equipment_id, key)| keys.get(equipment_id).is_some_and(|body_key| body_key != key));
    if body_contradicts_script {
        safe_diagnostics::warn_world(
            "mooglemail_read",
            "body_equipment_key_mismatch",
            &detail_error(world, MoogleMailErrorCategory::IdentityMismatch),
            world.as_str(),
        );
    }
    keys.extend(script_keys);
    Ok(keys)
}

/// 正文链接 key 只是发件人可控的提示，页面脚本里的 key 才是站点给出的事实。
/// 保护的不变量：发件人构造的畸形、重复或矛盾的 /equip 链接不得使整页读取失败
/// （否则一封信即可卡死该世界全部收件）；无效链接一律忽略，身份由业务层按脚本 key 校验。
pub(crate) fn body_equipment_keys(
    body: &str,
    wanted: &HashSet<String>,
) -> HashMap<String, MoogleMailEquipmentKey> {
    // 同一 ID 的正文 key 互相矛盾时记为 None，之后再出现也不会把它加回。
    let mut seen: HashMap<String, Option<MoogleMailEquipmentKey>> = HashMap::new();
    // 没有装备附件时无需扫描正文。
    if wanted.is_empty() {
        return HashMap::new();
    }
    let mut offset = 0;
    while let Some(relative) = body[offset..].find("/equip/") {
        let start = offset + relative + "/equip/".len();
        let mut index = start;
        while body.as_bytes().get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start || body.as_bytes().get(index) != Some(&b'/') {
            offset = start;
            continue;
        }
        let equipment_id = &body[start..index];
        let key_start = index + 1;
        if !wanted.contains(equipment_id) {
            offset = key_start;
            continue;
        }
        let key_end = key_start.saturating_add(10);
        // 邮件正文允许 Unicode；固定长度 key 必须先验证切片边界，不能因无效链接使 Worker panic。
        let key = body
            .get(key_start..key_end)
            .filter(|value| valid_hex_key(value))
            .filter(|_| !body.as_bytes().get(key_end).is_some_and(u8::is_ascii_hexdigit))
            .and_then(MoogleMailEquipmentKey::new);
        let Some(key) = key else {
            offset = key_start;
            continue;
        };
        match seen.get_mut(equipment_id) {
            Some(existing) => {
                if existing.as_ref() != Some(&key) {
                    *existing = None;
                }
            }
            None => {
                seen.insert(equipment_id.to_owned(), Some(key));
            }
        }
        offset = key_end;
    }
    seen.into_iter().filter_map(|(id, key)| key.map(|key| (id, key))).collect()
}

fn equipment_root_candidates(source: &str, masked: &str, wanted: &HashSet<String>) -> Vec<usize> {
    let source_bytes = source.as_bytes();
    let masked_bytes = masked.as_bytes();
    let mut open_braces = Vec::new();
    let mut candidates = Vec::new();
    for (start, masked_byte) in masked_bytes.iter().copied().enumerate() {
        match masked_byte {
            b'{' => open_braces.push(start),
            b'}' => {
                open_braces.pop();
            }
            _ if source_bytes[start] == b'"' => {
                let mut end = start + 1;
                while source_bytes.get(end).is_some_and(u8::is_ascii_digit) {
                    end += 1;
                }
                if end == start + 1 || source_bytes.get(end) != Some(&b'"') {
                    continue;
                }
                let Some(id) = source.get(start + 1..end) else { continue };
                if !wanted.contains(id) {
                    continue;
                }
                let mut colon = end + 1;
                while source_bytes.get(colon).is_some_and(u8::is_ascii_whitespace) {
                    colon += 1;
                }
                // 字符串和注释内的伪字段，其冒号也会被遮罩。
                if masked_bytes.get(colon) == Some(&b':')
                    && let Some(&object_start) = open_braces.last()
                {
                    candidates.push(object_start);
                }
            }
            _ => {}
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    candidates
}

pub(crate) fn decode_equipment_root(
    source: &str,
    wanted: &HashSet<String>,
) -> Result<(HashMap<String, MoogleMailEquipmentKey>, bool), ()> {
    let mut decoder = serde_json::Deserializer::from_str(source);
    decoder.deserialize_map(EquipmentRootVisitor { wanted }).map_err(safe_diagnostics::warn_map(
        "mooglemail_read",
        "decode_equipment_map",
        || (),
    ))
}

pub(crate) struct EquipmentRootVisitor<'a> {
    wanted: &'a HashSet<String>,
}

impl<'de> Visitor<'de> for EquipmentRootVisitor<'_> {
    type Value = (HashMap<String, MoogleMailEquipmentKey>, bool);

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MoogleMail equipment JSON object")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut keys = HashMap::new();
        while let Some(JsonText(name)) = map.next_key::<JsonText<'de>>()? {
            if self.wanted.contains(name.as_ref()) {
                if keys.contains_key(name.as_ref()) {
                    return Err(de::Error::custom("重复装备 JSON 字段"));
                }
                let item = map.next_value::<EquipmentJsonItem>()?;
                keys.insert(name.into_owned(), item.0);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        let saw_wanted = !keys.is_empty();
        Ok((keys, saw_wanted))
    }
}

pub(crate) struct EquipmentJsonItem(pub(crate) MoogleMailEquipmentKey);

pub(crate) struct EquipmentJsonItemVisitor;

impl<'de> Visitor<'de> for EquipmentJsonItemVisitor {
    type Value = EquipmentJsonItem;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("包含唯一 k 字段的装备对象")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut key = None;
        while let Some(JsonText(name)) = map.next_key::<JsonText<'de>>()? {
            if name == "k" {
                if key.is_some() {
                    return Err(de::Error::custom("重复装备 key 字段"));
                }
                let JsonText(value) = map.next_value::<JsonText<'de>>()?;
                key = Some(
                    MoogleMailEquipmentKey::new(&value)
                        .ok_or_else(|| de::Error::custom("装备 key 格式无效"))?,
                );
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        key.map(EquipmentJsonItem).ok_or_else(|| de::Error::custom("装备对象缺少 key 字段"))
    }
}

impl<'de> serde::Deserialize<'de> for EquipmentJsonItem {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(EquipmentJsonItemVisitor)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use scraper::Html;

    use super::equipment_keys;
    use crate::clients::mooglemail::{MoogleMailErrorCategory, MoogleMailWorld};

    const SCRIPT_KEY: &str = "0123456789";

    fn page(script_key: Option<&str>) -> Html {
        let script = script_key.map_or_default(|key| {
            format!(r#"var dynjs_eqstore = {{"900001":{{"t":"X","k":"{key}"}}}};"#)
        });
        Html::parse_document(&format!("<html><body><script>{script}</script></body></html>"))
    }

    fn wanted() -> HashSet<String> {
        HashSet::from(["900001".to_owned()])
    }

    fn key_of(script_key: Option<&str>, body: &str) -> Result<String, MoogleMailErrorCategory> {
        let keys = equipment_keys(&page(script_key), body, &wanted(), MoogleMailWorld::Main)
            .map_err(|error| error.category)?;
        Ok(keys["900001"].expose().to_owned())
    }

    #[test]
    fn malformed_body_links_do_not_fail_and_script_key_wins() {
        for body in [
            "/equip/900001/012345678",
            "/equip/900001/01234567890",
            "/equip/900001/01234567zz",
            "/equip/900001/0123456\u{4e2d}\u{6587}x",
        ] {
            assert_eq!(key_of(Some(SCRIPT_KEY), body).as_deref(), Ok(SCRIPT_KEY), "{body}");
        }
    }

    #[test]
    fn duplicate_body_links_do_not_fail() {
        let same = "/equip/900001/aaaaaaaaaa /equip/900001/aaaaaaaaaa";
        let differ = "/equip/900001/aaaaaaaaaa /equip/900001/bbbbbbbbbb /equip/900001/aaaaaaaaaa";
        assert_eq!(key_of(Some(SCRIPT_KEY), same).as_deref(), Ok(SCRIPT_KEY));
        assert_eq!(key_of(Some(SCRIPT_KEY), differ).as_deref(), Ok(SCRIPT_KEY));
        // 同 key 重复保留为唯一来源；矛盾（含 A,B,A）则丢弃，缺脚本 key 时失败关闭。
        assert_eq!(key_of(None, same).as_deref(), Ok("aaaaaaaaaa"));
        assert_eq!(key_of(None, differ), Err(MoogleMailErrorCategory::ProtocolDrift));
    }

    #[test]
    fn repeated_script_objects_fail_only_when_keys_disagree() {
        let page = |second: &str| {
            Html::parse_document(&format!(
                r#"<html><body><script>var dynjs_equip = {{"900001":{{"k":"{SCRIPT_KEY}"}}}};
var dynjs_eqstore = {{"900001":{{"k":"{second}"}}}};</script></body></html>"#
            ))
        };
        let keys = |second| equipment_keys(&page(second), "", &wanted(), MoogleMailWorld::Main);
        assert!(keys(SCRIPT_KEY).is_ok());
        assert!(keys("aaaaaaaaaa").is_err());
    }

    #[test]
    fn body_key_mismatching_script_uses_script_key() {
        assert_eq!(key_of(Some(SCRIPT_KEY), "/equip/900001/ffffffffff").as_deref(), Ok(SCRIPT_KEY));
    }

    #[test]
    fn body_key_remains_sole_source_when_script_lacks_it() {
        assert_eq!(key_of(None, "/equip/900001/ABCDEF0123").as_deref(), Ok("abcdef0123"));
        assert_eq!(key_of(None, "no link"), Err(MoogleMailErrorCategory::ProtocolDrift));
        assert_eq!(
            key_of(None, "/equip/900001/01234567890"),
            Err(MoogleMailErrorCategory::ProtocolDrift)
        );
    }
}
