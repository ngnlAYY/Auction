//! 投递可用性闸门回归：六种通知来源在凭据缺失或账号忙时都必须释放 claim；以及发送前解码
//! 与渲染按模板表放行：表内每个通知都能发出，越界的来源、结果码、key 引用、正文与世界都无效。

use std::{sync::Arc, time::Duration};

use auction_application::admin::AdminCredentialRuntimeOwnership;
use auction_application::core::ApplicationFuture;
use auction_application::core::{ApplicationError, RequestHash};
use auction_application::delivery::{
    DELIVERY_PREFLIGHT_TIMEOUT, DeliveryTransport, DeliveryWorkClaim,
};
use auction_application::mail::{
    EquipmentRejectionReason, MailDeliveryOrigin, MailLoginKey, MailLoginKeyReader,
    MailNotificationField, MailNotificationTemplate,
};
use auction_domain::consignment::{ProofValidatorStatus, RemovedMarker};
use auction_test_support::mooglemail::{Fault, MailDouble};
use auction_time::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use super::cash_take::CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION;
use super::disposition::{
    CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, DispositionAction, proof_digest, take_validator,
};
use crate::clients::mooglemail::parser::{
    FrozenMailAttachment, FrozenMailManifest, TakeReceiptObservation,
};
use crate::clients::mooglemail::test_support::{NoInvalidation, NoLoginKeys, loopback_client};
use crate::clients::mooglemail::transport::{decode_payload, equipment_rejection_copy};
use crate::clients::mooglemail::{
    MoogleMailClient, MoogleMailCookie, MoogleMailCredentialSet, MoogleMailDeliveryTransport,
    MoogleMailErrorCategory, MoogleMailRuntimeCredential, MoogleMailWorld,
};
use crate::clients::owner_probe::fixture::GatedOwnership;

const COOKIE: &str = "ipb_member_id=fixture; ipb_pass_hash=fixture";

fn client(endpoint: url::Url) -> MoogleMailClient {
    loopback_client(endpoint, Duration::from_secs(5))
}

fn offline_client() -> MoogleMailClient {
    // 闸门只读进程内状态，不发网络；回环地址只为通过 endpoint 校验。
    client(url::Url::parse("http://127.0.0.1:9/").expect("loopback endpoint"))
}

fn transport(
    client: MoogleMailClient,
    credentials: MoogleMailCredentialSet,
) -> MoogleMailDeliveryTransport {
    MoogleMailDeliveryTransport::new(client, credentials, Arc::new(NoLoginKeys))
}

fn claim(
    origin_kind: &str,
    origin_id: String,
    command_id: Uuid,
    payload: Value,
) -> DeliveryWorkClaim {
    let now = Timestamp::now();
    DeliveryWorkClaim {
        delivery_id: Uuid::new_v4(),
        command_id,
        request_hash: RequestHash::new([7; 32]),
        origin_kind: origin_kind.to_owned(),
        origin_id,
        recipient: "FixtureRecipient".to_owned(),
        payload,
        lease_token: Uuid::new_v4(),
        lease_until: now,
        fencing_version: 1,
        attempt_count: 0,
        worker_id: "fixture-worker".to_owned(),
        claimed_at: now,
        created_at: now,
    }
}

fn send_payload(
    world: &str,
    external_mail_id: &str,
    template: &str,
    result_code: &str,
    body: Option<&str>,
) -> Value {
    json!({
        "schema_version": 1,
        "operation": "send",
        "world": world,
        "external_mail_id": external_mail_id,
        "template": template,
        "result_code": result_code,
        "body": body,
        "user_key_user_id": null,
        "credits": 0,
        "cod": 0,
        "attachment_ids": [],
    })
}

/// 通知来源闭集中每一种来源的合法 payload；顺序与 `is_notification_origin` 一致。
fn notification_claims() -> Vec<DeliveryWorkClaim> {
    let body = Some("fixture notification body");
    let lot_watch_command = Uuid::new_v4();
    let alert_batch = Uuid::new_v4();
    let seller_summary_command = Uuid::new_v4();
    vec![
        claim(
            "mail_intake",
            "main:3125357:send".to_owned(),
            Uuid::new_v4(),
            send_payload("main", "3125357", "register_result", "blacklisted", None),
        ),
        claim(
            "settlement_recovery_action",
            format!("recovery:{}", Uuid::new_v4()),
            Uuid::new_v4(),
            send_payload(
                "main",
                "recovery-reminder-fixture",
                "recovery_payment_reminder",
                "payment_overdue",
                None,
            ),
        ),
        claim(
            "operations_alert",
            format!("operations_alert:{alert_batch}"),
            Uuid::new_v4(),
            send_payload(
                "main",
                &format!("operations-alert:{alert_batch}"),
                "operations_alert",
                "operations_alert",
                body,
            ),
        ),
        claim(
            "lot_watch",
            format!("lot_watch:{lot_watch_command}"),
            lot_watch_command,
            send_payload("main", &lot_watch_command.to_string(), "lot_watch", "outbid", body),
        ),
        claim(
            "seller_summary",
            "seller_summary:fixture".to_owned(),
            seller_summary_command,
            send_payload(
                "main",
                &seller_summary_command.to_string(),
                "auction_seller_summary",
                "summary",
                body,
            ),
        ),
        claim(
            "season_reminder",
            "season_reminder:fixture".to_owned(),
            Uuid::new_v4(),
            send_payload(
                "isekai",
                "season-end:2026-11-01T09:00:00Z",
                "isekai_season_reminder",
                "season_end",
                body,
            ),
        ),
        claim(
            "consignment_notice",
            "consignment_notice:7b0c1e2a-4d5f-4a6b-8c9d-0e1f2a3b4c5d".to_owned(),
            Uuid::new_v4(),
            send_payload(
                "isekai",
                "consignment-notice:7b0c1e2a-4d5f-4a6b-8c9d-0e1f2a3b4c5d",
                "consignment_season_notice",
                "season_preclose",
                body,
            ),
        ),
    ]
}

/// 非法载荷必须进入正式发送路径确定失败，闸门不能把它们永久留在 pending。
fn invalid_claims() -> Vec<DeliveryWorkClaim> {
    let seller_summary_command = Uuid::new_v4();
    vec![
        // 卖方汇总只允许主世界。
        claim(
            "seller_summary",
            "seller_summary:fixture".to_owned(),
            seller_summary_command,
            send_payload(
                "isekai",
                &seller_summary_command.to_string(),
                "auction_seller_summary",
                "summary",
                Some("fixture notification body"),
            ),
        ),
        // 换季提醒必须携带冻结正文。
        claim(
            "season_reminder",
            "season_reminder:fixture".to_owned(),
            Uuid::new_v4(),
            send_payload(
                "isekai",
                "season-end:2026-11-01T09:00:00Z",
                "isekai_season_reminder",
                "season_end",
                None,
            ),
        ),
        // 换季提醒的冻结边界必须是秒精度 UTC 时刻，与入队校验和发送围栏同口径。
        claim(
            "season_reminder",
            "season_reminder:fixture".to_owned(),
            Uuid::new_v4(),
            send_payload(
                "isekai",
                "season-end:fixture",
                "isekai_season_reminder",
                "season_end",
                Some("fixture notification body"),
            ),
        ),
        claim("unknown_origin", "fixture".to_owned(), Uuid::new_v4(), json!({})),
    ]
}

/// 旧结算 Return 不依赖凭据：闸门放行后由正式路径隔离为人工核对。
fn settlement_return_claim() -> DeliveryWorkClaim {
    claim(
        "settlement",
        Uuid::new_v4().to_string(),
        Uuid::new_v4(),
        json!({
            "schema_version": 1,
            "operation": "return",
            "world": "main",
            "external_mail_id": "3125357",
        }),
    )
}

fn assert_fixtures_decode(claims: &[DeliveryWorkClaim]) {
    for claim in claims {
        assert!(decode_payload(claim).is_ok(), "{} 夹具必须是合法 payload", claim.origin_kind);
    }
}

#[test]
fn gate_admits_every_notification_origin_when_credentials_and_account_are_ready() {
    let claims = notification_claims();
    assert_fixtures_decode(&claims);
    let transport =
        transport(offline_client(), MoogleMailCredentialSet::new(COOKIE).expect("fixture cookie"));

    for claim in &claims {
        assert!(transport.available(claim), "{} 在凭据就绪时应放行", claim.origin_kind);
    }
}

#[test]
fn gate_releases_every_notification_origin_without_credentials() {
    let claims = notification_claims();
    assert_fixtures_decode(&claims);
    let credentials = MoogleMailCredentialSet::from_runtime_credentials(
        Vec::new(),
        Arc::new(NoInvalidation),
        None,
    )
    .expect("empty runtime credential set");
    let transport = transport(offline_client(), credentials);

    for claim in &claims {
        assert!(!transport.available(claim), "{} 在凭据缺失时必须释放 claim", claim.origin_kind);
    }
    for claim in invalid_claims() {
        assert!(transport.available(&claim), "非法 {} 必须进入正式失败路径", claim.origin_kind);
    }
    assert!(transport.available(&settlement_return_claim()));
}

#[tokio::test]
async fn gate_releases_every_notification_origin_while_account_is_busy() {
    let claims = notification_claims();
    assert_fixtures_decode(&claims);
    let server = MailDouble::start().await.expect("loopback server");
    let client = client(server.endpoint());
    let transport =
        transport(client.clone(), MoogleMailCredentialSet::new(COOKIE).expect("fixture cookie"));
    let cookie = MoogleMailCookie::new(COOKIE).expect("fixture cookie");
    server.set_fault(Some(Fault::AccountBusy));
    // 两个世界各命中一次战斗页，打开各自的熔断窗口；克隆客户端共享同一熔断状态。
    for world in [MoogleMailWorld::Main, MoogleMailWorld::Isekai] {
        let target = client.inbox_page(world, 0).expect("inbox target");
        let error = client.get(&target, &cookie).await.expect_err("battle page");
        assert_eq!(error.category, MoogleMailErrorCategory::AccountBusy);
    }
    let requests = server.read_requests();

    for claim in &claims {
        assert!(!transport.available(claim), "{} 在账号忙时必须释放 claim", claim.origin_kind);
    }
    for claim in invalid_claims() {
        assert!(transport.available(&claim), "非法 {} 必须进入正式失败路径", claim.origin_kind);
    }
    assert!(transport.available(&settlement_return_claim()));
    // 闸门只读进程内熔断状态，不能消耗窗口内的只读探测。
    assert_eq!(server.read_requests(), requests);
}

/// 零 Credits 通知的准备卡在 compose 预检时，整体越过准备截止只能按准备超时延期：通知不读
/// 资金证据，不得冒充现金授权失败，也不进入写入未知。
#[tokio::test]
async fn notification_preparation_overrun_is_a_preflight_timeout() {
    let server = MailDouble::start().await.expect("loopback server");
    // compose 预检 2 秒后才回应，晚于 300 毫秒的准备截止，早于客户端自身 5 秒请求超时。
    server.set_fault(Some(Fault::Timeout(Duration::from_secs(2))));
    let transport = MoogleMailDeliveryTransport::new(
        client(server.endpoint()),
        MoogleMailCredentialSet::new(COOKIE).expect("fixture cookie"),
        Arc::new(FixtureLoginKeys),
    );
    let claim = notification_claims().remove(0);
    assert_eq!(claim.payload["credits"], json!(0), "用例必须是零 Credits 通知");

    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    let Err(error) = transport.prepare_authorized(claim, deadline).await else {
        panic!("compose 预检未回应时准备不能成功");
    };
    assert_eq!(error.failure_code, DELIVERY_PREFLIGHT_TIMEOUT);
    assert!(!error.outcome_unknown, "准备期没有外部写入，不能转人工对账");
    assert_eq!(error.result_metadata["write_started"], json!(false));
    assert_eq!(server.write_requests(), 0);
}

/// 渲染登录 key 回信用的固定 canonical key；只存在于本测试进程。
struct FixtureLoginKeys;

impl MailLoginKeyReader for FixtureLoginKeys {
    fn read(&self, _user_id: Uuid) -> ApplicationFuture<'_, MailLoginKey> {
        Box::pin(async {
            MailLoginKey::from_encoded(&"A".repeat(43)).map_err(ApplicationError::from)
        })
    }
}

/// 按来源生成满足 origin_id / external_mail_id 形状的通知 claim，模板相关字段取自模板表，
/// 只让模板约束决定解码结论。
fn bound_claim(
    template: MailNotificationTemplate,
    origin: MailDeliveryOrigin,
    result_code: &str,
) -> DeliveryWorkClaim {
    let binding = template.binding();
    let world = binding.world.unwrap_or("main");
    let command_id = Uuid::new_v4();
    let (origin_id, external_mail_id) = match origin {
        MailDeliveryOrigin::MailIntake => (format!("{world}:4242:send"), "4242".to_owned()),
        MailDeliveryOrigin::SettlementRecoveryAction => {
            (format!("recovery:{}", Uuid::new_v4()), "4242".to_owned())
        }
        MailDeliveryOrigin::SettlementReturnAction => {
            (format!("settlement_return:{}", Uuid::new_v4()), "4242".to_owned())
        }
        MailDeliveryOrigin::OperationsAlert => {
            let batch_id = Uuid::new_v4();
            (format!("operations_alert:{batch_id}"), format!("operations-alert:{batch_id}"))
        }
        MailDeliveryOrigin::LotWatch => (format!("lot_watch:{command_id}"), command_id.to_string()),
        MailDeliveryOrigin::SellerSummary => {
            (format!("seller_summary:{}:alice", Uuid::new_v4()), command_id.to_string())
        }
        MailDeliveryOrigin::SeasonReminder => (
            "season_reminder:1793523600:alice".to_owned(),
            "season-end:2026-11-01T09:00:00Z".to_owned(),
        ),
        MailDeliveryOrigin::ConsignmentNotice => {
            let notice_id = Uuid::new_v4();
            (format!("consignment_notice:{notice_id}"), format!("consignment-notice:{notice_id}"))
        }
        MailDeliveryOrigin::ConsignmentDisposition => {
            (format!("consignment:{}:{}", Uuid::new_v4(), Uuid::new_v4()), "4242".to_owned())
        }
    };
    let body = (binding.body == MailNotificationField::Required).then_some("Frozen notice body");
    let mut payload = send_payload(world, &external_mail_id, template.as_str(), result_code, body);
    if binding.user_key == MailNotificationField::Required {
        payload["user_key_user_id"] = json!(Uuid::new_v4());
    }
    claim(origin.as_str(), origin_id, command_id, payload)
}

/// 发送前解码逐模板按模板表放行：闭集内每个结果码都能解码，来源、结果码、key 引用、冻结正文
/// 与固定世界任一越界都判为无效载荷。
#[test]
fn send_decoding_follows_the_template_binding() {
    for template in MailNotificationTemplate::ALL {
        let binding = template.binding();
        for code in binding.result_codes {
            let claim = bound_claim(template, binding.origin, code);
            assert!(decode_payload(&claim).is_ok(), "{template:?}/{code}");
        }
        let code = binding.result_codes[0];
        let valid = || bound_claim(template, binding.origin, code);
        let mut invalid = MailDeliveryOrigin::ALL
            .into_iter()
            .filter(|origin| *origin != binding.origin)
            .map(|origin| ("other origin", bound_claim(template, origin, code)))
            .collect::<Vec<_>>();
        let mut claim = valid();
        claim.payload["result_code"] = json!("unknown_result_code");
        invalid.push(("unknown result code", claim));
        let mut claim = valid();
        claim.payload["result_code"] = Value::Null;
        invalid.push(("missing result code", claim));
        let mut claim = valid();
        claim.payload["user_key_user_id"] = match binding.user_key {
            MailNotificationField::Required => Value::Null,
            MailNotificationField::Optional => json!(Uuid::nil()),
            MailNotificationField::Forbidden => json!(Uuid::new_v4()),
        };
        invalid.push(("flipped user key", claim));
        let mut claim = valid();
        claim.payload["body"] = match binding.body {
            MailNotificationField::Required => Value::Null,
            MailNotificationField::Optional => json!(" padded body "),
            MailNotificationField::Forbidden => json!("Injected body"),
        };
        invalid.push(("flipped body", claim));
        if binding.user_key == MailNotificationField::Required {
            // 回归：发送端曾只要求存在 key 引用，nil 用户 ID 要到读取 key 时才失败。
            let mut claim = valid();
            claim.payload["user_key_user_id"] = json!(Uuid::nil());
            invalid.push(("nil user key", claim));
        }
        if binding.body == MailNotificationField::Required {
            let mut claim = valid();
            claim.payload["body"] = json!(" padded body ");
            invalid.push(("padded body", claim));
        }
        if let Some(world) = binding.world {
            let mut claim = valid();
            claim.payload["world"] = json!(if world == "main" { "isekai" } else { "main" });
            invalid.push(("other world", claim));
        }
        for (case, claim) in invalid {
            assert!(decode_payload(&claim).is_err(), "{template:?}: {case}");
        }
    }
}

/// 拒收文案表与模板表的结果码闭集相等：闭集内每个结果码都解析为拒收原因，且原因逐项等于
/// 枚举闭集；文案表的键就是枚举（穷举 match），每个原因的说明非空且互不相同。
#[test]
fn equipment_rejection_copy_matches_the_bound_result_codes() {
    let bound = MailNotificationTemplate::AuctionEquipmentRejected
        .binding()
        .result_codes
        .iter()
        .map(|code| EquipmentRejectionReason::from_code(code))
        .collect::<Vec<_>>();
    assert_eq!(bound, EquipmentRejectionReason::ALL.map(Some));
    let mut reasons = std::collections::HashSet::new();
    for reason in EquipmentRejectionReason::ALL {
        let (reason_text, next_steps) = equipment_rejection_copy(reason);
        assert!(!reason_text.is_empty() && !next_steps.is_empty(), "{reason:?} 缺少说明文案");
        assert!(reasons.insert(reason_text), "{reason:?} 的说明与其他原因重复");
    }
}

/// 领取与退回 claim：来源身份由调用方给出，模板字段全空。
fn asset_claim(
    origin: MailDeliveryOrigin,
    operation: &str,
    origin_id: String,
    command_id: Uuid,
    external_mail_id: &str,
    attachment_ids: &[&str],
) -> DeliveryWorkClaim {
    claim(
        origin.as_str(),
        origin_id,
        command_id,
        json!({
            "schema_version": 1,
            "operation": operation,
            "world": "main",
            "external_mail_id": external_mail_id,
            "template": null,
            "result_code": null,
            "body": null,
            "user_key_user_id": null,
            "credits": 0,
            "cod": 0,
            "attachment_ids": attachment_ids,
        }),
    )
}

/// 发送前解码与入队、资产冲突排除同一口径：非规范 UUID、全零与 33 位附件 ID、超长
/// external_mail_id、闭集外的来源 × 操作组合与未由命令 ID 派生的卖方汇总邮件 ID 都是无效载荷；
/// 同形的规范值照常解码。
#[test]
fn send_decoding_rejects_shapes_outside_the_unified_judgement() {
    let recovery_id = Uuid::new_v4();
    let reminder = || {
        let mut claim = bound_claim(
            MailNotificationTemplate::RecoveryPaymentReminder,
            MailDeliveryOrigin::SettlementRecoveryAction,
            "payment_overdue",
        );
        claim.origin_id = format!("recovery:{recovery_id}");
        claim
    };
    assert!(decode_payload(&reminder()).is_ok());
    for origin_id in [
        format!("recovery:{}", recovery_id.to_string().to_uppercase()),
        format!("recovery:{}", recovery_id.simple()),
        format!("recovery:urn:uuid:{recovery_id}"),
        format!("recovery:{}", Uuid::nil()),
    ] {
        let mut claim = reminder();
        claim.origin_id = origin_id;
        assert!(decode_payload(&claim).is_err(), "{}", claim.origin_id);
    }
    let mut alert = bound_claim(
        MailNotificationTemplate::OperationsAlert,
        MailDeliveryOrigin::OperationsAlert,
        "operations_alert",
    );
    assert!(decode_payload(&alert).is_ok());
    let upper_batch = Uuid::new_v4().to_string().to_uppercase();
    alert.origin_id = format!("operations_alert:{upper_batch}");
    alert.payload["external_mail_id"] = json!(format!("operations-alert:{upper_batch}"));
    assert!(decode_payload(&alert).is_err(), "大写批次 UUID 必须判为无效载荷");
    let mut summary = bound_claim(
        MailNotificationTemplate::AuctionSellerSummary,
        MailDeliveryOrigin::SellerSummary,
        "summary",
    );
    assert!(decode_payload(&summary).is_ok());
    summary.payload["external_mail_id"] = json!(Uuid::new_v4().to_string());
    assert!(decode_payload(&summary).is_err(), "卖方汇总邮件 ID 必须由命令 ID 派生");

    let take = |attachments: &[&str]| {
        asset_claim(
            MailDeliveryOrigin::MailIntake,
            "take",
            "main:4242:take".to_owned(),
            Uuid::new_v4(),
            "4242",
            attachments,
        )
    };
    assert!(decode_payload(&take(&["007", &"9".repeat(32)])).is_ok());
    for attachments in [&["000"][..], &["0"], &[&"1".repeat(33)], &["5", "5"]] {
        assert!(decode_payload(&take(attachments)).is_err(), "{attachments:?}");
    }
    for (length, valid) in [(256, true), (257, false)] {
        let mail_id = "7".repeat(length);
        let claim = asset_claim(
            MailDeliveryOrigin::MailIntake,
            "return",
            format!("main:{mail_id}:return"),
            Uuid::new_v4(),
            &mail_id,
            &["4242"],
        );
        assert_eq!(decode_payload(&claim).is_ok(), valid, "{length} 字节 external_mail_id");
    }

    let recovery = format!("recovery:{recovery_id}");
    let recovery_take = asset_claim(
        MailDeliveryOrigin::SettlementRecoveryAction,
        "take",
        recovery.clone(),
        Uuid::new_v4(),
        "4242",
        &["100", "200"],
    );
    assert!(decode_payload(&recovery_take).is_ok());
    let unsorted = asset_claim(
        MailDeliveryOrigin::SettlementRecoveryAction,
        "take",
        recovery.clone(),
        Uuid::new_v4(),
        "4242",
        &["200", "100"],
    );
    assert!(decode_payload(&unsorted).is_err(), "恢复领取附件必须升序");
    // 付款违约召回：Return 作用于 Sent 侧原邮件，带冻结资产且附件同样严格升序。
    let recall = |attachments: &[&str]| {
        asset_claim(
            MailDeliveryOrigin::SettlementRecoveryAction,
            "return",
            recovery.clone(),
            Uuid::new_v4(),
            "4242",
            attachments,
        )
    };
    assert!(decode_payload(&recall(&["100", "200"])).is_ok());
    assert!(decode_payload(&recall(&["200", "100"])).is_err(), "恢复召回附件必须升序");
    let lot_watch = Uuid::new_v4();
    let summary_command = Uuid::new_v4();
    let alert_batch = Uuid::new_v4();
    for (origin, operation, origin_id, command_id, external_mail_id) in [
        (
            MailDeliveryOrigin::LotWatch,
            "take",
            format!("lot_watch:{lot_watch}"),
            lot_watch,
            lot_watch.to_string(),
        ),
        (
            MailDeliveryOrigin::SellerSummary,
            "return",
            format!("seller_summary:{summary_command}:alice"),
            summary_command,
            summary_command.to_string(),
        ),
        (
            MailDeliveryOrigin::SeasonReminder,
            "take",
            "season_reminder:1793523600:alice".to_owned(),
            Uuid::new_v4(),
            "season-end:2026-11-01T09:00:00Z".to_owned(),
        ),
        (
            MailDeliveryOrigin::ConsignmentNotice,
            "take",
            "consignment_notice:7b0c1e2a-4d5f-4a6b-8c9d-0e1f2a3b4c5d".to_owned(),
            Uuid::new_v4(),
            "consignment-notice:7b0c1e2a-4d5f-4a6b-8c9d-0e1f2a3b4c5d".to_owned(),
        ),
        (
            MailDeliveryOrigin::OperationsAlert,
            "take",
            format!("operations_alert:{alert_batch}"),
            Uuid::new_v4(),
            format!("operations-alert:{alert_batch}"),
        ),
    ] {
        let claim =
            asset_claim(origin, operation, origin_id, command_id, &external_mail_id, &["4242"]);
        assert!(decode_payload(&claim).is_err(), "{origin:?}/{operation}");
    }
}

/// 已删除的论坛回执与其他表外模板一样，发送前解码判为无效载荷。
#[test]
fn retired_forum_notice_is_an_invalid_payload() {
    let mut claim = bound_claim(
        MailNotificationTemplate::AuctionNoAttachments,
        MailDeliveryOrigin::MailIntake,
        "auction_no_attachments",
    );
    claim.payload["template"] = json!("forum_auction_notice");
    claim.payload["result_code"] = json!("forum_auction_notice");
    assert!(decode_payload(&claim).is_err());
}

/// 模板表以发送端实际能发出的集合为准：每个模板的每个结果码都能完成解码与渲染（冻结正文
/// 模板直接发送创建时的正文），表内不允许出现入队成功却只能在发送前判为无效载荷的组合。
#[tokio::test]
async fn every_bound_notification_renders_for_send() {
    let transport = MoogleMailDeliveryTransport::new(
        offline_client(),
        MoogleMailCredentialSet::new(COOKIE).expect("fixture cookie"),
        Arc::new(FixtureLoginKeys),
    );
    for template in MailNotificationTemplate::ALL {
        let binding = template.binding();
        for code in binding.result_codes {
            let rendered =
                transport.render_send(&bound_claim(template, binding.origin, code)).await;
            assert!(matches!(rendered, Ok(Some(_))), "{template:?}/{code}: {:?}", rendered.err());
        }
    }
}

/// 付款提醒（暂定文案，待维护者定稿）经通用投递的正规入队形状能被渲染：主题固定、正文取冻结值，
/// 不得被判为 `invalid_payload`；缺冻结正文则失败关闭。
#[tokio::test]
async fn consignment_payment_reminder_renders_from_the_frozen_body() {
    let transport = MoogleMailDeliveryTransport::new(
        offline_client(),
        MoogleMailCredentialSet::new(COOKIE).expect("fixture cookie"),
        Arc::new(FixtureLoginKeys),
    );
    let template = MailNotificationTemplate::ConsignmentPaymentReminder;
    let binding = template.binding();
    let code = auction_application::consignment::CONSIGNMENT_PAYMENT_REMINDER_RESULT_CODE;
    let valid = bound_claim(template, binding.origin, code);
    let rendered =
        transport.render_send(&valid).await.expect("提醒必须能渲染").expect("提醒是 Send");
    assert_eq!(
        rendered.request.message.subject,
        auction_application::consignment::CONSIGNMENT_PAYMENT_REMINDER_SUBJECT
    );
    assert_eq!(rendered.request.message.body, valid.payload["body"].as_str().expect("冻结正文"));
    let mut without_body = valid;
    without_body.payload["body"] = Value::Null;
    assert!(transport.render_send(&without_body).await.is_err(), "没有冻结正文的提醒必须失败关闭");
}

/// 结算退件 Take 结果未知时只有原会话的巡检观察能收口，因此一律以持久凭据身份执行：配置 Cookie
/// 不声明 Take 能力，准备在任何远端读取之前以凭据不可用拒绝（没有开始写出，投递 Worker 只释放
/// claim）；数据库凭据在 owner 有效时声明能力，并只覆盖其作用域内的世界。入站 Take 仍可用配置
/// Cookie 准备。
#[tokio::test]
async fn settlement_return_take_requires_a_frozen_credential_identity() {
    let server = MailDouble::start().await.expect("loopback server");
    let configured = transport(
        client(server.endpoint()),
        MoogleMailCredentialSet::new(COOKIE).expect("fixture cookie"),
    );
    assert!(!configured.frozen_take_identity_available("main"));
    assert!(!configured.frozen_take_identity_available("isekai"));
    let take_payload = |external_mail_id: &str| {
        json!({
            "schema_version": 1, "operation": "take", "world": "main",
            "external_mail_id": external_mail_id, "template": null, "result_code": null,
            "user_key_user_id": null, "credits": 90, "cod": 0, "attachment_ids": [],
            "body": null,
        })
    };
    let returned = claim(
        "settlement_return_action",
        format!("settlement_return:{}", Uuid::new_v4()),
        Uuid::new_v4(),
        take_payload("3127001"),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let Err(error) = configured.prepare_authorized(returned, deadline).await else {
        panic!("配置 Cookie 不得准备结算退件 Take");
    };
    assert_eq!(error.failure_code, "credential_unavailable");
    assert_eq!(error.result_metadata["write_started"], json!(false), "准备期拒绝，没有开始写出");
    assert_eq!(server.read_requests(), 0, "拒绝发生在任何远端读取之前");
    let mut intake_payload = take_payload("3127002");
    intake_payload["credits"] = json!(0);
    intake_payload["attachment_ids"] = json!(["7701"]);
    let intake =
        claim("mail_intake", "main:3127002:take".to_owned(), Uuid::new_v4(), intake_payload);
    if let Err(error) = configured.prepare_authorized(intake, deadline).await {
        panic!(
            "入站 Take 的配置 Cookie 准备口径不变：{} {}",
            error.failure_code, error.result_metadata
        );
    }

    let owner: Arc<dyn AdminCredentialRuntimeOwnership> = Arc::new(GatedOwnership::open());
    let runtime = |world: Option<MoogleMailWorld>,
                   owner: Option<Arc<dyn AdminCredentialRuntimeOwnership>>| {
        MoogleMailCredentialSet::from_runtime_credentials(
            vec![MoogleMailRuntimeCredential {
                credential_id: Uuid::new_v4(),
                state_version: 1,
                world,
                player_name: None,
                cookie: MoogleMailCookie::new(COOKIE).expect("fixture cookie"),
            }],
            Arc::new(NoInvalidation),
            owner,
        )
        .expect("runtime credential set")
    };
    let shared = transport(offline_client(), runtime(None, Some(Arc::clone(&owner))));
    assert!(shared.frozen_take_identity_available("main"));
    assert!(shared.frozen_take_identity_available("isekai"));
    assert!(!shared.frozen_take_identity_available("elsewhere"));
    let scoped = transport(
        offline_client(),
        runtime(Some(MoogleMailWorld::Isekai), Some(Arc::clone(&owner))),
    );
    assert!(!scoped.frozen_take_identity_available("main"), "作用域外的世界不声明");
    assert!(scoped.frozen_take_identity_available("isekai"));
    let unowned = transport(offline_client(), runtime(None, None));
    assert!(!unowned.frozen_take_identity_available("main"), "没有运行 owner 时不能冻结身份");
    owner.revoke_internal_use();
    assert!(!shared.frozen_take_identity_available("main"), "owner 撤销后不再声明");
}

fn frozen_manifest(
    attachments: Vec<FrozenMailAttachment>,
    credits: u64,
    cod: u64,
) -> FrozenMailManifest {
    FrozenMailManifest {
        world: MoogleMailWorld::Main,
        external_mail_id: "3125305".to_owned(),
        sender: "MoogleMail".to_owned(),
        recipient: "FixtureBot".to_owned(),
        subject_digest: [0x44; 32],
        body_digest: [0x33; 32],
        credits,
        cod,
        received_minute_raw: "2026-01-01 00:00".to_owned(),
        received_at: Timestamp::UNIX_EPOCH,
        attachments,
        manifest_digest: [0x11; 32],
    }
}

fn removed(name: &str, eid: Option<&str>) -> RemovedMarker {
    RemovedMarker { name: name.to_owned(), canonical_eid: eid.map(str::to_owned) }
}

/// Take 之后页面与回执都成立的观察；各用例只改动被测的一项。
fn clean_receipt(markers: Vec<RemovedMarker>) -> TakeReceiptObservation {
    TakeReceiptObservation {
        identity_body_matches: true,
        assets_empty: true,
        assets_unavailable: true,
        credits: 0,
        cod: 0,
        receipt_direction_matches: true,
        after_page_digest: [0x22; 32],
        markers,
    }
}

fn hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 已持久化证明的摘要编码不得随“按版本取参”改动：向量由独立实现按同一字节序列算出。
#[test]
fn disposition_v1_proof_digest_matches_the_fixed_vector() {
    let frozen = frozen_manifest(Vec::new(), 0, 0);
    let markers = [removed("Fake Sword", Some("42")), removed("Fake Shield", None)];
    let digest = proof_digest(
        DispositionAction::Take,
        CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION,
        &frozen,
        &markers,
        Some([0x22; 32]),
    );
    assert_eq!(hex(digest), "be52a35ff3bf1c539e8b3abe9365725b3e04808e20bdb7de5731fa2d6cc345f9");
    assert_eq!(CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, "mooglemail-consignment-disposition-v1");
}

/// 验证器版本参与摘要：同一冻结清单与回执，现金分支的摘要与 v1 不同，且自身有固定向量。
#[test]
fn cash_take_proof_digest_is_bound_to_its_own_validator_version() {
    let frozen = frozen_manifest(Vec::new(), 49_000, 0);
    let markers = [removed("49,000 Credits", None)];
    let cash = proof_digest(
        DispositionAction::Take,
        CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION,
        &frozen,
        &markers,
        Some([0x22; 32]),
    );
    assert_eq!(hex(cash), "e27220e28dd06dbfa285da1ec3038db8a24409c9218f437861f6c02b2bedce72");
    let v1 = proof_digest(
        DispositionAction::Take,
        CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION,
        &frozen,
        &markers,
        Some([0x22; 32]),
    );
    assert_ne!(cash, v1);
}

#[test]
fn cash_take_with_an_exact_single_amount_receipt_is_proven_but_unsigned() {
    let frozen = frozen_manifest(Vec::new(), 49_000, 0);
    let receipt = clean_receipt(vec![removed("49,000 Credits", None)]);
    assert_eq!(
        take_validator(&frozen, &receipt),
        Some((CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION, ProofValidatorStatus::Unsigned)),
        "现金证明只能是未签收状态"
    );
    assert_eq!(CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION, "mooglemail-consignment-cash-take-v1");
    assert_ne!(CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION, CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION);
}

#[test]
fn cash_take_without_an_exact_receipt_produces_no_proof() {
    let frozen = frozen_manifest(Vec::new(), 49_000, 0);
    let exact = || removed("49,000 Credits", None);
    let cases: Vec<(&str, FrozenMailManifest, TakeReceiptObservation)> = vec![
        ("金额不等", frozen.clone(), clean_receipt(vec![removed("48,999 Credits", None)])),
        ("金额多于冻结值", frozen.clone(), clean_receipt(vec![removed("490,000 Credits", None)])),
        ("标记重复", frozen.clone(), clean_receipt(vec![exact(), exact()])),
        ("没有标记", frozen.clone(), clean_receipt(Vec::new())),
        (
            "金额拆成两条",
            frozen.clone(),
            clean_receipt(vec![removed("40,000 Credits", None), removed("9,000 Credits", None)]),
        ),
        ("非金额标记", frozen.clone(), clean_receipt(vec![removed("Fake Sword", None)])),
        ("带 EID 前缀", frozen.clone(), clean_receipt(vec![removed("49,000 Credits", Some("7"))])),
        ("千分位不规范", frozen.clone(), clean_receipt(vec![removed("49,00 Credits", None)])),
        ("附件与 Credits 皆空", frozen_manifest(Vec::new(), 0, 0), clean_receipt(Vec::new())),
        (
            "附件与 Credits 皆空但有零金额标记",
            frozen_manifest(Vec::new(), 0, 0),
            clean_receipt(vec![removed("0 Credits", None)]),
        ),
        ("带 COD 的现金信", frozen_manifest(Vec::new(), 49_000, 10), clean_receipt(vec![exact()])),
    ];
    for (name, frozen, receipt) in cases {
        assert_eq!(take_validator(&frozen, &receipt), None, "{name}");
    }
    // 页面侧任一证明位不成立同样没有证明。
    type Mutate = fn(&mut TakeReceiptObservation);
    let page_cases: [(&str, Mutate); 6] = [
        ("身份或正文变化", |receipt| receipt.identity_body_matches = false),
        ("资产未空", |receipt| receipt.assets_empty = false),
        ("仍可领取", |receipt| receipt.assets_unavailable = false),
        ("Credits 未归零", |receipt| receipt.credits = 49_000),
        ("COD 未归零", |receipt| receipt.cod = 1),
        ("出现 COD 付款回执", |receipt| receipt.receipt_direction_matches = false),
    ];
    for (name, change) in page_cases {
        let mut receipt = clean_receipt(vec![exact()]);
        change(&mut receipt);
        assert_eq!(take_validator(&frozen, &receipt), None, "{name}");
    }
}

/// 装备分支不受现金分支影响：逐项配对成立才是已签收的 v1，混入金额回执不成立。
#[test]
fn equipment_take_keeps_the_signed_validator_and_rejects_cash_markers() {
    let attachment = FrozenMailAttachment {
        ordinal: 1,
        name: "Fake Sword".to_owned(),
        canonical_eid: Some("42".to_owned()),
    };
    let frozen = frozen_manifest(vec![attachment], 0, 0);
    assert_eq!(
        take_validator(&frozen, &clean_receipt(vec![removed("Fake Sword", Some("42"))])),
        Some((CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, ProofValidatorStatus::SignedOff))
    );
    for markers in [
        vec![removed("49,000 Credits", None)],
        vec![removed("Fake Sword", Some("42")), removed("49,000 Credits", None)],
        Vec::new(),
    ] {
        assert_eq!(take_validator(&frozen, &clean_receipt(markers)), None);
    }
}
