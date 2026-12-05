//! 装备名称解析、页面大类与有限重甲语法的行为冻结。

// 集成测试目标只含测试代码，断言直接解包。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use auction_domain::equipment::taxonomy::{
    EquipmentCategory, EquipmentSlot, TaxonomyError, TaxonomyStatus, category_from_header,
    parse_equipment_name, resolve_kind,
};

#[test]
fn header_labels_map_to_categories_and_unknown_labels_fail_closed() {
    use EquipmentCategory::*;
    let accepted = [
        ("One-Handed Weapon", OneHanded),
        ("two handed weapon", TwoHanded),
        ("TWO_HANDED_WEAPON", TwoHanded),
        ("  Cloth\tArmor ", Cloth),
        ("light-armor", Light),
        ("Heavy Armor", Heavy),
        ("Staff", Staff),
        ("SHIELD", Shield),
    ];
    for (label, expected) in accepted {
        assert_eq!(category_from_header(label), Ok(expected), "{label:?}");
    }
    for label in [
        "",
        "Weapon",
        "Three Handed Weapon",
        "One Handed Sword",
        "Medium Armor",
        "Cloth",
        "Armor",
        "Staff Weapon",
        "Shield Armor",
        "One Handed Weapon Extra",
    ] {
        assert_eq!(category_from_header(label), Err(TaxonomyError::UnknownCategory), "{label:?}");
    }
}

#[test]
fn resolve_kind_returns_canonical_names_and_bounded_heavy_grammar() {
    let rapier = resolve_kind("rAPier").unwrap();
    assert_eq!((rapier.name.as_str(), rapier.category), ("Rapier", EquipmentCategory::OneHanded));
    let cap = resolve_kind("cotton cap").unwrap();
    assert_eq!(cap.slot, Some(EquipmentSlot::Head));
    assert_eq!(cap.material, Some("Cotton"));

    // 有限语法：只读兼容 Chain/Reactive 的八个公共部位，状态标为 BoundedGrammar。
    for (input, canonical, slot) in [
        ("chain helmet", "Chain Helmet", EquipmentSlot::Head),
        ("Chain Cuirass", "Chain Cuirass", EquipmentSlot::Body),
        ("Reactive ARMOR", "Reactive Armor", EquipmentSlot::Body),
        ("Reactive Gauntlets", "Reactive Gauntlets", EquipmentSlot::Hands),
        ("Chain Greaves", "Chain Greaves", EquipmentSlot::Legs),
        ("Chain Leggings", "Chain Leggings", EquipmentSlot::Legs),
        ("Reactive Sabatons", "Reactive Sabatons", EquipmentSlot::Feet),
        ("Reactive boots", "Reactive Boots", EquipmentSlot::Feet),
    ] {
        let kind = resolve_kind(input).unwrap();
        assert_eq!(kind.name, canonical);
        assert_eq!((kind.category, kind.slot), (EquipmentCategory::Heavy, Some(slot)));
        assert_eq!(kind.metadata.status, TaxonomyStatus::BoundedGrammar);
    }

    for input in
        ["", "Sword", "Super Rapier", "Chain Cap", "Plasma Helmet", "Chain", "Chain  Helmet x"]
    {
        assert_eq!(resolve_kind(input), Err(TaxonomyError::UnknownKind), "{input:?}");
    }
}

#[test]
fn names_decompose_into_quality_prefix_kind_and_suffix() {
    let cases = [
        ("Superior Rapier", "Superior", "", "Rapier", ""),
        ("superior  Fiery   Rapier of  the Vampire", "Superior", "Fiery", "Rapier", "the Vampire"),
        (
            "Legendary Ethereal Great Mace of Slaughter",
            "Legendary",
            "Ethereal",
            "Great Mace",
            "Slaughter",
        ),
    ];
    for (name, quality, prefix, kind, suffix) in &cases {
        let identity = parse_equipment_name(name).unwrap();
        assert_eq!(
            (
                identity.quality.as_str(),
                identity.prefix.as_str(),
                identity.kind.name.as_str(),
                identity.suffix.as_str()
            ),
            (*quality, *prefix, *kind, *suffix),
            "{name}"
        );
        assert_eq!(identity.category, identity.kind.category);
    }
    let heavy = parse_equipment_name("Peerless Shielding Reactive Boots of Dampening").unwrap();
    assert_eq!(heavy.kind.name, "Reactive Boots");
    assert_eq!(heavy.prefix, "Shielding");
    assert_eq!(heavy.kind.metadata.status, TaxonomyStatus::BoundedGrammar);
    let bare = parse_equipment_name("Fair Chain Helmet").unwrap();
    assert_eq!((bare.prefix.as_str(), bare.kind.name.as_str()), ("", "Chain Helmet"));
    let armor = parse_equipment_name("Average Phase Robe").unwrap();
    assert_eq!(armor.category, EquipmentCategory::Cloth);
}

#[test]
fn malformed_names_fail_closed_with_the_specific_error() {
    let long_name = format!("Superior {} Rapier", "x".repeat(130));
    let control = "Superior Rapier\u{7}";
    let huge = format!("Superior Rapier {}", "a ".repeat(300));
    let cases: [(&str, TaxonomyError); 14] = [
        ("", TaxonomyError::InvalidName),
        ("Rapier", TaxonomyError::InvalidName),
        (control, TaxonomyError::InvalidName),
        (&huge, TaxonomyError::InvalidName),
        (&long_name, TaxonomyError::InvalidName),
        ("Superior of Rapier", TaxonomyError::InvalidName),
        ("Superior Rapier of", TaxonomyError::InvalidName),
        ("Shoddy Rapier", TaxonomyError::UnknownQuality),
        ("Superior Spork", TaxonomyError::UnknownKind),
        ("Superior Rapier Spork of Slaughter", TaxonomyError::UnknownKind),
        ("Legendary Rapier of Slaughter", TaxonomyError::InvalidName),
        ("Legendary Fiery Rapier", TaxonomyError::InvalidName),
        ("Legendary Fiery Rapier of the", TaxonomyError::InvalidName),
        ("Superior Fiery Chain Cap", TaxonomyError::UnknownKind),
    ];
    for (name, expected) in cases {
        let shown: String = name.chars().take(40).collect();
        assert_eq!(parse_equipment_name(name), Err(expected), "{shown:?}");
    }
}
