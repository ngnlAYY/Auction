//! 已脱敏 fixture 的编译期引用，拒绝未知页码和未捕获详情；寄售派生页在此由基页加替换表生成。

use std::collections::HashMap;
use std::sync::LazyLock;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            "../../../auction-integrations/tests/fixtures/mooglemail/",
            $name,
            ".html"
        ))
    };
}

pub(super) const READ_MAIN: &str = fixture!("read-main");
pub(super) const COMPOSE_MAIN: &str = fixture!("compose-main");
pub(super) const MISSING_SENT: &str = fixture!("sentdetail-missing");
const READ_ISEKAI: &str = fixture!("read-isekai");
const DETAIL_SINGLE: &str = fixture!("consign-detail-main-single");

pub(super) fn page(
    world: &str,
    filter: &str,
    page: usize,
    mid: Option<&str>,
) -> Option<&'static str> {
    Some(match (world, filter, page, mid) {
        ("main", "inbox", 0, None) => fixture!("inbox-main"),
        ("isekai", "inbox", 0, None) => fixture!("inbox-isekai"),
        ("main", "read", 0, None) => READ_MAIN,
        ("main", "read", 1, None) => fixture!("read-page1"),
        ("main", "read", 2, None) => fixture!("read-page2"),
        ("isekai", "read", 0, None) => fixture!("read-isekai"),
        ("main", "sent", 0, None) => fixture!("sent-main"),
        ("isekai", "sent", 0, None) => fixture!("sent-isekai"),
        ("main", "new", 0, None) => COMPOSE_MAIN,
        ("isekai", "new", 0, None) => fixture!("compose-isekai"),
        ("main", "inbox", 0, Some("3125357")) => fixture!("readdetail-inbox-3125357"),
        ("main", "read", 0, Some("3125357")) => fixture!("readdetail-read-3125357"),
        ("main", "inbox" | "read", 0, Some("3125358")) => fixture!("taken-3125358"),
        ("main", "sent", 0, Some("3125366")) => fixture!("sentdetail-3125366"),
        ("main", "sent", 0, Some("3125364")) => fixture!("sentdetail-3125364"),
        ("main", "sent", 0, Some("3125344")) => fixture!("sentdetail-3125344"),
        ("main", "sent", 0, Some("3125305")) => fixture!("sentdetail-3125305"),
        ("main", "sent", 0, Some("3125298")) => fixture!("sentdetail-3125298"),
        ("main", "sent", 0, Some("0")) => MISSING_SENT,
        ("main", "inbox" | "read", 0, Some("0")) => fixture!("inboxdetail-missing"),
        ("main", "inbox" | "read", 0, Some("900001")) => fixture!("consign-detail-main-single"),
        ("main", "inbox" | "read", 0, Some("900002")) => {
            consign_fixture("consign-detail-main-multi")
        }
        ("main", "inbox" | "read", 0, Some("900004")) => {
            consign_fixture("consign-detail-main-duplicate-eid")
        }
        ("main", "inbox" | "read", 0, Some("900005")) => {
            consign_fixture("consign-detail-main-alias")
        }
        ("main", "inbox" | "read", 0, Some("900006")) => {
            consign_fixture("consign-detail-main-unknown")
        }
        ("main", "inbox" | "read", 0, Some("900007")) => {
            consign_fixture("consign-detail-main-bad-count")
        }
        ("main", "inbox" | "read", 0, Some("900008")) => {
            consign_fixture("consign-detail-main-credits")
        }
        ("main", "inbox" | "read", 0, Some("900009")) => consign_fixture("consign-detail-main-cod"),
        ("main", "inbox" | "read", 0, Some("900010")) => {
            consign_fixture("consign-detail-main-wrong-recipient")
        }
        ("main", "inbox" | "read", 0, Some("900011")) => {
            consign_fixture("consign-detail-main-wrong-world")
        }
        ("main", "inbox" | "read", 0, Some("900012")) => {
            consign_fixture("consign-detail-main-same-name")
        }
        ("main", "inbox" | "read", 0, Some("900013")) => {
            consign_fixture("consign-take-after-main-single")
        }
        ("main", "inbox" | "read", 0, Some("900014")) => {
            consign_fixture("consign-return-receipt-main")
        }
        ("isekai", "inbox" | "read", 0, Some("910001")) => {
            consign_fixture("consign-detail-isekai-multi")
        }
        _ => return None,
    })
}

/// 派生页的替换器：替换源文本必须恰好出现一次，基页漂移时在此失败，而不是静默生成错页。
struct Page(String);

impl Page {
    fn of(base: &str) -> Self {
        Self(base.to_owned())
    }

    fn sub(self, from: &str, to: &str) -> Self {
        let found = self.0.matches(from).count();
        assert_eq!(found, 1, "派生夹具的替换源须恰好出现一次：{from:?}");
        Self(self.0.replacen(from, to, 1))
    }
}

const BLADE_KEY: &str = "0123456789";
const SHIELD_KEY: &str = "abcdef0123";
const TAKE_BUTTON_0: &str =
    r#"<img src="/y/mmail/takemail.png" onclick="mooglemail.remove_attachment(0)" />"#;
const TAKE_BUTTON_1: &str =
    r#"<img src="/y/mmail/takemail.png" onclick="mooglemail.remove_attachment(1)" />"#;
const RETURN_BUTTON: &str =
    r#"<img src="/y/mmail/recallmail.png" onclick="mooglemail.return_mail()" />"#;
const TEXTAREA_END: &str = "\n</textarea>";

fn attach_item(eid: &str, name: &str) -> String {
    format!(
        r#"<div><div><div onmouseover="equips.set({eid},'mmail_attachlist',340,250)" onmouseout="equips.unset()">{name}</div></div><div></div></div>"#
    )
}

fn store(entries: &[(&str, &str, &str)]) -> String {
    let body: Vec<String> = entries
        .iter()
        .map(|(eid, name, key)| format!(r#""{eid}":{{"t":"{name}","k":"{key}"}}"#))
        .collect();
    format!("{{{}}}", body.join(","))
}

fn blade_item() -> String {
    attach_item("900001", "Fixture Blade")
}

fn blade_store() -> String {
    store(&[("900001", "Fixture Blade", BLADE_KEY)])
}

/// 两件附件：多一行 C1-B 预约码（末位取 A 以保持规范编码）、第二个移除按钮、附件清单与计数。
fn two_attached(items: [(&str, &str); 2], eqstore: &str) -> Page {
    let list = items.map(|(eid, name)| attach_item(eid, name)).concat();
    Page::of(DETAIL_SINGLE)
        .sub(TEXTAREA_END, &format!("\nC1-{}A{TEXTAREA_END}", "B".repeat(42)))
        .sub(TAKE_BUTTON_0, &format!("{TAKE_BUTTON_0}{TAKE_BUTTON_1}"))
        .sub("1 / 10 items attached", "2 / 10 items attached")
        .sub(&blade_item(), &list)
        .sub(&blade_store(), eqstore)
        .sub("attach_count = 1;", "attach_count = 2;")
}

/// 单件附件被 Take 清空后的页面；`attached` 为 Take 前的件数，`list` 为其清单 HTML。
fn after_take(before: Page, attached: usize, list: &str, eqstore: &str) -> Page {
    let buttons = if attached == 2 {
        format!("{TAKE_BUTTON_0}{TAKE_BUTTON_1}")
    } else {
        TAKE_BUTTON_0.to_owned()
    };
    let removed = ["Removed attachment: Fixture Blade"; 2][..attached].join("\n");
    before
        .sub(TEXTAREA_END, &format!("\n\n{removed}</textarea>"))
        .sub(RETURN_BUTTON, "")
        .sub(
            &format!(r#"<div id="mmail_attachbuttons">{buttons}</div>"#),
            r#"<div id="mmail_attachbuttons"></div>"#,
        )
        .sub(&format!("{attached} / 10 items attached"), "0 / 10 items attached")
        .sub(list, "")
        .sub(eqstore, "{}")
        .sub(&format!("attach_count = {attached};"), "attach_count = 0;")
        .sub("mail_state = 1;", "mail_state = 2;")
}

/// 世界标记换成 Isekai：脚本里的基址、世界读数与切换提示。
fn isekai_world(page: Page) -> Page {
    page.sub(
        r#"var MAIN_URL = "https://hentaiverse.org/";"#,
        r#"var MAIN_URL = "https://hentaiverse.org/isekai/";"#,
    )
    .sub(r#"far fcb"><div>Persistent</div>"#, r#"far fcb"><div>Isekai</div>"#)
    .sub("Currently playing on Persistent", "Currently playing on Isekai")
    .sub("Click to switch to Isekai", "Click to switch to Persistent")
}

/// 附件换成不带装备的单行文本（Credits、未知附件）。
fn text_attachment(text: &str) -> Page {
    Page::of(DETAIL_SINGLE)
        .sub(&blade_item(), &format!("<div><div>{text}</div><div></div></div>"))
        .sub(&blade_store(), "{}")
}

fn row_open(prefix: &str, mid: &str) -> String {
    format!(
        "\t\t<tr onclick=\"document.location='https://hentaiverse.org/{prefix}?s=Bazaar&amp;ss=mm&amp;filter=read&amp;mid={mid}'\">"
    )
}

fn row_head(prefix: &str, mid: &str, from: &str, subject: &str) -> String {
    format!("{}\n\t\t\t<td>{from}</td>\n\t\t\t<td>{subject}</td>", row_open(prefix, mid))
}

fn row(prefix: &str, mid: &str, cells: [&str; 4]) -> String {
    let [from, subject, sent, read] = cells;
    format!(
        "{}\n\t\t\t<td>{sent}</td>\n\t\t\t<td>{read}</td>",
        row_head(prefix, mid, from, subject)
    )
}

const IDENTITY_ANCHOR: &str = r#"</script></div><div id="mainpane">"#;
const IDENTITY_INJECTION: &str =
    r#"<div id="eqch_outer"></div><script type="text/javascript">let uid = 1000000;</script>"#;

/// 认证身份页：真实已读列表页在 `#mainpane` 注入唯一的身份声明。
fn identity_page(read_page: &str) -> String {
    Page::of(read_page).sub(IDENTITY_ANCHOR, &format!("{IDENTITY_ANCHOR}{IDENTITY_INJECTION}")).0
}

static CONSIGN_PAGES: LazyLock<HashMap<&'static str, String>> = LazyLock::new(|| {
    let multi_items = [("900001", "Fixture Blade"), ("900002", "Fixture Shield")];
    let multi_store =
        store(&[("900001", "Fixture Blade", BLADE_KEY), ("900002", "Fixture Shield", SHIELD_KEY)]);
    let same_name_store =
        store(&[("900001", "Fixture Blade", BLADE_KEY), ("900002", "Fixture Blade", SHIELD_KEY)]);
    let same_name = || {
        two_attached([("900001", "Fixture Blade"), ("900002", "Fixture Blade")], &same_name_store)
    };
    let same_name_list =
        attach_item("900001", "Fixture Blade") + &attach_item("900002", "Fixture Blade");
    let cod_text = r#"<div id="mmail_currentcod"><div class="fc4 fac fcb"><div>Requested Payment on Delivery: 1,234 credits</div></div></div>"#;
    let receipt_sender = |page: Page| {
        page.sub(r#"value="FixtureSeller""#, r#"value="MoogleMail""#)
            .sub(r#"value="FixtureBot""#, r#"value="FixtureSeller""#)
            .sub(r#"value="consign""#, r#"value="[RTS] consign""#)
    };
    let consign_row = |mid: &str| {
        row("isekai/", mid, ["FixtureSeller", "consign", "2026-11-02 03:45", "2026-11-02 03:45"])
    };
    let pages = [
        ("consign-detail-main-multi", two_attached(multi_items, &multi_store).0),
        (
            "consign-detail-isekai-multi",
            isekai_world(two_attached(
                [("910001", "Fixture Blade"), ("910002", "Fixture Shield")],
                &store(&[
                    ("910001", "Fixture Blade", BLADE_KEY),
                    ("910002", "Fixture Shield", SHIELD_KEY),
                ]),
            ))
            .0,
        ),
        (
            "consign-detail-main-duplicate-eid",
            two_attached([("900001", "Fixture Blade"); 2], &blade_store()).0,
        ),
        (
            "consign-detail-main-alias",
            two_attached(
                [("00042", "Fixture Blade"), ("42", "Fixture Shield")],
                &store(&[("42", "Fixture Blade", BLADE_KEY)]),
            )
            .0,
        ),
        ("consign-detail-main-same-name", same_name().0),
        ("consign-detail-main-unknown", text_attachment("Mystery Token").0),
        ("consign-detail-main-credits", text_attachment("49,000 Credits").0),
        (
            "consign-detail-main-bad-count",
            Page::of(DETAIL_SINGLE).sub("attach_count = 1;", "attach_count = 2;").0,
        ),
        (
            "consign-detail-main-cod",
            Page::of(DETAIL_SINGLE)
                .sub(
                    &format!("{}</div>", blade_item()),
                    &format!("{}</div>{cod_text}", blade_item()),
                )
                .sub("attach_cod = 0;", "attach_cod = 1234;")
                .0,
        ),
        (
            "consign-detail-main-wrong-recipient",
            Page::of(DETAIL_SINGLE).sub(r#"value="FixtureBot""#, r#"value="OtherBot""#).0,
        ),
        ("consign-detail-main-wrong-world", isekai_world(Page::of(DETAIL_SINGLE)).0),
        (
            "consign-take-after-main-single",
            after_take(Page::of(DETAIL_SINGLE), 1, &blade_item(), &blade_store()).0,
        ),
        (
            "consign-take-after-main-same-name",
            after_take(same_name(), 2, &same_name_list, &same_name_store).0,
        ),
        (
            "consign-return-receipt-main",
            receipt_sender(Page::of(DETAIL_SINGLE))
                .sub(
                    TEXTAREA_END,
                    "\n\n\nThis message was returned from FixtureBot, kupo!</textarea>",
                )
                .sub(RETURN_BUTTON, "")
                .sub(
                    &format!(r#"<div id="mmail_attachbuttons">{TAKE_BUTTON_0}</div>"#),
                    r#"<div id="mmail_attachbuttons"></div>"#,
                )
                .0,
        ),
        (
            "consign-list-main",
            Page::of(READ_MAIN)
                .sub(
                    &row_head("", "3125357", "MoogleMail", "[RTS] Auction payment overdue"),
                    &row_head("isekai/", "900001", "FixtureSeller", "consign"),
                )
                .sub(
                    &row(
                        "",
                        "3125358",
                        ["Pnfcgarl", "auction", "2026-11-02 03:44", "2026-11-02 03:46"],
                    ),
                    &consign_row("900002"),
                )
                .sub(&row_open("", "3125211"), &row_open("isekai/", "3125211"))
                .sub("<td>2026-11-01 14:00</td>", "<td>2026-11-01 13:55</td>")
                .0,
        ),
        (
            "consign-list-isekai",
            Page::of(READ_ISEKAI)
                .sub(
                    &row(
                        "isekai/",
                        "53",
                        [
                            "Ryroa nbiz",
                            "1 x Fixture Trinket",
                            "2026-11-01 14:46",
                            "2026-11-01 14:47",
                        ],
                    ),
                    &consign_row("910001"),
                )
                .sub(
                    &row(
                        "isekai/",
                        "2",
                        ["Ioabicbky", "1", "2026-11-01 09:59", "2026-11-01 10:00"],
                    ),
                    &row(
                        "isekai/",
                        "6",
                        ["Player", "sample", "2026-11-01 11:19", "2026-11-01 11:19"],
                    ),
                )
                .sub(
                    &row(
                        "isekai/",
                        "6",
                        ["Ioabicbky", "2", "2026-11-01 10:04", "2026-11-01 10:04"],
                    ),
                    &consign_row("910002"),
                )
                .0,
        ),
        ("consign-identity-main", identity_page(READ_MAIN)),
        ("consign-identity-isekai", identity_page(READ_ISEKAI)),
    ];
    pages.into_iter().collect()
});

/// 取一份寄售派生页（名字与旧文件主名一致，如 `consign-detail-main-multi`）；未知名字直接失败。
pub fn consign_fixture(name: &str) -> &'static str {
    CONSIGN_PAGES.get(name).unwrap_or_else(|| panic!("未知的寄售派生夹具：{name}")).as_str()
}
