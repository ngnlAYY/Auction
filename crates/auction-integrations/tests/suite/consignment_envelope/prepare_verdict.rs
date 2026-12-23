//! RT2 回归：处置准备失败时区分“没读到可判的页面”与“读得出来的页面给出否定结论”。
//!
//! 退件领取据此分流：前者长退避、永不终态，后者才转人工对账。这里锁定网关一侧的归类，并逐例
//! 断言零 POST（不变量 4、6）。页面由系统退件形状的派生件改写而来，不冒充真实样本。

use std::sync::Arc;
use std::time::{Duration, Instant};

use auction_integrations::mooglemail::{
    DispositionRequest, FrozenMailManifest, MoogleMailWorld, NotSentReason, PrepareNotSent,
    parse_consignment_detail,
};
use auction_test_support::mooglemail::{Fault, MailDouble};

use super::{
    BOT_NAME, BOT_UID, DETAIL_SINGLE, FixtureProfile, behavior_row, detail_cod, detail_take_after,
    detail_wrong_recipient, frozen_manifest, gateway, target_for,
};

const MID: &str = "900001";
const RTS_SUBJECT: &str =
    "[RTS] Consignment equipment handoff [0f3c2a9e-1f0d-4c6b-9a7e-3d2f1e0c9b8a]";
const OTHER_RTS_SUBJECT: &str =
    "[RTS] Consignment equipment handoff [7d1b5c44-2a3e-4f60-8b9d-0c1e2f3a4b5c]";
const TAKE_BUTTON: &str =
    r#"<img src="/y/mmail/takemail.png" onclick="mooglemail.remove_attachment(0)" />"#;

const ATTACH_LIST: &str = r#"<div id="mmail_attachlist"><div><div><div onmouseover="equips.set(900001,'mmail_attachlist',340,250)" onmouseout="equips.unset()">Fixture Blade</div></div><div></div></div></div>"#;
const EQSTORE: &str = r#"var dynjs_eqstore = {"900001":{"t":"Fixture Blade","k":"0123456789"}};"#;
const WORLD_MARKER: &str = "<p>Currently playing on Persistent</p>";

/// 夹具页 `#mmail_attachinfo` 的全部内容：附件数、附件列表与装备键脚本。
fn attach_info() -> String {
    format!(
        r#"<div id="mmail_attachcount"><div class="fc4 fac fcb"><div>1 / 10 items attached</div></div></div>{ATTACH_LIST}
<script type="text/javascript">
{EQSTORE}
</script>"#
    )
}

/// 系统退件形状：发件人 `MoogleMail`、主题带 `[RTS] ` 前缀、正文带退回后缀，COD 为 0。
fn system_rts(page: &str, subject: &str) -> String {
    let changed = page
        .replace(r#"value="FixtureSeller""#, r#"value="MoogleMail""#)
        .replace(r#"value="consign""#, &format!(r#"value="{subject}""#))
        .replacen(
            "</textarea>",
            "\n\nThis message was returned from FixtureBuyer, kupo!</textarea>",
            1,
        );
    assert!(changed.contains(subject) && changed.contains("returned from FixtureBuyer"));
    changed
}

fn replaced(page: &str, from: &str, to: &str) -> String {
    assert!(page.contains(from), "夹具页应含被改写的片段");
    page.replace(from, to)
}

/// 收件时冻结的系统退件清单：取自真实解析路径的观察。
fn frozen_rts() -> FrozenMailManifest {
    let mut row = behavior_row(MID);
    row.sender = "MoogleMail".to_owned();
    row.subject = RTS_SUBJECT.to_owned();
    parse_consignment_detail(
        system_rts(DETAIL_SINGLE, RTS_SUBJECT).as_bytes(),
        MoogleMailWorld::Main,
        &row,
    )
    .frozen_manifest()
    .expect("系统退件观察可冻结")
}

async fn take_failure(
    server: &MailDouble,
    frozen: FrozenMailManifest,
    profile: FixtureProfile,
) -> PrepareNotSent {
    let outcome =
        gateway(server, MoogleMailWorld::Main, &["FixtureSeller", "MoogleMail"], Arc::new(profile))
            .prepare_consignment_disposition(
                DispositionRequest::Take(target_for(frozen, 7)),
                Instant::now() + Duration::from_secs(3),
            )
            .await;
    let Err(failure) = outcome else { panic!("准备应当失败") };
    assert_eq!(server.write_requests(), 0, "准备失败不得外写");
    assert_eq!(server.take_counts(), (0, 0));
    failure
}

fn bot() -> FixtureProfile {
    FixtureProfile::new(BOT_UID, BOT_NAME)
}

async fn serving(page: String) -> MailDouble {
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(MID, page, detail_take_after().to_owned());
    server
}

/// 没读到可解析的页面：协议漂移、超大响应、身份证据没证明出来，都不是对这封信的结论。
#[tokio::test]
async fn rt2_unread_pages_are_not_page_verdicts() {
    let rts = system_rts(DETAIL_SINGLE, RTS_SUBJECT);

    let server = serving(rts.clone()).await;
    server.set_fault(Some(Fault::DetailProtocolDrift));
    let drift = take_failure(&server, frozen_rts(), bot()).await;
    // 替身回的是结构缺失的 HTML：读到了字节，但动作区解析不出。
    assert_eq!(
        drift,
        PrepareNotSent { reason: NotSentReason::ActionUnavailable, page_verdict: false }
    );

    // 响应超过客户端上限（8 MiB）：读取被截断，页面内容不可信。
    let oversized = replaced(&rts, "</body>", &format!("<!--{}--></body>", "x".repeat(9 << 20)));
    let server = serving(oversized).await;
    let too_large = take_failure(&server, frozen_rts(), bot()).await;
    assert_eq!(
        too_large,
        PrepareNotSent { reason: NotSentReason::RequestInvalid, page_verdict: false }
    );

    // 会话的认证 UID 与论坛档案对不上：失败的是身份证据，不是“收件人变了”。
    let server = serving(rts).await;
    let unproven =
        take_failure(&server, frozen_rts(), FixtureProfile::new("2000000", BOT_NAME)).await;
    assert_eq!(
        unproven,
        PrepareNotSent { reason: NotSentReason::IdentityChanged, page_verdict: false }
    );
    assert_eq!(server.read_requests(), 0, "身份没证明出来时不读目标页");
}

/// 动作区解析不出与清单解析降级：解析器不区分“页面如此”与“格式变了”，一律不当作页面结论。
/// 系统退件“有附件但不可领取”“带清单外资产”因此走长退避、没有自动出口。
#[tokio::test]
async fn rt2_unparsed_action_area_and_degraded_manifest_are_not_page_verdicts() {
    let rts = system_rts(DETAIL_SINGLE, RTS_SUBJECT);

    let server = serving(replaced(&rts, TAKE_BUTTON, "")).await;
    let unclaimable = take_failure(&server, frozen_rts(), bot()).await;
    assert_eq!(
        unclaimable,
        PrepareNotSent { reason: NotSentReason::ActionUnavailable, page_verdict: false }
    );

    let extra = replaced(
        &replaced(
            &replaced(&rts, "1 / 10 items attached", "2 / 10 items attached"),
            "var attach_count = 1;",
            "var attach_count = 2;",
        ),
        "Fixture Blade</div></div><div></div></div></div>",
        "Fixture Blade</div></div><div></div></div><div><div><div onmouseover=\"common.show_itemc_box(11191)\" onmouseout=\"common.hide_popup_box()\">3x Health Potion</div></div><div></div></div></div>",
    );
    let server = serving(extra).await;
    let extra_assets = take_failure(&server, frozen_rts(), bot()).await;
    assert_eq!(
        extra_assets,
        PrepareNotSent { reason: NotSentReason::ActionUnavailable, page_verdict: false }
    );

    // 格式漂移：附件数报 0、却留着空的附件列表节点且状态仍为未领取。动作区解析器拒绝这种形状，
    // 落在“读不出”。真实的已领取页不是这个样子，见 rt2_taken_page_is_a_page_verdict。
    let mut drifted_page = system_rts(DETAIL_SINGLE, RTS_SUBJECT);
    for (from, to) in [
        (TAKE_BUTTON, ""),
        ("1 / 10 items attached", "0 / 10 items attached"),
        (ATTACH_LIST, r#"<div id="mmail_attachlist"></div>"#),
        (EQSTORE, "var dynjs_eqstore = {};"),
        ("var attach_count = 1;", "var attach_count = 0;"),
    ] {
        drifted_page = replaced(&drifted_page, from, to);
    }
    let server = serving(drifted_page).await;
    let drifted = take_failure(&server, frozen_rts(), bot()).await;
    assert_eq!(
        drifted,
        PrepareNotSent { reason: NotSentReason::ActionUnavailable, page_verdict: false }
    );

    // 装备键脚本读不出：附件身份未判，清单比对不上但不能说“信变了”。
    let keyless = replaced(&rts, EQSTORE, "var dynjs_eqstore = {};");
    let server = serving(keyless).await;
    let degraded = take_failure(&server, frozen_rts(), bot()).await;
    assert_eq!(
        degraded,
        PrepareNotSent { reason: NotSentReason::ManifestChanged, page_verdict: false }
    );

    // 只有页面的世界声明读不出（文案改了、节点没了）：动作区与清单照常，但这是全站级的文案
    // 漂移，不能据此把所有到期的退件 Take 一起判成“信变了”。
    for world_text in ["<p>Now playing in Persistent</p>", ""] {
        let unmarked = replaced(&rts, WORLD_MARKER, world_text);
        let server = serving(unmarked).await;
        let failure = take_failure(&server, frozen_rts(), bot()).await;
        assert_eq!(
            failure,
            PrepareNotSent { reason: NotSentReason::ManifestChanged, page_verdict: false },
            "世界声明 {world_text:?}"
        );
    }
}

/// 附件已被领走的页面（例如人工在游戏内领取）：结构取自真实的已领取采集件
/// `taken-3125358.html`——附件数 0、状态 2、没有领取按钮与附件列表、正文多一行
/// “Removed attachment”。页面读得出来，它确凿地不再是冻结的那封信，转人工对账。
#[tokio::test]
async fn rt2_taken_page_is_a_page_verdict() {
    let mut taken_page = system_rts(DETAIL_SINGLE, RTS_SUBJECT);
    for (from, to) in [
        (TAKE_BUTTON, ""),
        (attach_info().as_str(), ""),
        ("var attach_count = 1;", "var attach_count = 0;"),
        ("var mail_state = 1;", "var mail_state = 2;"),
        ("</textarea>", "\n\nRemoved attachment: Fixture Blade</textarea>"),
    ] {
        taken_page = replaced(&taken_page, from, to);
    }
    let server = serving(taken_page).await;
    let taken = take_failure(&server, frozen_rts(), bot()).await;
    assert_eq!(
        taken,
        PrepareNotSent { reason: NotSentReason::ManifestChanged, page_verdict: true }
    );
}

/// 页面读得出来并给出否定结论：清单确实变了、收件人不是会话角色、原信带 COD。
#[tokio::test]
async fn rt2_readable_pages_give_page_verdicts() {
    let server = serving(system_rts(DETAIL_SINGLE, OTHER_RTS_SUBJECT)).await;
    let swapped = take_failure(&server, frozen_rts(), bot()).await;
    assert_eq!(
        swapped,
        PrepareNotSent { reason: NotSentReason::ManifestChanged, page_verdict: true }
    );

    let server = serving(detail_wrong_recipient().to_owned()).await;
    let recipient =
        take_failure(&server, frozen_manifest(detail_wrong_recipient(), MID), bot()).await;
    assert_eq!(
        recipient,
        PrepareNotSent { reason: NotSentReason::IdentityChanged, page_verdict: true }
    );

    let server = serving(detail_cod().to_owned()).await;
    let cod = take_failure(&server, frozen_manifest(detail_cod(), MID), bot()).await;
    assert_eq!(
        cod,
        PrepareNotSent { reason: NotSentReason::ActionUnavailable, page_verdict: true }
    );
}
