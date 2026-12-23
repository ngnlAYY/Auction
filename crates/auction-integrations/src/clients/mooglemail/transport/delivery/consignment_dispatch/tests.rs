//! 寄售派发发信入口在回环邮件替身上的回归：准备只读不写；发后 Sent 证明成立才算发出并给出 Sent MID；
//! 写入后无法证明（成功页但 Sent 无新邮件、POST 超时）一律为未知且只写一次；许可绑定别的投递时零写入。
//! 复核只读：冻结身份逐字相符才找到，正文摘要不符则找不到，两者都零写入。
//!
//! 现金轮：Sent 里剩余 Credits 等于冻结值才算发出，差一个 Credit 即未知且不重发；缺同会话资金证据入口或冻结
//! 资金 UID 时准备失败关闭、零写入；仅 Credits 不同时请求摘要与证据摘要都不同。

use std::sync::Arc;
use std::time::Duration;

use auction_application::admin::AdminCredentialRuntimeOwnership;
use auction_application::consignment::{
    AttemptReceipt, AuthorizeDispatch, ConsignmentFuture, DispatchService, DispatchStore,
    EvidenceReceipt, MarkWriteStarted, PostPermit, RecordEvidence, RoundReceipt, StartAttempt,
    StartReceipt, WriteStart, WriteStartOutcome,
};
use auction_application::core::ApplicationFuture;
use auction_application::delivery::DeliverySendCredentialBinding;
use auction_application::mail::MailScanStream;
use auction_application::settlement::{
    InternalEvidencePurpose, MailAccountEvidenceBinding, MailRuntimeBinding,
    SettlementInternalEvidenceSnapshot,
};
use auction_domain::World;
use auction_domain::consignment::dispatch::AttemptKey;
use auction_test_support::mooglemail::{Fault, MailDouble};
use auction_time::Timestamp;
use uuid::Uuid;

use super::{
    CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION, ConsignmentCollection,
    ConsignmentCollectionTarget, ConsignmentDispatchMail, ConsignmentDispatchOutcome,
    ConsignmentDispatchRecheck, ConsignmentDispatchRecheckTarget,
};
use crate::clients::mooglemail::parser::canonical_mail_body_digest;
use crate::clients::mooglemail::test_support::{NoInvalidation, NoLoginKeys, loopback_client};
use crate::clients::mooglemail::{
    MoogleMailCookie, MoogleMailCredentialSet, MoogleMailDeliveryTransport,
    MoogleMailMessageFields, MoogleMailOperation, MoogleMailRuntimeCredential,
    MoogleMailSendRequest, MoogleMailWorld,
};

const COOKIE: &str = "ipb_member_id=fixture; ipb_pass_hash=fixture";
const DELIVERY: Uuid = Uuid::from_u128(0xd1);
const OTHER_DELIVERY: Uuid = Uuid::from_u128(0xd2);

/// 只为铸造许可：起写总是首次提交，回执指回请求的投递与 fence。
struct FirstStart;

impl DispatchStore for FirstStart {
    fn authorize_dispatch(&self, _: AuthorizeDispatch) -> ConsignmentFuture<'_, RoundReceipt> {
        panic!("许可夹具不建轮")
    }

    fn start_attempt(&self, _: StartAttempt) -> ConsignmentFuture<'_, AttemptReceipt> {
        panic!("许可夹具不登记尝试")
    }

    fn mark_write_started(
        &self,
        command: MarkWriteStarted,
    ) -> ConsignmentFuture<'_, WriteStartOutcome> {
        let receipt = StartReceipt::started(
            command.command_id,
            Uuid::nil(),
            command.attempt.delivery_id,
            Uuid::nil(),
            command.attempt.fence,
        );
        Box::pin(async move { Ok(WriteStartOutcome::FirstCommitted(receipt)) })
    }

    fn record_evidence(&self, _: RecordEvidence) -> ConsignmentFuture<'_, EvidenceReceipt> {
        panic!("许可夹具不记证据")
    }
}

async fn permit(delivery_id: Uuid, fence: u64) -> PostPermit {
    let service = DispatchService::new(Arc::new(FirstStart));
    let attempt = AttemptKey { delivery_id, fence };
    match service.mark_write_started(attempt, Uuid::new_v4(), None).await.expect("夹具起写") {
        WriteStart::FirstCommitted { permit, .. } => permit,
        WriteStart::AlreadyCommitted(_) => panic!("夹具必须给出首次许可"),
    }
}

fn transport(server: &MailDouble, request_timeout: Duration) -> MoogleMailDeliveryTransport {
    let client = loopback_client(server.endpoint(), request_timeout);
    server.set_captured_pages_complete(true);
    MoogleMailDeliveryTransport::new(
        client,
        MoogleMailCredentialSet::new(COOKIE).expect("fixture cookie"),
        Arc::new(NoLoginKeys),
    )
}

/// sent-main 第 0 页中比 3125305 更新的行（按列表顺序）。
const NEWER_THAN_CAPTURED: [&str; 10] = [
    "3125366", "3125364", "3125356", "3125349", "3125345", "3125344", "3125337", "3125323",
    "3125309", "3125308",
];

/// 已采集 Sent 详情 3125305 的收件人、主题与正文（逐字）；剩余资产为零，COD 与附件为空。
fn captured_mail() -> ConsignmentDispatchMail {
    ConsignmentDispatchMail {
        world: MoogleMailWorld::Main,
        delivery_id: DELIVERY,
        fence: 1,
        recipient: "Uqqkeyxklyws".to_owned(),
        subject: "Auction seller payout [b11a4e25-ad30-544e-b717-52ccd3e3f4cc]".to_owned(),
        body: "Your auction payout is attached.\n\nAmount: 49,000 Credits\n\nPlease collect the \
               attached Credits.\n\nReference: b11a4e25-ad30-544e-b717-52ccd3e3f4cc\n\nRemoved \
               attachment: 49,000 Credits"
            .to_owned(),
        credits: 0,
        cod: 0,
        equipment_ids: Vec::new(),
        claim_token: Uuid::nil(),
        identity_digest: [0; 32],
        funding_uid: None,
        observe_main_cash: false,
    }
}

/// 已采集 Sent 详情 3125364（未领取的 49,000 Credits、COD 0）的收件人、主题与正文（逐字）；现金轮形状
/// （卖款 S、退款 P 只附 Credits），冻结 Credits 由调用方给出。
fn cash_mail(credits: i64) -> ConsignmentDispatchMail {
    ConsignmentDispatchMail {
        recipient: "Rqk dncjhgp".to_owned(),
        subject: "Auction seller payout [7b999a37-fbb3-50b1-997a-be6650b10a8f]".to_owned(),
        body: "Your auction payout is attached.\n\nAmount: 49,000 Credits\n\nPlease collect the \
               attached Credits.\n\nReference: 7b999a37-fbb3-50b1-997a-be6650b10a8f"
            .to_owned(),
        credits,
        claim_token: Uuid::from_u128(0xa1),
        identity_digest: [0x1d; 32],
        funding_uid: Some("7001".to_owned()),
        observe_main_cash: true,
        ..captured_mail()
    }
}

/// 回环替身没有获准的余额页语料，同会话资金证据无法在替身上取得；为核对附 Credits 的发信与发后 Sent 差异，
/// 以零 Credits 同一内容走完写前准备（compose 预检与 Sent 基线），再把请求的 Credits 设为冻结值。生产路径
/// 的现金轮只经 `prepare_consignment_dispatch` 取证据，见 `cash_round_without_same_session_evidence_writes_nothing`。
async fn prepared_cash(
    transport: &MoogleMailDeliveryTransport,
    credits: i64,
) -> super::PreparedConsignmentDispatch {
    let mut prepared = transport
        .prepare_consignment_dispatch(ConsignmentDispatchMail { credits: 0, ..cash_mail(credits) })
        .await
        .expect("准备");
    prepared.request.credits = credits;
    prepared
}

/// 形状任意的资金证据快照：只用来证明“执行阶段仍持有证据”这一分支零写。
fn cash_snapshot() -> SettlementInternalEvidenceSnapshot {
    let observed_at = Timestamp::UNIX_EPOCH;
    SettlementInternalEvidenceSnapshot {
        operation_id: Uuid::from_u128(0xe1),
        purpose: InternalEvidencePurpose::ConsignmentCollection { delivery_id: DELIVERY, fence: 1 },
        identity: MailAccountEvidenceBinding {
            credential_id: Uuid::from_u128(0xc1),
            credential_version: 1,
            runtime: MailRuntimeBinding { generation: 1 },
            authenticated_uid: "7001".to_owned(),
            player_name: "FakeBot".to_owned(),
            world: World::Main,
            observed_at,
            protocol_version: "fixture",
            digest: [0; 32],
        },
        equipment: None,
        main_cash: None,
        sent_collection: None,
        observed_from: observed_at,
        expires_at: observed_at,
        digest: [0; 32],
    }
}

/// 让 3125364 成为写后才出现的新 Sent 邮件（列表里比它新的只有 3125366），并回放附 Credits 的 compose 暂存。
fn reveal_cash_sent_on_write(server: &MailDouble) {
    server.set_fault(Some(Fault::WriteSucceeded));
    server.stage_credits_on_attach();
    server.remove_sent("3125366");
    server.reveal_sent_on_write("3125364");
}

#[tokio::test]
async fn cash_sent_counts_only_when_the_remaining_credits_equal_the_frozen_amount() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = transport(&server, Duration::from_secs(5));
    reveal_cash_sent_on_write(&server);

    let prepared = prepared_cash(&transport, 49_000).await;
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;

    let ConsignmentDispatchOutcome::Proven(sent) = outcome else {
        panic!("剩余 Credits 等于冻结值应为已发出：{outcome:?}");
    };
    assert_eq!(sent.sent_mid, "3125364");
    assert_eq!(server.write_requests(), 2, "一次附 Credits 暂存、一次发送");
}

#[tokio::test]
async fn cash_sent_with_different_credits_is_unknown_without_a_second_write() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = transport(&server, Duration::from_secs(5));
    reveal_cash_sent_on_write(&server);

    // 冻结并附上 48,999，新 Sent 邮件剩余 49,000：差额不能当作证明。
    let prepared = prepared_cash(&transport, 48_999).await;
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;

    assert_eq!(outcome, ConsignmentDispatchOutcome::Unknown);
    assert_eq!(server.write_requests(), 2, "一次附 Credits 暂存、一次发送，不重发");
}

#[tokio::test]
async fn cash_round_without_same_session_evidence_writes_nothing() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = transport(&server, Duration::from_secs(5));
    server.set_fault(Some(Fault::WriteSucceeded));

    // 本 transport 没有注入共享凭据的资金证据入口：现金轮在写前失败关闭。
    let prepared = transport.prepare_consignment_dispatch(cash_mail(49_000)).await;
    assert!(prepared.is_none(), "没有同会话资金证据不得准备现金轮");
    // 现金轮缺冻结资金 UID 时内容无效，不排队取会话。
    let reads = server.read_requests();
    let unbound = ConsignmentDispatchMail { funding_uid: None, ..cash_mail(49_000) };
    assert!(transport.prepare_consignment_dispatch(unbound).await.is_none());
    assert_eq!(server.read_requests(), reads, "内容无效不触达邮件服务");
    assert_eq!(server.write_requests(), 0, "零 POST");
}

#[tokio::test]
async fn sent_counts_only_after_the_permit_one_write_and_the_sent_proof() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = transport(&server, Duration::from_secs(5));
    server.set_fault(Some(Fault::WriteSucceeded));
    for newer in NEWER_THAN_CAPTURED {
        server.remove_sent(newer);
    }
    server.reveal_sent_on_write("3125305");

    let prepared = transport.prepare_consignment_dispatch(captured_mail()).await.expect("准备");
    assert_eq!(server.write_requests(), 0, "准备只读不写");
    // 配置 Cookie 没有持久凭据身份：调用方据此不得起写。
    assert_eq!(prepared.credential(), None);

    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;

    let ConsignmentDispatchOutcome::Proven(sent) = outcome else {
        panic!("Sent 证明成立应为已发出：{outcome:?}");
    };
    assert_eq!(sent.sent_mid, "3125305");
    assert_eq!(sent.validator_version, CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION);
    assert_ne!(sent.evidence_digest, [0; 32]);
    assert_eq!(server.write_requests(), 1, "只写一次");
}

#[tokio::test]
async fn success_page_without_new_sent_mail_is_unknown_without_a_second_write() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = transport(&server, Duration::from_secs(5));
    // 远端给出成功页，但 Sent 里没有新邮件：发后证明不成立。
    server.set_fault(Some(Fault::WriteSucceeded));

    let prepared = transport.prepare_consignment_dispatch(captured_mail()).await.expect("准备");
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;

    assert_eq!(outcome, ConsignmentDispatchOutcome::Unknown);
    assert_eq!(server.write_requests(), 1, "证明失败不重发");
}

#[tokio::test]
async fn post_timeout_is_unknown_without_a_second_write() {
    let server = MailDouble::start().await.expect("loopback server");
    // 只有写 POST 迟到；客户端在 POST 上先于远端完成而超时。
    let transport = transport(&server, Duration::from_millis(500));
    server.set_fault(Some(Fault::SlowWriteSucceeded(Duration::from_secs(2))));

    let prepared = transport.prepare_consignment_dispatch(captured_mail()).await.expect("准备");
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;

    assert_eq!(outcome, ConsignmentDispatchOutcome::Unknown);
    assert_eq!(server.write_requests(), 1, "超时后不重发");
}

#[tokio::test]
async fn permit_for_another_delivery_writes_nothing() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = transport(&server, Duration::from_secs(5));
    server.set_fault(Some(Fault::WriteSucceeded));

    let prepared = transport.prepare_consignment_dispatch(captured_mail()).await.expect("准备");
    let outcome =
        transport.execute_consignment_dispatch(prepared, permit(OTHER_DELIVERY, 1).await).await;

    assert_eq!(outcome, ConsignmentDispatchOutcome::NotWritten("permit_mismatch"));
    assert_eq!(server.write_requests(), 0, "许可不符零写入");
}

/// 不变量 4、6：能证明没有任何写信页请求发出的分支才是“未写信”，原因码是固定词，零 POST。
#[tokio::test]
async fn failures_before_any_compose_write_are_not_written() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = transport(&server, Duration::from_secs(5));

    // 许可凭据与准备会话不符（配置 Cookie 没有持久凭据身份）。
    let prepared = transport.prepare_consignment_dispatch(captured_mail()).await.expect("准备");
    let service = DispatchService::new(Arc::new(FirstStart));
    let attempt = AttemptKey { delivery_id: DELIVERY, fence: 1 };
    let bound = Some(DeliverySendCredentialBinding {
        credential_id: Uuid::from_u128(0xc1),
        credential_version: 1,
        runtime_generation: 1,
    });
    let WriteStart::FirstCommitted { permit: foreign, .. } =
        service.mark_write_started(attempt, Uuid::new_v4(), bound).await.expect("夹具起写")
    else {
        panic!("夹具必须给出首次许可");
    };
    let outcome = transport.execute_consignment_dispatch(prepared, foreign).await;
    assert_eq!(outcome, ConsignmentDispatchOutcome::NotWritten("permit_credential_mismatch"));

    // 现金证据没有交给起写核对。
    let mut prepared = prepared_cash(&transport, 49_000).await;
    prepared.cash_evidence = Some(cash_snapshot());
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;
    assert_eq!(outcome, ConsignmentDispatchOutcome::NotWritten("cash_evidence_not_consumed"));

    // 账号忙：写信页读取命中战斗页，请求没有越过发出边界。
    let prepared = transport.prepare_consignment_dispatch(captured_mail()).await.expect("准备");
    server.set_fault(Some(Fault::AccountBusy));
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;
    assert_eq!(outcome, ConsignmentDispatchOutcome::NotWritten("account_busy"));

    assert_eq!(server.write_requests(), 0, "以上分支都不得发出任何写请求");

    // 初始写信页不可解析：预检未通过，发生在装备准备与任何 POST 之前（账号忙之后换一个替身，避开冷却）。
    let server = MailDouble::start().await.expect("loopback server");
    let transport = self::transport(&server, Duration::from_secs(5));
    let prepared = transport.prepare_consignment_dispatch(captured_mail()).await.expect("准备");
    server.set_fault(Some(Fault::ProtocolDrift));
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;
    assert_eq!(outcome, ConsignmentDispatchOutcome::NotWritten("compose_preflight_unproven"));

    assert_eq!(server.write_requests(), 0);

    // 装备准备阶段失败（替身没有该装备的库存页）：写信页零写。取出仓库 / 解锁 POST 发出后的失败
    // （`armory_phase_failed`）需要库存页语料，回环替身没有获准的语料，只由下面的守卫单测覆盖。
    let server = MailDouble::start().await.expect("loopback server");
    let transport = self::transport(&server, Duration::from_secs(5));
    let with_equipment =
        ConsignmentDispatchMail { equipment_ids: vec!["42".to_owned()], ..captured_mail() };
    let prepared = transport.prepare_consignment_dispatch(with_equipment).await.expect("准备");
    server.set_fault(Some(Fault::WriteSucceeded));
    let before = server.requests().len();
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;
    // 替身没有库存页语料：Armory 库存读取得到 501，失败发生在装备准备阶段、任何 POST 之前。
    assert_eq!(outcome, ConsignmentDispatchOutcome::NotWritten("remote_temporary"));
    let requests = server.requests();
    assert!(
        requests[before..].iter().any(|request| request.contains("ss=am&screen=organize")),
        "必须走到装备准备阶段的库存读取：{:?}",
        &requests[before..]
    );
    assert!(requests[before..].iter().all(|request| request.starts_with("GET ")), "{requests:?}");

    assert_eq!(server.write_requests(), 0, "装备准备失败不得发出任何写请求");
}

/// 反例（不变量 4）：写请求一旦发出，或远端明确拒绝收件人，都不是零写证明。
#[tokio::test]
async fn failures_after_a_compose_write_stay_unknown() {
    // 附件暂存 POST 超时。
    let server = MailDouble::start().await.expect("loopback server");
    let slow = transport(&server, Duration::from_millis(500));
    let prepared = prepared_cash(&slow, 49_000).await;
    server.set_fault(Some(Fault::SlowWriteSucceeded(Duration::from_secs(2))));
    server.stage_credits_on_attach();
    let outcome = slow.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;
    assert_eq!(outcome, ConsignmentDispatchOutcome::Unknown);
    assert_eq!(server.write_requests(), 1, "暂存超时后不再写");

    // 收件人不存在：拒绝提示出现在发送 POST 的回应里。
    let server = MailDouble::start().await.expect("loopback server");
    let transport = transport(&server, Duration::from_secs(5));
    let prepared = transport.prepare_consignment_dispatch(captured_mail()).await.expect("准备");
    server.set_fault(Some(Fault::MissingRecipient));
    let outcome = transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;
    assert_eq!(outcome, ConsignmentDispatchOutcome::Unknown);
    assert_eq!(server.write_requests(), 1);
}

/// 守卫：零写判定只认“没有越过发出边界”与装备准备阶段的三种操作；其余已起写的错误一律不是零写。
#[test]
fn only_unsent_requests_and_the_armory_phase_count_as_not_written() {
    use crate::clients::mooglemail::{
        MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation,
    };

    let world = MoogleMailWorld::Main;
    let unknown = MoogleMailErrorCategory::WriteUnknown;
    for operation in [
        MoogleMailOperation::Inventory,
        MoogleMailOperation::EquipmentUnstore,
        MoogleMailOperation::EquipmentUnlock,
    ] {
        let error = MoogleMailError::after_write(operation, world, unknown);
        assert_eq!(super::not_written_code(&error), Some("armory_phase_failed"));
    }
    // 反例取操作闭集里其余全部操作：刷新写信页（Compose）、暂存（AttachAdd、AttachCod）、发送与发后
    // Sent 证明等一旦越过发出边界都不是零写；闭集新增操作时默认落在这一侧。
    let armory = [
        MoogleMailOperation::Inventory,
        MoogleMailOperation::EquipmentUnstore,
        MoogleMailOperation::EquipmentUnlock,
    ];
    for operation in MoogleMailOperation::ALL {
        if armory.contains(&operation) {
            continue;
        }
        let error = MoogleMailError::after_write(operation, world, unknown);
        assert_eq!(super::not_written_code(&error), None, "{operation:?}");
        // 同一操作在发出之前失败：原因码取错误分类。
        let unsent =
            MoogleMailError::transient(operation, world, MoogleMailErrorCategory::AccountBusy);
        assert_eq!(super::not_written_code(&unsent), Some("account_busy"));
    }
    for operation in [
        MoogleMailOperation::Compose,
        MoogleMailOperation::AttachAdd,
        MoogleMailOperation::AttachCod,
        MoogleMailOperation::Send,
        MoogleMailOperation::Sent,
        MoogleMailOperation::SentDetail,
    ] {
        assert!(!armory.contains(&operation), "{operation:?} 不属于装备准备阶段");
    }
}

#[test]
fn debug_output_omits_recipient_subject_and_body() {
    let rendered = format!("{:?}", captured_mail());
    assert!(!rendered.contains("Uqqkeyxklyws"));
    assert!(!rendered.contains("payout"));
}

fn recheck_target(body_digest: [u8; 32]) -> ConsignmentDispatchRecheckTarget {
    let mail = captured_mail();
    ConsignmentDispatchRecheckTarget {
        world: mail.world,
        sending_at: Timestamp::parse_from_rfc3339("2000-01-01T00:00:00Z").expect("时刻"),
        recipient: mail.recipient,
        subject: mail.subject,
        body_digest,
        credits: mail.credits,
        cod: mail.cod,
        equipment_ids: mail.equipment_ids,
        credential: Some(frozen_binding()),
    }
}

/// 复核夹具冻结的发信凭据绑定：起写必带持久凭据，没有它的只读复核一律不读。
fn frozen_binding() -> DeliverySendCredentialBinding {
    DeliverySendCredentialBinding {
        credential_id: Uuid::from_u128(0xc001),
        credential_version: 3,
        runtime_generation: 7,
    }
}

/// 当前会话与 `frozen_binding` 是同一凭据同一版本的 transport。
fn recheck_transport(server: &MailDouble) -> MoogleMailDeliveryTransport {
    persistent_transport(server, Uuid::from_u128(0xc001), 3, 7)
}

#[tokio::test]
async fn recheck_finds_the_frozen_sent_mail_without_writing() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = recheck_transport(&server);
    let target = recheck_target(canonical_mail_body_digest(&captured_mail().body));

    let outcome = transport.recheck_consignment_dispatch(&target).await;

    let ConsignmentDispatchRecheck::Found(sent) = outcome else {
        panic!("冻结身份逐字相符应找到：{outcome:?}");
    };
    assert_eq!(sent.sent_mid, "3125305");
    assert_eq!(server.write_requests(), 0, "复核只读");
}

#[tokio::test]
async fn recheck_with_another_body_finds_nothing_and_writes_nothing() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = recheck_transport(&server);
    let mut digest = canonical_mail_body_digest(&captured_mail().body);
    digest[0] ^= 1;

    let outcome = transport.recheck_consignment_dispatch(&recheck_target(digest)).await;

    assert!(!matches!(outcome, ConsignmentDispatchRecheck::Found(_)), "{outcome:?}");
    assert_eq!(server.write_requests(), 0, "复核只读");
}

#[tokio::test]
async fn recheck_on_an_uncovered_sent_list_is_unavailable_without_writing() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = recheck_transport(&server);
    // 已采集的末页不当作真实末页：列表没有覆盖到很早的 `sending_at`。
    server.set_captured_pages_complete(false);
    let target = recheck_target(canonical_mail_body_digest(&captured_mail().body));

    let outcome = transport.recheck_consignment_dispatch(&target).await;

    assert_eq!(outcome, ConsignmentDispatchRecheck::Unavailable, "未覆盖不得补记");
    assert_eq!(server.write_requests(), 0, "复核只读");
}

/// 邮箱维护的 Sent 水位已推进到 `sending_at` 之后（同账号之后又发过信或巡检扫过）时，复核仍能查到
/// 那一封，且复核前后扫描检查点不变：复核不读取也不推进水位，不占用巡检的每日完整校验。
#[tokio::test]
async fn recheck_finds_the_sent_behind_the_scan_watermark_and_leaves_the_checkpoint_alone() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = recheck_transport(&server);
    let world = MoogleMailWorld::Main;
    let session =
        transport.credentials.begin_read(world, MoogleMailOperation::Sent).await.expect("读会话");
    // 巡检口径的完整扫描：水位落在列表最新一封上。
    let scanned =
        transport.sender.scan_sent_summaries(session.cookie(), world).await.expect("维护扫描");
    let sent_at = scanned
        .summaries
        .iter()
        .find(|entry| entry.external_mail_id == "3125305")
        .expect("采集列表含 3125305")
        .sent_at;
    let before = transport
        .sender
        .scan_checkpoint(session.cookie(), world, MailScanStream::Sent)
        .expect("维护扫描留下检查点");
    let watermark = before.watermark.as_ref().expect("水位");
    assert!(watermark.observed_at > sent_at, "夹具前提：水位晚于目标邮件所在分钟");
    let target = ConsignmentDispatchRecheckTarget {
        sending_at: sent_at,
        ..recheck_target(canonical_mail_body_digest(&captured_mail().body))
    };

    // 连读两次：第二次不得因第一次读取而退化为“未覆盖”。
    for round in 0..2 {
        let outcome = transport.recheck_consignment_dispatch(&target).await;
        let ConsignmentDispatchRecheck::Found(sent) = outcome else {
            panic!("第 {round} 次复核应找到水位之后的那一封：{outcome:?}");
        };
        assert_eq!(sent.sent_mid, "3125305");
    }

    let after = transport.sender.scan_checkpoint(session.cookie(), world, MailScanStream::Sent);
    assert_eq!(after, Some(before), "复核不得改写 Sent 扫描检查点");
    assert_eq!(server.write_requests(), 0, "复核只读");
}

/// 采集的未领取 Sent 3125364 的冻结身份（收件人、主题、正文逐字），冻结 Credits 由调用方给出。
fn cash_recheck_target(credits: i64) -> ConsignmentDispatchRecheckTarget {
    let mail = cash_mail(credits);
    ConsignmentDispatchRecheckTarget {
        recipient: mail.recipient.clone(),
        subject: mail.subject.clone(),
        credits,
        ..recheck_target(canonical_mail_body_digest(&mail.body))
    }
}

#[tokio::test]
async fn recheck_finds_the_sent_mail_whose_credits_equal_the_frozen_amount() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = recheck_transport(&server);

    let found = transport.recheck_consignment_dispatch(&cash_recheck_target(49_000)).await;

    let ConsignmentDispatchRecheck::Found(sent) = found else {
        panic!("剩余 Credits 等于冻结值应找到：{found:?}");
    };
    assert_eq!(sent.sent_mid, "3125364");
    assert_eq!(server.write_requests(), 0, "复核只读");
}

/// 负例断言候选 3125364 的详情确实被读取，即走到了逐项比对，并因剩余 Credits（49,000）不等于
/// 冻结值（1）而拒绝，而不是在比对之前就空转。
#[tokio::test]
async fn recheck_reads_the_candidate_and_rejects_different_credits() {
    let server = MailDouble::start().await.expect("loopback server");
    let transport = recheck_transport(&server);

    let outcome = transport.recheck_consignment_dispatch(&cash_recheck_target(1)).await;

    assert_eq!(outcome, ConsignmentDispatchRecheck::NotFound);
    let detail_reads = server
        .requests()
        .iter()
        .filter(|request| request.contains("filter=sent") && request.contains("mid=3125364"))
        .count();
    assert!(detail_reads >= 1, "候选 3125364 必须进入比对：{:?}", server.requests());
    assert_eq!(server.write_requests(), 0, "复核只读");
}

/// 仅 Credits 不同的两封请求：请求摘要与证据摘要都必须不同（证据写口据此区分重放与冲突）。
#[test]
fn credits_alone_changes_the_request_and_evidence_digests() {
    let request = |credits| MoogleMailSendRequest {
        world: MoogleMailWorld::Main,
        message: MoogleMailMessageFields {
            recipient: "FakeSeller".to_owned(),
            subject: "Fake subject".to_owned(),
            body: "Fake body".to_owned(),
        },
        credits,
        cod: 0,
        equipment_ids: Vec::new(),
        category: None,
    };
    let left = super::request_digest(&request(49_000));
    let right = super::request_digest(&request(48_999));
    assert_ne!(left, right, "请求摘要必须含 Credits");
    let evidence = |digest| super::evidence_digest(MoogleMailWorld::Main, "3125364", digest);
    assert_ne!(evidence(&left), evidence(&right), "证据摘要必须含 Credits");
}

#[tokio::test]
async fn dispatch_budgets_stay_below_60s_lease_and_deadline_bounds_prepare_and_send() {
    use tokio::time::Instant;

    assert!(super::PREPARE_BUDGET < Duration::from_secs(60));
    assert!(super::LEASE_BUDGET - super::COMMIT_HEADROOM < Duration::from_secs(60));

    let server = MailDouble::start().await.expect("loopback server");
    let mail_transport = transport(&server, Duration::from_secs(5));

    // 反例 1：准备前已达租约截止，直接返回 None，零写入。
    assert!(
        mail_transport
            .prepare_consignment_dispatch_until(
                captured_mail(),
                Instant::now() - Duration::from_millis(1)
            )
            .await
            .is_none()
    );
    assert_eq!(server.write_requests(), 0);

    // 反例 2：准备完成但发送前截止已到期，持许可也不写入，按“未写信”收口。
    let expire_before_send = Instant::now() + Duration::from_millis(800);
    let prepared = mail_transport
        .prepare_consignment_dispatch_until(captured_mail(), expire_before_send)
        .await
        .expect("准备成功");
    tokio::time::sleep_until(expire_before_send + Duration::from_millis(20)).await;
    let outcome =
        mail_transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;
    assert_eq!(outcome, ConsignmentDispatchOutcome::NotWritten("send_deadline_expired"));
    assert_eq!(server.write_requests(), 0, "截止已过不再发起 POST");

    // 反例 3：发送超时按 Unknown 收口且只写一次。
    let slow_server = MailDouble::start().await.expect("slow loopback server");
    let slow_transport = transport(&slow_server, Duration::from_secs(5));
    let prepared = slow_transport
        .prepare_consignment_dispatch_until(
            captured_mail(),
            Instant::now() + Duration::from_secs(1),
        )
        .await
        .expect("准备成功");
    slow_server.set_fault(Some(Fault::SlowWriteSucceeded(Duration::from_secs(3))));
    let timed_out =
        slow_transport.execute_consignment_dispatch(prepared, permit(DELIVERY, 1).await).await;
    assert_eq!(timed_out, ConsignmentDispatchOutcome::Unknown);
    assert_eq!(slow_server.write_requests(), 1);
}

struct StaticOwnership(i64);

impl AdminCredentialRuntimeOwnership for StaticOwnership {
    fn check(&self) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn is_valid(&self) -> bool {
        true
    }

    fn mail_runtime_binding(&self) -> Option<MailRuntimeBinding> {
        Some(MailRuntimeBinding { generation: self.0 })
    }

    fn revoke_internal_use(&self) {}
}

fn persistent_transport(
    server: &MailDouble,
    credential_id: Uuid,
    state_version: i64,
    runtime_generation: i64,
) -> MoogleMailDeliveryTransport {
    let client = loopback_client(server.endpoint(), Duration::from_secs(5));
    server.set_captured_pages_complete(true);
    let credentials = MoogleMailCredentialSet::from_runtime_credentials(
        vec![MoogleMailRuntimeCredential {
            credential_id,
            state_version,
            world: None,
            player_name: None,
            cookie: MoogleMailCookie::new(COOKIE).expect("fixture cookie"),
        }],
        Arc::new(NoInvalidation),
        Some(Arc::new(StaticOwnership(runtime_generation))),
    )
    .expect("runtime credential set");
    MoogleMailDeliveryTransport::new(client, credentials, Arc::new(NoLoginKeys))
}

#[tokio::test]
async fn recheck_and_collection_reject_mismatched_credential_before_reading_sent() {
    let server = MailDouble::start().await.expect("loopback server");
    let credential_id = Uuid::from_u128(0xc001);
    let transport = persistent_transport(&server, credential_id, 3, 7);
    let mail = captured_mail();
    let expected = DeliverySendCredentialBinding {
        credential_id,
        credential_version: 3,
        runtime_generation: 7,
    };

    let mismatch_cases = [
        None,
        Some(DeliverySendCredentialBinding {
            credential_id: Uuid::from_u128(0xc002),
            ..expected.clone()
        }),
        Some(DeliverySendCredentialBinding { credential_version: 4, ..expected.clone() }),
    ];
    // 只读口径不比较运行代次：冻结代次 6、当前会话代次 7（Worker 重启后）仍是同一凭据。
    let restarted = DeliverySendCredentialBinding { runtime_generation: 6, ..expected };

    for credential in mismatch_cases {
        let recheck_target = ConsignmentDispatchRecheckTarget {
            credential: credential.clone(),
            ..recheck_target(canonical_mail_body_digest(&mail.body))
        };
        assert_eq!(
            transport.recheck_consignment_dispatch(&recheck_target).await,
            ConsignmentDispatchRecheck::CredentialMismatch,
            "凭据不符必须显式归类为 CredentialMismatch 而非 NotFound"
        );
        let collection_target = ConsignmentCollectionTarget {
            world: mail.world,
            sent_mid: "3125305".to_owned(),
            sending_at: Timestamp::parse_from_rfc3339("2000-01-01T00:00:00Z").expect("时刻"),
            recipient: mail.recipient.clone(),
            subject: mail.subject.clone(),
            body_digest: canonical_mail_body_digest(&mail.body),
            credits: mail.credits,
            cod: mail.cod,
            equipment_ids: mail.equipment_ids.clone(),
            credential,
        };
        assert_eq!(
            transport.observe_consignment_collection(&collection_target).await,
            ConsignmentCollection::CredentialMismatch,
            "凭据不符必须在读取 Sent 详情前归类为 CredentialMismatch"
        );
    }
    assert_eq!(server.read_requests(), 0, "凭据不符不得向 Sent 箱发任何读取请求");

    let matched_recheck = ConsignmentDispatchRecheckTarget {
        credential: Some(restarted.clone()),
        ..recheck_target(canonical_mail_body_digest(&mail.body))
    };
    assert!(matches!(
        transport.recheck_consignment_dispatch(&matched_recheck).await,
        ConsignmentDispatchRecheck::Found(_)
    ));

    let cash = cash_mail(49_000);
    let matched_collection = ConsignmentCollectionTarget {
        world: cash.world,
        sent_mid: "3125364".to_owned(),
        sending_at: Timestamp::parse_from_rfc3339("2000-01-01T00:00:00Z").expect("时刻"),
        recipient: cash.recipient.clone(),
        subject: cash.subject.clone(),
        body_digest: canonical_mail_body_digest(&cash.body),
        credits: 49_000,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: Some(restarted),
    };
    assert_eq!(
        transport.observe_consignment_collection(&matched_collection).await,
        ConsignmentCollection::Pending,
        "凭据相符（仅运行代次不同）时可正常读取未领取的 Sent 详情"
    );
}
