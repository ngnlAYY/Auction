//! 共用装备快照投影的字段白名单与属性顺序。

use auction_application::consignment::{
    ListingEquipmentDetails, ListingEquipmentLabel, ListingEquipmentLevel, ListingEquipmentStat,
    ListingEquipmentStatGroup,
};
use auction_time::Timestamp;
use serde_json::{Value, json};

use crate::mapping::equipment_level;
use crate::mapping::equipment_view;

fn keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<_> =
        value.as_object().expect("JSON 对象").keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

#[test]
fn equipment_view_keeps_only_whitelisted_fields_and_sorted_stats() {
    let details = ListingEquipmentDetails::new(
        Timestamp::parse_from_rfc3339("2026-11-20T18:10:00Z").expect("夹具时刻"),
        ListingEquipmentLabel {
            name: "装备夹具".to_owned(),
            alt_name: Some("装备别名".to_owned()),
            category: "测试分类".to_owned(),
            level: ListingEquipmentLevel::Assigned(42),
            tradeable: true,
        },
        vec![ListingEquipmentStatGroup {
            name: "组".to_owned(),
            stats: vec![
                ListingEquipmentStat { name: "甲".to_owned(), value: 12.5, base: Some(10.0) },
                ListingEquipmentStat { name: "乙".to_owned(), value: 2.0, base: None },
            ],
        }],
    )
    .expect("安全装备快照");
    let wire = serde_json::to_value(equipment_view(&details)).expect("装备快照 JSON");
    assert_eq!(
        keys(&wire),
        [
            "alt_name",
            "category",
            "level",
            "name",
            "observed_at",
            "source",
            "stat_groups",
            "tradeable"
        ]
    );
    assert_eq!(wire["level"], json!({"kind": "assigned", "value": 42}));
    // 未分配与魂绑各有自己的 kind，不能折叠成同一种“没有等级”。
    for (level, kind) in [
        (ListingEquipmentLevel::Unassigned, "unassigned"),
        (ListingEquipmentLevel::Soulbound, "soulbound"),
    ] {
        let level = serde_json::to_value(equipment_level(level)).expect("等级 JSON");
        assert_eq!(level, json!({"kind": kind}));
    }
    assert_eq!(wire["source"], "hvdata-equip-v1");
    assert_eq!(wire["alt_name"], "装备别名");
    assert_eq!(keys(&wire["stat_groups"][0]), ["name", "stats"]);
    assert_eq!(keys(&wire["stat_groups"][0]["stats"][0]), ["base", "name", "value"]);
    assert_eq!(
        wire["stat_groups"][0]["stats"],
        json!([
            {"name": "乙", "value": 2.0, "base": null},
            {"name": "甲", "value": 12.5, "base": 10.0}
        ])
    );
}
