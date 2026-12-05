//! 论坛标色规则：匹配优先级、公开页分组与规则集合的闭集校验。

// 集成测试目标只含测试代码，断言直接解包。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use auction_application::forum::{
    EquipmentColorFacts, EquipmentColorRule, EquipmentGroup, equipment_color_decision,
    validate_equipment_color_rules,
};

fn rule() -> EquipmentColorRule {
    EquipmentColorRule {
        category: String::new(),
        equipment_type: String::new(),
        quality: String::new(),
        categories: Vec::new(),
        equipment_types: Vec::new(),
        qualities: Vec::new(),
        level_min: 0,
        level_max: 0,
        prefixes: vec!["Fiery".to_owned()],
        suffixes: vec!["the Vampire".to_owned()],
        prefix_color: "#ff0000".to_owned(),
        suffix_color: "#00ff00".to_owned(),
        combined_color: "#0000ff".to_owned(),
    }
}

fn facts<'a>(
    name: &'a str,
    quality: &'a str,
    prefix: &'a str,
    suffix: &'a str,
) -> EquipmentColorFacts<'a> {
    EquipmentColorFacts {
        name,
        category: "Cloth",
        equipment_type: "Phase Robe",
        quality,
        level: Some(300),
        prefix,
        suffix,
    }
}

#[test]
fn groups_parse_only_defined_values() {
    assert_eq!(EquipmentGroup::parse("rare"), Some(EquipmentGroup::Rare));
    assert_eq!(EquipmentGroup::parse("fusion"), Some(EquipmentGroup::Fusion));
    for value in ["", "Rare", "all"] {
        assert_eq!(EquipmentGroup::parse(value), None, "{value:?}");
    }
    assert_eq!(
        (EquipmentGroup::Rare.as_str(), EquipmentGroup::Fusion.as_str()),
        ("rare", "fusion")
    );
}

#[test]
fn rule_matching_combines_dimensions_levels_and_affixes() {
    let m = |rule: &EquipmentColorRule, level: Option<i64>, prefix: &str, suffix: &str| {
        rule.matches("Cloth", "Phase Robe", "Superior", level, prefix, suffix)
            .map(|found| (found.prefix, found.suffix))
    };
    let base = rule();
    assert_eq!(m(&base, Some(1), "fiery", "THE vampire"), Some((true, true)));
    // 后缀的冠词可省略；空前缀不匹配任何规则条目。
    assert_eq!(m(&base, Some(1), "", "Vampire"), Some((false, true)));
    assert_eq!(m(&base, Some(1), "Fiery", ""), Some((true, false)));
    assert_eq!(m(&base, Some(1), "Arctic", "Slaughter"), None);

    let mut single = rule();
    single.category = "cloth".to_owned();
    single.equipment_type = "phase robe".to_owned();
    single.quality = "SUPERIOR".to_owned();
    assert!(m(&single, None, "Fiery", "").is_some());
    for (field, value) in
        [("category", "Light"), ("equipment_type", "Cotton Cap"), ("quality", "Fair")]
    {
        let mut other = single.clone();
        match field {
            "category" => other.category = value.to_owned(),
            "equipment_type" => other.equipment_type = value.to_owned(),
            _ => other.quality = value.to_owned(),
        }
        assert_eq!(m(&other, None, "Fiery", ""), None, "{field}");
    }

    // 多选：同维任一匹配；与单值并存时失败关闭。
    let mut multi = rule();
    multi.categories = vec!["Light".to_owned(), "Cloth".to_owned()];
    multi.qualities = vec!["superior".to_owned()];
    assert!(m(&multi, None, "Fiery", "").is_some());
    multi.category = "Cloth".to_owned();
    assert_eq!(m(&multi, None, "Fiery", ""), None);

    // 材质族：需大类与「材质 部位」同时吻合；旧单值不吃材质族语义。
    let mut family = rule();
    family.equipment_types = vec!["Phase".to_owned()];
    assert!(m(&family, None, "Fiery", "").is_some());
    assert!(family.matches("Light", "Phase Robe", "Superior", None, "Fiery", "").is_none());
    assert!(family.matches("Cloth", "Phase", "Superior", None, "Fiery", "").is_none());
    assert!(family.matches("Cloth", "Cotton Robe", "Superior", None, "Fiery", "").is_none());
    family.equipment_types = vec!["Phase Robe".to_owned()];
    assert!(m(&family, None, "Fiery", "").is_some());
    family.equipment_type = "Phase Robe".to_owned();
    assert_eq!(m(&family, None, "Fiery", ""), None);
    let mut legacy = rule();
    legacy.equipment_type = "Phase".to_owned();
    assert_eq!(m(&legacy, None, "Fiery", ""), None);

    // 等级边界：设了上下限则未知等级不匹配，边界值含在内。
    let mut leveled = rule();
    leveled.level_min = 100;
    leveled.level_max = 200;
    for (level, expected) in [
        (None, false),
        (Some(99), false),
        (Some(100), true),
        (Some(200), true),
        (Some(201), false),
        (Some(i64::MAX), false),
    ] {
        assert_eq!(m(&leveled, level, "Fiery", "").is_some(), expected, "{level:?}");
    }
}

#[test]
fn decision_marks_rare_only_when_a_colored_fragment_is_present() {
    let rules = vec![rule()];
    let both = equipment_color_decision(
        &rules,
        facts("Superior Fiery Phase Robe of the Vampire", "Superior", "Fiery", "the Vampire"),
    );
    assert_eq!(both.equipment_group, EquipmentGroup::Rare);
    assert!(!both.peerless && both.matched.is_some());

    // 单边命中要求命中的词缀确实出现在名称里，否则退回融合。
    let present = equipment_color_decision(
        &rules,
        facts("Superior Fiery Phase Robe", "Superior", "Fiery", "Slaughter"),
    );
    assert_eq!(present.equipment_group, EquipmentGroup::Rare);
    let absent = equipment_color_decision(
        &rules,
        facts("Superior Phase Robe", "Superior", "Fiery", "Slaughter"),
    );
    assert_eq!(absent.equipment_group, EquipmentGroup::Fusion);
    assert!(absent.matched.is_some());
    let suffix_only = equipment_color_decision(
        &rules,
        facts("Superior Phase Robe of the Vampire", "Superior", "", "The Vampire"),
    );
    assert_eq!(suffix_only.equipment_group, EquipmentGroup::Rare);

    let none = equipment_color_decision(&rules, facts("Superior Phase Robe", "Superior", "", ""));
    assert_eq!((none.equipment_group, none.matched.is_none()), (EquipmentGroup::Fusion, true));

    // 等级 0 视为未知等级；Peerless 需要品质与名称前八字节同时是 Peerless。
    let mut leveled = rule();
    leveled.level_min = 1;
    let zero = EquipmentColorFacts {
        level: Some(0),
        ..facts("Superior Fiery Phase Robe", "Superior", "Fiery", "")
    };
    assert!(equipment_color_decision(&[leveled], zero).matched.is_none());
    let peerless = equipment_color_decision(&[], facts("peerless Phase Robe", "Peerless", "", ""));
    assert!(peerless.peerless);
    assert_eq!(peerless.equipment_group, EquipmentGroup::Rare);
    assert!(
        !equipment_color_decision(&[], facts("Superior Phase Robe", "Peerless", "", "")).peerless
    );
    assert!(
        !equipment_color_decision(&[], facts("Peerless Phase Robe", "Superior", "", "")).peerless
    );
    // 名称短于 8 字节或在字符边界之内截断时不 panic。
    assert!(!equipment_color_decision(&[], facts("Peer", "Peerless", "", "")).peerless);
    assert!(!equipment_color_decision(&[], facts("Peerles\u{e9}", "Peerless", "", "")).peerless);
}

#[test]
fn rule_set_validation_fails_closed() {
    assert_eq!(validate_equipment_color_rules(&[rule()]), Ok(()));
    assert_eq!(validate_equipment_color_rules(&[]), Ok(()));
    assert!(validate_equipment_color_rules(&vec![rule(); 201]).unwrap_err().contains("200"));
    assert_eq!(validate_equipment_color_rules(&vec![rule(); 200]), Ok(()));

    type Mutation = (&'static str, Box<dyn Fn(&mut EquipmentColorRule)>);
    let invalid: Vec<Mutation> = vec![
        (
            "categories",
            Box::new(|r| {
                r.category = "Cloth".into();
                r.categories = vec!["Cloth".into()];
            }),
        ),
        ("categories", Box::new(|r| r.categories = vec!["Cloth".into(), "cloth".into()])),
        ("equipment_types", Box::new(|r| r.equipment_types = vec![String::new()])),
        ("qualities", Box::new(|r| r.quality = "x\ny".into())),
        ("qualities", Box::new(|r| r.qualities = vec!["a".repeat(65)])),
        ("qualities", Box::new(|r| r.qualities = vec!["q".to_owned(); 257])),
        ("level", Box::new(|r| r.level_min = -1)),
        ("level", Box::new(|r| r.level_max = 1001)),
        (
            "level",
            Box::new(|r| {
                r.level_min = 10;
                r.level_max = 5;
            }),
        ),
        ("过长", Box::new(|r| r.prefixes = (0..257).map(|i| i.to_string()).collect())),
        ("重复或无效", Box::new(|r| r.suffixes = vec!["a".into(), "a".into()])),
        ("重复或无效", Box::new(|r| r.prefixes = vec![" ".repeat(0)])),
        (
            "至少",
            Box::new(|r| {
                r.prefixes.clear();
                r.suffixes.clear();
            }),
        ),
        ("颜色", Box::new(|r| r.prefix_color = "#fff".into())),
        ("颜色", Box::new(|r| r.suffix_color = "00ff00x".into())),
        ("颜色", Box::new(|r| r.combined_color = "#00ff0g".into())),
    ];
    for (needle, mutate) in invalid {
        let mut candidate = rule();
        mutate(&mut candidate);
        let error = validate_equipment_color_rules(&[rule(), candidate]).unwrap_err();
        assert!(error.contains("rules[1]") && error.contains(needle), "{needle}: {error}");
    }
    // 合法的边界值：level_max 为 0 表示不设上限。
    let mut open = rule();
    open.level_min = 1000;
    assert_eq!(validate_equipment_color_rules(&[open]), Ok(()));
}
