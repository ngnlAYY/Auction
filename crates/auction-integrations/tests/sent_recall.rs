//! 付款违约召回（MoogleMail 回环替身 + 真实投递 transport）：Sent 详情召回的前置核对与证明。
//!
//! - 可召回且身份资产相符：发出一次召回 POST，重读 Sent 详情已无召回按钮，成功；
//! - 无召回按钮：确定性失败 `recall_unavailable`，不发出 POST；
//! - 收件人或资产不符：`preflight_unproven`（结果未知转人工），不发出 POST；
//! - 召回后邮件离开 Sent、同一 MID 作为系统结算退件回到收件箱：以收件箱观察为证明成功；
//! - 写入前邮件已回到收件箱：不发出 POST，直接成功。

// 测试夹具的固定值失败即测试失败；不对测试装配伪造回退。
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use auction_application::core::RequestHash;
use auction_application::delivery::{DeliveryTransport, DeliveryWorkClaim};
use auction_integrations::mooglemail::{
    MoogleMailClient, MoogleMailClientConfig, MoogleMailCookie, MoogleMailCredentialSet,
    MoogleMailDeliveryTransport, MoogleMailRuntimeCredential,
};
use auction_test_support::mooglemail::MailDouble;
use auction_test_support::stubs::{NoInvalidation, NoLoginKeys, ValidOwner};
use auction_time::Timestamp;
use serde_json::json;
use uuid::Uuid;

const SENT_DETAIL: &str = include_str!("fixtures/mooglemail/sentdetail-3125344.html");
const RECALL_BUTTON: &str =
    "<img src=\"/y/mmail/recallmail.png\" onclick=\"mooglemail.return_mail()\" />";
const TAKEN: &str = include_str!("fixtures/mooglemail/taken-3125358.html");
const MID: &str = "3125344";
/// 夹具中的收件人与挂着的 Credits。
const RECIPIENT: &str = "Obtbmjz";
const CREDITS: i64 = 98_980;

/// 召回后的 Sent 详情：召回按钮消失，其余照旧。
fn recalled_page() -> String {
    assert!(SENT_DETAIL.contains(RECALL_BUTTON), "夹具应含召回按钮");
    SENT_DETAIL.replacen(RECALL_BUTTON, "", 1)
}

/// 被召回的邮件回到收件箱后的详情：系统发件人、`[RTS] ` 加结算规范主题、附件可领取。退件沿用原
/// MID，替身不区分 Sent 与收件箱，按同一 MID 读取都得到这一页。
fn returned_inbox_page() -> String {
    TAKEN
        .replacen("value=\"Pnfcgarl\"", "value=\"MoogleMail\"", 1)
        .replacen(
            "value=\"auction\"",
            "value=\"[RTS] Auction equipment delivery [5b1c2a9e-1f0d-4c6b-9a7e-3d2f1e0c9b8a]\"",
            1,
        )
        .replacen(
            "<div id=\"mmail_attachbuttons\"></div>",
            "<div id=\"mmail_attachbuttons\"><img src=\"/y/mmail/attach_take.png\" \
             onclick=\"mooglemail.remove_attachment(0)\" /></div>",
            1,
        )
        .replacen(
            "<div id=\"mmail_attachinfo\">\n\t\t</div>",
            "<div id=\"mmail_attachinfo\"><div id=\"mmail_attachcount\"><div class=\"fc4 fac fcb\">\
             <div>1 / 10 items attached</div></div></div><div id=\"mmail_attachlist\"><div>\
             <div>90 Credits</div><div></div></div></div></div>",
            1,
        )
        .replacen("var attach_count = 0;", "var attach_count = 1;", 1)
        .replacen("var mail_state = 2;", "var mail_state = 1;", 1)
}

fn transport(server: &MailDouble) -> MoogleMailDeliveryTransport {
    let client = MoogleMailClient::with_config(MoogleMailClientConfig {
        endpoint: server.endpoint(),
        maximum_response_bytes: 8 * 1024 * 1024,
        minimum_request_interval: Duration::from_millis(1),
        request_timeout: Duration::from_secs(5),
    })
    .expect("loopback client");
    let credentials = MoogleMailCredentialSet::from_runtime_credentials(
        vec![MoogleMailRuntimeCredential {
            credential_id: Uuid::from_u128(0x7e7),
            state_version: 1,
            world: None,
            player_name: None,
            cookie: MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
                .expect("fixture cookie"),
        }],
        Arc::new(NoInvalidation),
        Some(Arc::new(ValidOwner)),
    )
    .expect("数据库来源凭据集合");
    MoogleMailDeliveryTransport::new(client, credentials, Arc::new(NoLoginKeys))
}

/// 付款违约召回的投递领取；`credits` 是冻结的预期资产。
fn recall_claim(recipient: &str, credits: i64) -> DeliveryWorkClaim {
    let now = Timestamp::now();
    let case = Uuid::new_v4();
    DeliveryWorkClaim {
        delivery_id: case,
        command_id: Uuid::from_u128(0x5e7),
        request_hash: RequestHash::new([7; 32]),
        origin_kind: "settlement_recovery_action".to_owned(),
        origin_id: format!("recovery:{case}"),
        recipient: recipient.to_owned(),
        payload: json!({
            "schema_version": 1, "operation": "return", "world": "main", "external_mail_id": MID,
            "template": null, "result_code": null, "user_key_user_id": null,
            "credits": credits, "cod": 0, "attachment_ids": [], "body": null,
        }),
        lease_token: Uuid::new_v4(),
        lease_until: now + auction_time::Duration::minutes(2),
        fencing_version: 1,
        attempt_count: 1,
        worker_id: "recall-test".to_owned(),
        claimed_at: now,
        created_at: now,
    }
}

/// 以投递 Worker 的顺序执行一次：授权准备后发出动作。
async fn execute(
    transport: &MoogleMailDeliveryTransport,
    claim: DeliveryWorkClaim,
) -> Result<(String, serde_json::Value), (bool, String, serde_json::Value)> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let prepared = transport
        .prepare_authorized(claim, deadline)
        .await
        .map_err(|error| (error.outcome_unknown, error.failure_code, error.result_metadata))?;
    prepared
        .into_send()
        .await
        .map(|result| (result.external_reference, result.result_metadata))
        .map_err(|error| (error.outcome_unknown, error.failure_code, error.result_metadata))
}

async fn double(before: String, after: String) -> MailDouble {
    let server = MailDouble::start().await.expect("loopback server");
    server.script_return_mail(MID, before, after);
    server
}

#[tokio::test]
async fn recallable_sent_mail_is_recalled_once_and_proven_by_reread() {
    let server = double(SENT_DETAIL.to_owned(), recalled_page()).await;
    let transport = transport(&server);

    let (reference, metadata) =
        execute(&transport, recall_claim(RECIPIENT, CREDITS)).await.expect("召回应成功");

    assert_eq!(reference, format!("mooglemail:main:return:{MID}"));
    assert_eq!(
        metadata,
        json!({
            "operation": "return",
            "external_mail_id": MID,
            "proof": "sent_recall_observed_v1",
            "expected_credits": CREDITS,
            "expected_cod": 0,
            "expected_attachment_ids": [],
        })
    );
    assert_eq!(server.return_counts(), (1, 1), "只发出一次召回 POST");
}

#[tokio::test]
async fn sent_mail_without_recall_button_fails_deterministically_without_post() {
    let server = double(recalled_page(), recalled_page()).await;
    let transport = transport(&server);

    let (unknown, code, metadata) =
        execute(&transport, recall_claim(RECIPIENT, CREDITS)).await.expect_err("无召回入口");

    assert_eq!(code, "recall_unavailable");
    assert!(!unknown, "写入前的确定性失败");
    assert_eq!(metadata["category"], "recall_unavailable");
    assert_eq!(metadata["write_started"], false);
    assert_eq!(server.return_counts(), (0, 0), "不发出 POST");
}

#[tokio::test]
async fn recipient_or_asset_mismatch_is_unproven_without_post() {
    let server = double(SENT_DETAIL.to_owned(), recalled_page()).await;
    let transport = transport(&server);

    let (unknown, code, _) =
        execute(&transport, recall_claim("SomeoneElse", CREDITS)).await.expect_err("收件人不符");
    assert_eq!((unknown, code.as_str()), (true, "preflight_unproven"));

    let (unknown, code, _) =
        execute(&transport, recall_claim(RECIPIENT, CREDITS + 1)).await.expect_err("资产不符");
    assert_eq!((unknown, code.as_str()), (true, "preflight_unproven"));

    assert_eq!(server.return_counts(), (0, 0), "不发出 POST");
}

/// 召回 POST 之后复读仍有召回按钮：不能证明召回，结果未知转人工。
#[tokio::test]
async fn recall_still_offered_after_post_is_unproven() {
    let server = double(SENT_DETAIL.to_owned(), SENT_DETAIL.to_owned()).await;
    let transport = transport(&server);

    let (unknown, code, _) =
        execute(&transport, recall_claim(RECIPIENT, CREDITS)).await.expect_err("复读仍可召回");

    assert_eq!((unknown, code.as_str()), (true, "write_unknown"));
    assert_eq!(server.return_counts().1, 1, "POST 只发一次，不自动重发");
}

/// 召回生效后邮件离开 Sent：重读 Sent 详情得到的不再是可解析的 Sent 页面，改以同一 MID 已作为
/// 系统结算退件回到收件箱为证明，不转人工。
#[tokio::test]
async fn recalled_mail_back_in_the_inbox_proves_the_recall() {
    let server = double(SENT_DETAIL.to_owned(), returned_inbox_page()).await;
    let transport = transport(&server);

    let (reference, metadata) =
        execute(&transport, recall_claim(RECIPIENT, CREDITS)).await.expect("召回应成功");

    assert_eq!(reference, format!("mooglemail:main:return:{MID}"));
    assert_eq!(metadata["proof"], "returned_inbox_observed_v1");
    assert_eq!(server.return_counts(), (1, 1), "只发出一次召回 POST");
}

/// 写入前邮件已回到收件箱（此前的召回已生效，或买家自行退回）：目标状态已成立，不发出 POST。
#[tokio::test]
async fn mail_already_back_in_the_inbox_succeeds_without_post() {
    let server = double(returned_inbox_page(), returned_inbox_page()).await;
    let transport = transport(&server);

    let (reference, metadata) =
        execute(&transport, recall_claim(RECIPIENT, CREDITS)).await.expect("已退回即成功");

    assert_eq!(reference, format!("mooglemail:main:return:{MID}"));
    assert_eq!(metadata["proof"], "returned_inbox_observed_v1");
    assert_eq!(server.return_counts(), (0, 0), "不发出 POST");
}
