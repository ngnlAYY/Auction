//! RT1 回归：处置工作的冻结主题是持久观察的主题摘要，写前重读经真实解析与网关路径按摘要精确比对。
//!
//! 冻结清单一律取自真实页面的收件观察（`frozen_manifest()`），与存储领取时“各字段取持久观察、
//! 主题摘要取观察行 `subject_digest`”的形状一致；清单不再携带主题文本。
//!
//! 覆盖：系统退件、大小写变体原信与非 consign 主题的 Take / Return 能准备并证明；主题被换或仅
//! 大小写变化时零 POST；Take 的原信带 COD、系统退件的 Return 在准备阶段失败关闭；降级观察建立的
//! 清单永远准备不成。跨层对接（存储领取到的清单对同一解析路径）见存储用例
//! `postgres_rt1_stored_work_prepares_against_parsed_page`。

use std::sync::Arc;
use std::time::{Duration, Instant};

use auction_domain::consignment::ProofValidatorStatus;
use auction_integrations::mooglemail::{
    CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, ConsignmentDetailObservation, DispositionOutcome,
    DispositionRequest, DispositionTarget, FrozenMailAttachment, FrozenMailManifest,
    MoogleMailWorld, NotSentReason, PreparedConsignmentDisposition,
    execute_prepared_consignment_disposition, parse_consignment_detail,
};
use auction_test_support::mooglemail::MailDouble;

use super::{
    BOT_NAME, BOT_UID, DETAIL_SINGLE, FixtureProfile, behavior_row, detail_cod,
    detail_return_receipt, detail_take_after, gateway, permit_for, target_for,
};

const MID: &str = "900001";
/// 寄售装备派发被收件人退回后的系统退件主题：`[RTS] ` + 原发送主题。
const RTS_SUBJECT: &str =
    "[RTS] Consignment equipment handoff [0f3c2a9e-1f0d-4c6b-9a7e-3d2f1e0c9b8a]";
/// 同一模板、另一笔义务的退件主题。
const OTHER_RTS_SUBJECT: &str =
    "[RTS] Consignment equipment handoff [7d1b5c44-2a3e-4f60-8b9d-0c1e2f3a4b5c]";
const RETURNED_SUFFIX: &str = "\n\nThis message was returned from FixtureBuyer, kupo!";

type RequestOf = fn(DispositionTarget) -> DispositionRequest;

/// 把页面改成系统退件：发件人 `MoogleMail`、主题带 `[RTS] ` 前缀、正文带退回后缀；其余不变。
fn as_system_rts(page: &str, subject: &str) -> String {
    let page = page
        .replace(r#"value="FixtureSeller""#, r#"value="MoogleMail""#)
        .replace(r#"value="consign""#, &format!(r#"value="{subject}""#))
        .replacen("\n</textarea>", &format!("\n{RETURNED_SUFFIX}</textarea>"), 1)
        .replacen(
            "\n\nRemoved attachment:",
            &format!("\n{RETURNED_SUFFIX}\n\nRemoved attachment:"),
            1,
        );
    assert!(page.contains(subject) && page.contains("returned from FixtureBuyer"));
    page
}

fn with_subject(page: &str, subject: &str) -> String {
    let changed = page.replace(r#"value="consign""#, &format!(r#"value="{subject}""#));
    assert!(changed.contains(&format!(r#"value="{subject}""#)));
    changed
}

/// 收件时的观察：列表行的发件人与主题取自真实列表行的投影。
fn observed(detail: &str, sender: &str, subject: &str) -> ConsignmentDetailObservation {
    let mut row = behavior_row(MID);
    row.sender = sender.to_owned();
    row.subject = subject.to_owned();
    parse_consignment_detail(detail.as_bytes(), MoogleMailWorld::Main, &row)
}

fn observed_manifest(detail: &str, sender: &str, subject: &str) -> FrozenMailManifest {
    let observation = observed(detail, sender, subject);
    assert!(observation.list_detail_consistent, "收件观察应当列表/详情一致");
    assert_eq!(observation.subject, subject);
    observation.frozen_manifest().expect("收件观察可冻结")
}

async fn prepare(
    server: &MailDouble,
    frozen: FrozenMailManifest,
    request: RequestOf,
) -> Result<PreparedConsignmentDisposition, NotSentReason> {
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    gateway(server, MoogleMailWorld::Main, &["FixtureSeller", "MoogleMail"], profile)
        .prepare_consignment_disposition(
            request(target_for(frozen, 7)),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .map_err(|failure| failure.reason)
}

async fn refused(
    server: &MailDouble,
    frozen: FrozenMailManifest,
    request: RequestOf,
) -> Option<NotSentReason> {
    prepare(server, frozen, request).await.err()
}

async fn execute(prepared: PreparedConsignmentDisposition) -> DispositionOutcome {
    let permit = permit_for(&prepared).await;
    execute_prepared_consignment_disposition(prepared, permit).await
}

fn assert_signed_off(outcome: DispositionOutcome, context: &str) {
    let DispositionOutcome::Proven(proof) = outcome else {
        panic!("{context}: 期望已证明，实际 {outcome:?}");
    };
    assert_eq!(proof.validator_version(), CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, "{context}");
    assert_eq!(proof.validator_status(), ProofValidatorStatus::SignedOff, "{context}");
}

/// 主题为 `[RTS] …` 的装备退件（COD 0）：退件接管 Take 的写前准备成功并证明，恰一次 POST。
///
/// 跨层对接的同一字面量：存储用例 `postgres_rt1_stored_work_prepares_against_parsed_page` 用同形页面。
#[tokio::test]
async fn rt1_rts_equipment_take_is_proven() {
    let detail = as_system_rts(DETAIL_SINGLE, RTS_SUBJECT);
    let frozen = observed_manifest(&detail, "MoogleMail", RTS_SUBJECT);
    assert_eq!(frozen.cod, 0);
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(MID, detail, as_system_rts(detail_take_after(), RTS_SUBJECT));
    let prepared =
        prepare(&server, frozen.clone(), DispositionRequest::Take).await.expect("处置准备");
    assert_eq!(prepared.observed_manifest_digest(), frozen.manifest_digest);
    assert_signed_off(execute(prepared).await, "系统退件 Take");
    assert_eq!(server.take_counts(), (1, 1));
    assert_eq!(server.write_requests(), 1);
}

/// 寄件原信主题是大小写变体（`is_consign_subject` 接受）时，接受后的 Take 各自证明。
#[tokio::test]
async fn rt1_case_variant_original_take_is_proven() {
    for subject in ["Consign", "CONSIGN", "CoNsIgN"] {
        let detail = with_subject(DETAIL_SINGLE, subject);
        let frozen = observed_manifest(&detail, "FixtureSeller", subject);
        let server = MailDouble::start().await.expect("loopback");
        server.script_take_mail(MID, detail, with_subject(detail_take_after(), subject));
        let prepared = prepare(&server, frozen, DispositionRequest::Take).await.expect(subject);
        assert_signed_off(execute(prepared).await, subject);
        assert_eq!(server.take_counts(), (1, 1), "{subject}");
        assert_eq!(server.write_requests(), 1, "{subject}");
    }
}

/// 隔离解除的 Return（以及首次决定的 Return）在主题不是全小写 `consign` 时同样证明。
#[tokio::test]
async fn rt1_release_return_is_proven() {
    for subject in ["Consign", "hello"] {
        let detail = with_subject(DETAIL_SINGLE, subject);
        let frozen = observed_manifest(&detail, "FixtureSeller", subject);
        let receipt = detail_return_receipt()
            .replace(r#"value="[RTS] consign""#, &format!(r#"value="[RTS] {subject}""#));
        assert!(receipt.contains(&format!("[RTS] {subject}")));
        let server = MailDouble::start().await.expect("loopback");
        server.script_return_mail(MID, detail, receipt);
        let prepared = prepare(&server, frozen, DispositionRequest::Return).await.expect(subject);
        assert_signed_off(execute(prepared).await, subject);
        assert_eq!(server.return_counts(), (1, 1), "{subject}");
        assert_eq!(server.write_requests(), 1, "{subject}");
    }
}

/// 同一 MID 下页面主题换成另一笔义务的退件：摘要不等，零 POST。
#[tokio::test]
async fn rt1_subject_swapped_is_manifest_changed() {
    let frozen =
        observed_manifest(&as_system_rts(DETAIL_SINGLE, RTS_SUBJECT), "MoogleMail", RTS_SUBJECT);
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(
        MID,
        as_system_rts(DETAIL_SINGLE, OTHER_RTS_SUBJECT),
        as_system_rts(detail_take_after(), OTHER_RTS_SUBJECT),
    );
    assert_eq!(
        refused(&server, frozen, DispositionRequest::Take).await,
        Some(NotSentReason::ManifestChanged)
    );
    assert_eq!(server.take_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);
}

/// 锁定“不做族匹配”：冻结自 `consign`，页面只是大小写变成 `CONSIGN` 也拒绝。
#[tokio::test]
async fn rt1_case_only_change_is_manifest_changed() {
    let frozen = observed_manifest(DETAIL_SINGLE, "FixtureSeller", "consign");
    for request in [DispositionRequest::Take as RequestOf, DispositionRequest::Return] {
        let server = MailDouble::start().await.expect("loopback");
        server.script_take_mail(
            MID,
            with_subject(DETAIL_SINGLE, "CONSIGN"),
            with_subject(detail_take_after(), "CONSIGN"),
        );
        assert_eq!(
            refused(&server, frozen.clone(), request).await,
            Some(NotSentReason::ManifestChanged)
        );
        assert_eq!(server.write_requests(), 0);
    }
}

/// 准备成功之后页面主题被改：执行阶段的写前重读拦下，零 POST。
#[tokio::test]
async fn rt1_subject_changed_after_prepare_is_not_sent() {
    let detail = with_subject(DETAIL_SINGLE, "Consign");
    let frozen = observed_manifest(&detail, "FixtureSeller", "Consign");
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(MID, detail, with_subject(detail_take_after(), "Consign"));
    let prepared = prepare(&server, frozen, DispositionRequest::Take).await.expect("处置准备");
    server.script_take_mail(
        MID,
        with_subject(DETAIL_SINGLE, "Consign2"),
        with_subject(detail_take_after(), "Consign2"),
    );
    assert_eq!(
        execute(prepared).await,
        DispositionOutcome::NotSent { reason: NotSentReason::ManifestChanged }
    );
    assert_eq!(server.take_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);
}

/// 主题摘要全零的请求形状不合法：不读页面、零 POST。
#[tokio::test]
async fn rt1_zero_subject_digest_is_request_invalid() {
    let mut frozen = observed_manifest(DETAIL_SINGLE, "FixtureSeller", "consign");
    frozen.subject_digest = [0; 32];
    for request in [DispositionRequest::Take as RequestOf, DispositionRequest::Return] {
        let server = MailDouble::start().await.expect("loopback");
        server.script_take_mail(MID, DETAIL_SINGLE.to_owned(), detail_take_after().to_owned());
        assert_eq!(
            refused(&server, frozen.clone(), request).await,
            Some(NotSentReason::RequestInvalid)
        );
        assert_eq!(server.read_requests(), 0);
        assert_eq!(server.write_requests(), 0);
    }
}

/// 不变量 6：领取带 COD 的邮件会由 Bot 支付该 COD，寄售 Take 遇原信 COD 不为 0 在准备阶段拒绝。
#[tokio::test]
async fn rt1_take_with_cod_is_refused_before_post() {
    let frozen = observed_manifest(detail_cod(), "FixtureSeller", "consign");
    assert_eq!(frozen.cod, 1_234);
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(MID, detail_cod().to_owned(), detail_take_after().to_owned());
    assert_eq!(
        refused(&server, frozen.clone(), DispositionRequest::Take).await,
        Some(NotSentReason::ActionUnavailable)
    );
    assert_eq!(server.take_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);

    // 对照：同一封信只把 COD 改回 0，Take 准备成功——拒绝只由 COD 引起。
    let free = detail_cod()
        .replace("attach_cod = 1234;", "attach_cod = 0;")
        .replace("Requested Payment on Delivery: 1,234 credits", "");
    let free_observation = observed(&free, "FixtureSeller", "consign");
    assert_eq!(free_observation.cod, Some(0));
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(MID, free, detail_take_after().to_owned());
    let free_frozen = free_observation.frozen_manifest().expect("COD 为 0 的观察可冻结");
    assert!(prepare(&server, free_frozen, DispositionRequest::Take).await.is_ok());
    assert_eq!(server.write_requests(), 0);

    // Return 不受该条件影响：退回带 COD 的信不产生付款，页面可退回即可准备。
    let server = MailDouble::start().await.expect("loopback");
    server.script_return_mail(MID, detail_cod().to_owned(), detail_return_receipt().to_owned());
    assert!(prepare(&server, frozen, DispositionRequest::Return).await.is_ok());
    assert_eq!(server.write_requests(), 0);
}

/// 不变量 6：系统退件的发件人是 `MoogleMail`，Return 不会把资产寄还玩家；即使页面带 Return 按钮
/// 也在准备阶段拒绝、零 POST。对照组只把发件人换回玩家，同一主题可以准备。
#[tokio::test]
async fn rt1_system_rts_return_is_refused_before_post() {
    let detail = as_system_rts(DETAIL_SINGLE, RTS_SUBJECT);
    let observation = observed(&detail, "MoogleMail", RTS_SUBJECT);
    assert!(observation.system_rts() && observation.returnable, "夹具页带 Return 按钮");
    let frozen = observation.frozen_manifest().expect("可冻结");
    let server = MailDouble::start().await.expect("loopback");
    server.script_return_mail(MID, detail.clone(), detail_return_receipt().to_owned());
    assert_eq!(
        refused(&server, frozen, DispositionRequest::Return).await,
        Some(NotSentReason::ActionUnavailable)
    );
    assert_eq!(server.return_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);

    let player = detail.replace(r#"value="MoogleMail""#, r#"value="FixtureSeller""#);
    let observation = observed(&player, "FixtureSeller", RTS_SUBJECT);
    assert!(!observation.system_rts());
    let server = MailDouble::start().await.expect("loopback");
    server.script_return_mail(MID, player, detail_return_receipt().to_owned());
    let frozen = observation.frozen_manifest().expect("可冻结");
    assert!(prepare(&server, frozen, DispositionRequest::Return).await.is_ok());
    assert_eq!(server.write_requests(), 0);
}

/// 降级观察建立的冻结清单永远准备不成；兜底是 `manifest_digest` 与请求形状校验，不是主题摘要。
#[tokio::test]
async fn rt1_degraded_observation_manifest_never_prepares() {
    // (a) 收件时列表行主题与详情不符：字段都读得出，但 `list_detail_consistent` 为假。
    let degraded = observed(DETAIL_SINGLE, "FixtureSeller", "other");
    assert!(!degraded.list_detail_consistent);
    assert!(degraded.frozen_manifest().is_none());
    let consistent = observed(DETAIL_SINGLE, "FixtureSeller", "consign");
    // 主题摘要与页面真实主题的摘要相等：挡住它的不是主题比对。
    assert_eq!(degraded.subject_digest, consistent.subject_digest);
    assert_ne!(degraded.manifest_digest(), consistent.manifest_digest());
    // 按存储的写法组冻结清单：各字段、清单摘要与主题摘要都取自该（降级）观察。
    let stored_shape = FrozenMailManifest {
        world: degraded.world,
        external_mail_id: degraded.external_mail_id.clone(),
        sender: degraded.sender.clone(),
        recipient: degraded.recipient.clone(),
        subject_digest: degraded.subject_digest,
        body_digest: degraded.body_digest,
        credits: degraded.credits.expect("金额可读"),
        cod: degraded.cod.expect("金额可读"),
        received_minute_raw: degraded.received_minute_raw.clone(),
        received_at: degraded.received_at,
        attachments: degraded
            .items
            .iter()
            .map(|item| FrozenMailAttachment {
                ordinal: item.ordinal,
                name: item.name.clone(),
                canonical_eid: item.canonical_eid.clone(),
            })
            .collect(),
        manifest_digest: degraded.manifest_digest(),
    };
    for request in [DispositionRequest::Take as RequestOf, DispositionRequest::Return] {
        let server = MailDouble::start().await.expect("loopback");
        server.script_take_mail(MID, DETAIL_SINGLE.to_owned(), detail_take_after().to_owned());
        assert_eq!(
            refused(&server, stored_shape.clone(), request).await,
            Some(NotSentReason::ManifestChanged)
        );
        assert_eq!(server.write_requests(), 0);
    }

    // (b) 观察时发件人读不出：存储写入空串，请求形状校验直接拒绝。
    let mut senderless = consistent.frozen_manifest().expect("可冻结");
    senderless.sender = String::new();
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(MID, DETAIL_SINGLE.to_owned(), detail_take_after().to_owned());
    assert_eq!(
        refused(&server, senderless, DispositionRequest::Take).await,
        Some(NotSentReason::RequestInvalid)
    );
    assert_eq!(server.write_requests(), 0);
}
