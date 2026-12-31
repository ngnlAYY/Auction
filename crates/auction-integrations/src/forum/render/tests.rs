//! 论坛目录与系统更新楼渲染的形状回归：行尾换行、分页导航与页尾是回读解析契约，
//! 正文上限与发帖校验共用同一常量。

use auction_application::admin::AdminForumPreviewResult;
use auction_application::forum::{
    EquipmentColorRule, FORUM_CATALOG_PAGE_SIZE, FORUM_EMPTY_CATALOG_PAGE_NOTICE,
    ForumAuctionSnapshot, ForumCatalogLayout, ForumCurrentBidSource, ForumLotSettlement,
    ForumLotSnapshot, ForumRenderError, ForumRenderedThread, ForumRenderer, ForumSystemLogEntry,
    forum_system_log_marker,
};
use auction_application::public::{PublicEquipmentGameLink, PublicEquipmentLinkTarget};
use auction_domain::equipment::taxonomy::EquipmentCategory;
use auction_domain::{AuctionId, AuctionStatus, EquipmentId, LotStatus, World};
use auction_time::Timestamp;
use uuid::Uuid;

use super::text::{category_label, category_order};
use super::{FORUM_SEPARATOR, ForumThreadRenderer};
use crate::clients::ehentai::MAXIMUM_FORUM_BODY_BYTES;

fn at(hour: u32) -> Timestamp {
    Timestamp::from_ymd_hms(2026, 11, 7, hour, 0, 0).expect("fixture time")
}

fn auction_id() -> AuctionId {
    AuctionId::from_uuid(Uuid::from_u128(0x0f3c_8f60_1111_4a2b_8a1d_6f2f_5f4b_9c11))
}

fn lot(index: usize) -> (ForumLotSnapshot, PublicEquipmentGameLink) {
    let external_id = 100_000 + index;
    let snapshot = ForumLotSnapshot {
        code: format!("One{:02}", index + 1),
        category: "One-Handed".to_owned(),
        name: "Legendary Savage Rapier of Slaughter".to_owned(),
        equipment_quality: "Legendary".to_owned(),
        equipment_type: "Rapier".to_owned(),
        equipment_prefix: "Savage".to_owned(),
        equipment_suffix: "Slaughter".to_owned(),
        equipment_level: Some(500),
        primary_attribute_initials: Some("DEX".to_owned()),
        avg_roll_tenths: Some(853),
        seller: "Seller [A]".to_owned(),
        start_price: 100_000,
        current_price: 100_000,
        status: LotStatus::Live,
        current_bidder: None,
        current_bid_source: None,
        effective_end_at: None,
        settlement: None,
        equipment_link_target: PublicEquipmentLinkTarget {
            lot_id: Uuid::from_u128(index as u128 + 1),
            equipment_id: EquipmentId::from_uuid(Uuid::from_u128(10_000 + index as u128)),
            world_id: "main".to_owned(),
            projected_game_equipment_url: format!("https://hentaiverse.org/equip/{external_id}"),
        },
    };
    let link = PublicEquipmentGameLink::new(format!(
        "https://hentaiverse.org/equip/{external_id}/0123456789"
    ))
    .expect("fixture equipment link");
    (snapshot, link)
}

fn snapshot(
    layout: ForumCatalogLayout,
    state: AuctionStatus,
    lots: Vec<ForumLotSnapshot>,
) -> ForumAuctionSnapshot {
    ForumAuctionSnapshot {
        auction_id: auction_id(),
        catalog_layout: layout,
        world: World::Main,
        sequence: 7,
        state_version: 3,
        state,
        scheduled_open_at: at(8),
        opened_at: Some(at(9)),
        scheduled_end_at: Some(at(12)),
        public_url: Some("https://auction.example.com/".to_owned()),
        lots,
    }
}

/// 151 件拍品分两帖；首件带论坛出价来源与延长截止，第二件带代理出价与非 live 状态。
fn paged_fixture() -> (ForumAuctionSnapshot, Vec<PublicEquipmentGameLink>) {
    let (mut lots, links): (Vec<_>, Vec<_>) = (0..=FORUM_CATALOG_PAGE_SIZE).map(lot).unzip();
    lots[0].current_price = 150_000;
    lots[0].current_bidder = Some("Bidder".to_owned());
    lots[0].current_bid_source = Some(ForumCurrentBidSource::Forum {
        post_number: 5,
        thread_id: "302133".to_owned(),
        post_id: "6987999".to_owned(),
    });
    lots[0].effective_end_at = Some(at(13));
    lots[1].current_price = 1_250_000;
    lots[1].current_bidder = Some("Proxy Bidder".to_owned());
    lots[1].current_bid_source = Some(ForumCurrentBidSource::Proxy);
    lots[1].status = LotStatus::Withdrawn;
    (snapshot(ForumCatalogLayout::PagedV1, AuctionStatus::Live, lots), links)
}

/// 已结算场次：成交件带结算尾注与 Peerless 彩虹名，流拍件按标色规则只给后缀上色。
fn settled_fixture() -> (ForumAuctionSnapshot, Vec<PublicEquipmentGameLink>, Vec<EquipmentColorRule>)
{
    let (mut sold, sold_link) = lot(0);
    sold.name = "Peerless Savage Rapier of Slaughter".to_owned();
    sold.equipment_quality = "Peerless".to_owned();
    sold.current_price = 300_000;
    sold.current_bidder = Some("Winner".to_owned());
    sold.status = LotStatus::Sold;
    sold.settlement = Some(ForumLotSettlement {
        leader_held_nanos: 3 * 3_600_000_000_000,
        adjustment_ppm: 15_000,
    });
    let (mut unsold, unsold_link) = lot(1);
    unsold.status = LotStatus::Unsold;
    let rules = vec![EquipmentColorRule {
        category: String::new(),
        equipment_type: String::new(),
        quality: String::new(),
        categories: Vec::new(),
        equipment_types: Vec::new(),
        qualities: Vec::new(),
        level_min: 0,
        level_max: 0,
        prefixes: Vec::new(),
        suffixes: vec!["Slaughter".to_owned()],
        prefix_color: "#00aa00".to_owned(),
        suffix_color: "#aa0000".to_owned(),
        combined_color: "#0000aa".to_owned(),
    }];
    (
        snapshot(ForumCatalogLayout::LegacySingle, AuctionStatus::Settled, vec![sold, unsold]),
        vec![sold_link, unsold_link],
        rules,
    )
}

fn log_entry(post_number: usize, code: &str, ignored: bool) -> ForumSystemLogEntry {
    ForumSystemLogEntry {
        post_number,
        post_id: format!("{}", 7_000_000 + post_number),
        line_number: post_number.is_multiple_of(2).then_some(2),
        code: code.to_owned(),
        message: format!("fixture [message] {post_number}"),
        ignored,
    }
}

fn log_entries() -> Vec<ForumSystemLogEntry> {
    let mut entries =
        vec![log_entry(5, "command_pending", false), log_entry(6, "ignored_post", true)];
    entries.extend((10..115).map(|post_number| log_entry(post_number, "invalid_amount", false)));
    entries
}

/// 首帖规则区是玩家可见文本，逐字固定：start 只开未被出价的 lot；notify 只标记 lot、渠道由账号
/// 偏好决定且 mm/pm 不改变渠道；规则区只出现在首帖，续页不重复。
#[test]
fn catalog_rules_describe_current_notify_and_channel_semantics() {
    let (snapshot, links) = paged_fixture();
    let thread =
        ForumThreadRenderer::default().render(snapshot, links, None).expect("render catalog");
    let rules = "[/list][size=3][b]Auction Rules and Bidding[/b][/size][list]\n\
                 [*]The public auction page is authoritative for prices, leaders and deadlines.\n\
                 [*][b]Bidding commands:[/b][list]\n\
                 [*]Post one command per line.\n\
                 [*]Example: [code]One01 200k[/code]\n\
                 [*]A lot with no bids yet can be opened at its starting price: \
                 [code]One01 start[/code]\n\
                 [*]Proxy bidding is available only on the public auction page; forum proxy \
                 lines are ignored.\n\
                 [*]Outbid notices cover marked lots. Accepted bids and new proxy authorizations \
                 mark the lot; you can also mark lots on the public auction page or post lot codes \
                 followed by notify:\n\
                 [code]One01 notify[/code]\n\
                 [*]Notices use the channels chosen in My information / Outbid notifications on \
                 the public auction page: MoogleMail by default; forum PM needs a linked forum \
                 account and is only for outbid notices, not settlement or COD. notify mm and \
                 notify pm work the same as notify and do not change the channels.\n\
                 [*]Amounts are Credits and must use the 1k grid. Extra words make a command \
                 invalid.\n\
                 [/list]\n\
                 [/list]";
    assert!(thread.body.contains(&format!("{rules}{FORUM_SEPARATOR}\n")));
    assert_eq!(thread.body.matches("Auction Rules and Bidding").count(), 1);
    assert!(!thread.catalog_continuation[0].body.contains("Auction Rules and Bidding"));
}

#[test]
fn settled_catalog_renders_annotation_and_colored_names() {
    let (snapshot, links, rules) = settled_fixture();
    let thread = ForumThreadRenderer::with_colors(rules)
        .render(snapshot, links, None)
        .expect("render catalog");
    let rainbow = "[color=#ff0000]P[/color][color=#ff7f00]e[/color][color=#c3c300]e[/color]\
                   [color=#00ff00]r[/color][color=#00ffff]l[/color][color=#7171ff]e[/color]\
                   [color=#8b00ff]s[/color][color=#ff0000]s[/color] ";
    assert!(thread.body.contains(&format!(
        "[b][One01][/b] [url=https://hentaiverse.org/equip/100000/0123456789][b]{rainbow}Savage \
         Rapier [color=#aa0000]of Slaughter[/color][/b][/url]"
    )));
    assert!(thread.body.contains(
        "| [b]Current: 300k[/b] by Winner; winning for 3.0h / 4.0h; +1.5% | [b]Status:[/b] sold\n"
    ));
    assert!(thread.body.contains(
        "[b][One02][/b] [url=https://hentaiverse.org/equip/100001/0123456789][b]Legendary Savage \
         Rapier [color=#aa0000]of Slaughter[/color][/b][/url]"
    ));
}

#[test]
fn oversized_single_post_catalog_fails_before_any_remote_write() {
    let (mut lots, links): (Vec<_>, Vec<_>) = (0..200).map(lot).unzip();
    for lot in &mut lots {
        lot.seller = "S".repeat(256);
    }
    let snapshot = snapshot(ForumCatalogLayout::LegacySingle, AuctionStatus::Live, lots);
    assert_eq!(
        ForumThreadRenderer::default().render(snapshot, links, None).err(),
        Some(ForumRenderError::BodyTooLarge)
    );
}

#[test]
fn system_log_keeps_header_overflow_note_and_marker() {
    let post = ForumThreadRenderer::default()
        .render_system_log(auction_id(), 2, 120, log_entries())
        .expect("render system log");
    let body = post.body;
    assert!(body.starts_with(
        "Updated through [b][size=5]#120[/size][/b] — [b]1[/b] pending, [b]105[/b] warnings, \
         [b]1[/b] ignored.\n[size=1][color=#666666]Accepted bids and current prices appear in \
         posts #1-#2. Bids begin at post #4."
    ));
    assert!(body.contains(
        "\n[center][b][size=3]Pending — result not confirmed[/size][/b][/center]\n\n\
         [url=https://forums.e-hentai.org/index.php?act=findpost&pid=7000005][b]#5[/b][/url] \
         [color=#777777]command_pending[/color] — fixture ［message］ 5\n"
    ));
    assert!(body.contains(
        "[url=https://forums.e-hentai.org/index.php?act=findpost&pid=7000114][b]#114[/b][/url] \
         [color=#777777]line 2 · invalid_amount[/color] — fixture ［message］ 114\n"
    ));
    assert!(body.contains("\n[size=1]Showing 100 of 107 diagnostics to fit the forum post limit."));
    assert!(body.ends_with(&format!(
        "[size=1][color=transparent]{}[/color][/size]\n",
        forum_system_log_marker(auction_id())
    )));
    assert!(body.len() <= MAXIMUM_FORUM_BODY_BYTES);
}

/// 目录分组顺序与标题以领域七大类为准：规范名称与 lot 代码前缀都识别（不区分大小写），轻甲与重甲
/// 保留论坛已发布的 “Armor” 标题，未知分类排在最后并原样转义。
#[test]
fn catalog_categories_follow_the_domain_order_and_forum_labels() {
    let labels = EquipmentCategory::ALL.map(|category| category_label(category.as_str()));
    assert_eq!(
        labels,
        ["One-Handed", "Two-Handed", "Staff", "Shield", "Cloth", "Light Armor", "Heavy Armor"]
    );
    for (index, category) in EquipmentCategory::ALL.into_iter().enumerate() {
        assert_eq!(category_order(category.as_str()), index + 1);
        assert_eq!(category_order(&category.as_str().to_ascii_lowercase()), index + 1);
        assert_eq!(category_order(&category.lot_code_prefix().to_ascii_uppercase()), index + 1);
    }
    assert_eq!(category_order("Ring"), usize::MAX);
    assert_eq!(category_label("Ring"), "Ring");
}

#[test]
fn unrecognized_categories_stay_grouped_under_one_heading_each() {
    let (mut lots, links): (Vec<_>, Vec<_>) = (0..4).map(lot).unzip();
    for (item, category) in lots.iter_mut().zip(["Ring", "Amulet", "Ring", "Amulet"]) {
        item.category = category.to_owned();
    }
    let snapshot = snapshot(ForumCatalogLayout::PagedV1, AuctionStatus::Live, lots);
    let thread =
        ForumThreadRenderer::default().render(snapshot, links, None).expect("render catalog");

    for heading in ["[size=3][b]Amulet[/b][/size]", "[size=3][b]Ring[/b][/size]"] {
        assert_eq!(thread.body.matches(heading).count(), 1, "{heading}");
    }
}

#[test]
fn preview_catalog_renders_pending_lots_and_parses_cleanly() {
    let (mut lots, links): (Vec<_>, Vec<_>) = (0..2).map(lot).unzip();
    for item in &mut lots {
        item.status = LotStatus::Pending;
    }
    let mut preview = snapshot(ForumCatalogLayout::PagedV1, AuctionStatus::Preview, lots);
    preview.opened_at = None;
    let thread =
        ForumThreadRenderer::default().render(preview, links, None).expect("render preview");

    assert!(thread.title.ends_with("(Preview)"));
    assert!(thread.reconciliation_titles.iter().any(|title| title.ends_with("(Live)")));
    assert!(thread.reconciliation_titles.iter().any(|title| title.ends_with("(Cancelled)")));
    // 预览期快照带冻结策略的计划截止：首帖与开拍后一样有两张计时图和截止时间。
    assert!(thread.body.contains("/countdown/list.svg#.png[/img] [img]"));
    assert!(thread.body.contains("/countdown/auction.svg#.png[/img]\n"));
    assert!(!thread.description.contains("Not scheduled"));
    assert!(thread.body.contains("[b]Bidding opens:[/b]"));
    assert!(thread.body.contains("[b]Bidding deadline:[/b]"));
    assert!(!thread.body.contains("[b]Opened:[/b]"));
    assert!(thread.body.contains("| [b]Status:[/b] pending\n"));

    let parsed = parse_back(&thread);
    assert!(parsed.warnings.is_empty(), "意外目录告警：{:?}", parsed.warnings);
    assert_eq!(parsed.catalog.lots.len(), 2);
    assert_eq!(parsed.catalog.lots[0].code, "One01");
    assert_eq!(parsed.catalog.lots[0].start_price, 100_000);
    assert_eq!(parsed.catalog.lots[0].seller.as_deref(), Some("Seller ［A］"));
    assert_eq!(parsed.catalog.lots[0].current_price, None);
}

/// 按论坛展示形状把渲染出的目录各楼读回解析。
fn parse_back(thread: &ForumRenderedThread) -> AdminForumPreviewResult {
    let continuation = thread.catalog_continuation.iter().map(|page| &page.body);
    let posts = std::iter::once(&thread.body)
        .chain(continuation)
        .enumerate()
        .map(|(index, body)| {
            let lines =
                strip_bbcode_tags(body).lines().map(str::trim).collect::<Vec<_>>().join("<br />");
            format!(
                "<table><tr><td><span class=\"normalname\"><a href=\"https://forums.e-hentai.org/index.php?showuser=1\">host</a></span></td><td><div class=\"postcolor\" id=\"post-{}\">{lines}</div></td></tr></table>",
                6_987_908 + index
            )
        })
        .collect::<String>();
    let adapter = crate::forum::ForumPreviewAdapter::new();
    let page = adapter
        .parse_html_page(&format!("<!DOCTYPE html><html><body>{posts}</body></html>"))
        .expect("parse catalog html");
    adapter.parse_html_pages(vec![page]).expect("parse rendered catalog")
}

/// 发布后新增拍品跨过分页边界：页数保持发布时的 1 页，最后入场的拍品只在页面列出并注明，已列出的
/// 拍品（包括分类排序更靠后的）不会被挤出目录。
#[test]
fn lots_beyond_the_published_pages_are_noted_instead_of_adding_a_page() {
    let (mut lots, links): (Vec<_>, Vec<_>) = (0..=FORUM_CATALOG_PAGE_SIZE).map(lot).unzip();
    // 第一件的分类排在最后；若先排序再截断，被挤出的会是它而不是最后入场的一件。
    lots[0].category = "Heavy Armor".to_owned();
    lots[0].code = "Hea01".to_owned();
    let snapshot = snapshot(ForumCatalogLayout::PagedV1, AuctionStatus::Live, lots);
    let thread =
        ForumThreadRenderer::default().render(snapshot, links, Some(1)).expect("render catalog");

    assert!(thread.catalog_continuation.is_empty());
    assert!(thread.body.contains(
        "[b]1 more lots are listed only on the public auction page; bid on them there.[/b]"
    ));
    let parsed = parse_back(&thread);
    assert!(parsed.warnings.is_empty(), "意外目录告警：{:?}", parsed.warnings);
    assert_eq!(parsed.catalog.lots.len(), FORUM_CATALOG_PAGE_SIZE);
    assert!(parsed.catalog.lots.iter().any(|lot| lot.code == "Hea01"));
    assert!(parsed.catalog.lots.iter().all(|lot| lot.code != "One151"));
}

/// 发布后撤下拍品使件数落回一页：第二页仍在远端，写成可读回的占位页而不是让刷新失败。
#[test]
fn surplus_published_page_becomes_a_readable_placeholder() {
    let (lots, links): (Vec<_>, Vec<_>) = (0..FORUM_CATALOG_PAGE_SIZE).map(lot).unzip();
    let snapshot = snapshot(ForumCatalogLayout::PagedV1, AuctionStatus::Live, lots);
    let thread =
        ForumThreadRenderer::default().render(snapshot, links, Some(2)).expect("render catalog");

    assert_eq!(thread.catalog_continuation.len(), 1);
    assert!(thread.catalog_continuation[0].body.contains(FORUM_EMPTY_CATALOG_PAGE_NOTICE));
    let parsed = parse_back(&thread);
    assert!(parsed.warnings.is_empty(), "意外目录告警：{:?}", parsed.warnings);
    assert_eq!(parsed.catalog.lots.len(), FORUM_CATALOG_PAGE_SIZE);
    assert!(parsed.posts[0].ignored, "占位页是目录续页，不能当作玩家回帖解析");
}

/// 条目总数由玩家回帖决定，不能成为整场刷新失败的原因。
#[test]
fn system_log_renders_any_number_of_entries() {
    let entries = (0..20_001).map(|index| log_entry(3 + index, "invalid_amount", false)).collect();
    let body = ForumThreadRenderer::default()
        .render_system_log(auction_id(), 1, 20_003, entries)
        .expect("render system log")
        .body;
    assert!(body.contains("Showing 100 of 20001 diagnostics"));
    assert!(body.len() <= MAXIMUM_FORUM_BODY_BYTES);
}

fn strip_bbcode_tags(input: &str) -> String {
    let known_prefixes = [
        "[b]", "[/b]", "[i]", "[/i]", "[list]", "[/list]", "[*]", "[code]", "[/code]", "[size=",
        "[/size]", "[color=", "[/color]", "[url=", "[/url]", "[img]", "[/img]",
    ];
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('[') {
        output.push_str(&rest[..open]);
        let candidate = &rest[open..];
        if known_prefixes.iter().any(|prefix| candidate.starts_with(prefix))
            && let Some(close) = candidate.find(']')
        {
            if candidate.starts_with("[img]")
                && let Some(end_img) = candidate.find("[/img]")
            {
                rest = &candidate[end_img + "[/img]".len()..];
            } else {
                rest = &candidate[close + 1..];
            }
            continue;
        }
        output.push('[');
        rest = &candidate[1..];
    }
    output.push_str(rest);
    output
}
