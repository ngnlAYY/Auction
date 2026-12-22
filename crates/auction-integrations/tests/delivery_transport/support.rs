//! 召回与退件领取两组用例共用的投递 transport、投递领取、执行顺序与详情页派生。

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
use serde_json::Value;
use uuid::Uuid;

/// 真实采集并脱敏的已领取详情页。
pub const TAKEN: &str = include_str!("../fixtures/mooglemail/taken-3125358.html");

/// 把已领取详情页改为系统退件：发件人换成 `MoogleMail`，主题换成 `subject`。
pub fn as_system_return(page: &str, subject: &str) -> String {
    page.replacen("value=\"Pnfcgarl\"", "value=\"MoogleMail\"", 1).replacen(
        "value=\"auction\"",
        &format!("value=\"{subject}\""),
        1,
    )
}

/// 在已领取详情页上挂回一条可领取附件：领取按钮、附件列表与脚本里的计数和状态。
pub fn with_attachment(page: &str, label: &str) -> String {
    page.replacen(
        "<div id=\"mmail_attachbuttons\"></div>",
        "<div id=\"mmail_attachbuttons\"><img src=\"/y/mmail/attach_take.png\" \
         onclick=\"mooglemail.remove_attachment(0)\" /></div>",
        1,
    )
    .replacen(
        "<div id=\"mmail_attachinfo\">\n\t\t</div>",
        &format!(
            "<div id=\"mmail_attachinfo\"><div id=\"mmail_attachcount\"><div class=\"fc4 fac fcb\">\
             <div>1 / 10 items attached</div></div></div><div id=\"mmail_attachlist\"><div>\
             <div>{label}</div><div></div></div></div></div>"
        ),
        1,
    )
    .replacen("var attach_count = 0;", "var attach_count = 1;", 1)
    .replacen("var mail_state = 2;", "var mail_state = 1;", 1)
}

/// `request_timeout` 为单次请求的客户端 HTTP 预算。
pub fn transport_with_timeout(
    server: &MailDouble,
    request_timeout: Duration,
) -> MoogleMailDeliveryTransport {
    let client = MoogleMailClient::with_config(MoogleMailClientConfig {
        endpoint: server.endpoint(),
        maximum_response_bytes: 8 * 1024 * 1024,
        minimum_request_interval: Duration::from_millis(1),
        request_timeout,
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

/// 一次投递领取；租约与时间取当前时刻，尝试次数与 fence 相同。
pub fn delivery_claim(
    case: Uuid,
    origin_kind: &str,
    origin_id: String,
    recipient: &str,
    payload: Value,
    fencing_version: i64,
    worker_id: &str,
) -> DeliveryWorkClaim {
    let now = Timestamp::now();
    DeliveryWorkClaim {
        delivery_id: case,
        command_id: Uuid::from_u128(0x5e7),
        request_hash: RequestHash::new([7; 32]),
        origin_kind: origin_kind.to_owned(),
        origin_id,
        recipient: recipient.to_owned(),
        payload,
        lease_token: Uuid::new_v4(),
        lease_until: now + auction_time::Duration::minutes(2),
        fencing_version,
        attempt_count: u32::try_from(fencing_version).expect("尝试次数"),
        worker_id: worker_id.to_owned(),
        claimed_at: now,
        created_at: now,
    }
}

/// 以投递 Worker 的顺序执行一次：只读准备（取得原会话）后发出动作。成功给出外部引用与结果元数据，
/// 失败给出结果是否未知、失败码与结果元数据。
pub async fn prepare_and_send(
    transport: &MoogleMailDeliveryTransport,
    claim: DeliveryWorkClaim,
) -> Result<(String, Value), (bool, String, Value)> {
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
