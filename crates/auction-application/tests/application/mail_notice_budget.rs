//! 邮件回信预算与登录 key 轮换的边界测试。
//!
//! 只使用窄端口替身，不连接数据库、不访问 MoogleMail。投递替身与存储入队校验同一口径：入站处理器产出的寄出与退回命令都必须落在统一投递判定内。

use std::sync::{Arc, Mutex};

use auction_application::core::{ApplicationError, ApplicationFuture, RequestHash};
use auction_application::mail::{
    MailDeliveryOperation, MailEquipmentAttachment, MailLoginKeyEnvelope, MailLoginKeyIssue,
    MailLoginKeyIssuer, MailMessage, MailNotificationTemplate, MailProcessor, MailProcessorService,
    MailReplyPolicy, MailReplyPolicySource, MailUserCommandKind, MailUserPort,
    MailUserRebindCommand, MailUserRegisterCommand, MailUserRekeyCommand, MailUserRekeyWrite,
    MailUserResult, MailUserResultCode, MailUserStore,
};
use auction_domain::EquipmentKey;
use uuid::Uuid;

use crate::support::mail_doubles::{
    FixedClock, NOW, NoAuctions, NoEquipment, RecordingDeliveries, mail_processor,
};
use crate::support::values::{at, block_on};

struct RecordingUsers {
    calls: Mutex<Vec<MailUserCommandKind>>,
    user_id: Uuid,
}

impl RecordingUsers {
    fn new() -> Self {
        Self { calls: Mutex::new(Vec::new()), user_id: Uuid::from_u128(7) }
    }
}

impl MailUserPort for RecordingUsers {
    fn register_or_recover(
        &self,
        _command: MailUserRegisterCommand,
    ) -> ApplicationFuture<'_, MailUserResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("register")) })
    }

    fn rebind_username(
        &self,
        _command: MailUserRebindCommand,
    ) -> ApplicationFuture<'_, MailUserResult> {
        self.calls.lock().unwrap().push(MailUserCommandKind::Rebind);
        let user_id = self.user_id;
        Box::pin(async move {
            Ok(MailUserResult { user_id: Some(user_id), code: MailUserResultCode::Rebound })
        })
    }

    fn rekey_login_key(
        &self,
        _command: MailUserRekeyCommand,
    ) -> ApplicationFuture<'_, MailUserResult> {
        self.calls.lock().unwrap().push(MailUserCommandKind::Rekey);
        let user_id = self.user_id;
        Box::pin(async move {
            Ok(MailUserResult { user_id: Some(user_id), code: MailUserResultCode::Rekeyed })
        })
    }
}

#[derive(Debug)]
struct TestPolicySource(Mutex<MailReplyPolicy>);

impl TestPolicySource {
    fn new(policy: MailReplyPolicy) -> Self {
        Self(Mutex::new(policy))
    }

    fn replace(&self, policy: MailReplyPolicy) {
        *self.0.lock().unwrap() = policy;
    }
}

impl MailReplyPolicySource for TestPolicySource {
    fn current(&self) -> MailReplyPolicy {
        *self.0.lock().unwrap()
    }
}

struct Service {
    processor: MailProcessorService<
        NoEquipment,
        NoAuctions,
        RecordingDeliveries,
        RecordingUsers,
        FixedClock,
    >,
    users: Arc<RecordingUsers>,
    deliveries: Arc<RecordingDeliveries>,
}

fn service(suppressed: bool) -> Service {
    service_with_policy(suppressed, Arc::new(TestPolicySource::new(MailReplyPolicy::default())))
}

fn service_with_policy(suppressed: bool, reply_policy: Arc<dyn MailReplyPolicySource>) -> Service {
    let users = Arc::new(RecordingUsers::new());
    let deliveries = Arc::new(if suppressed {
        RecordingDeliveries::suppressed()
    } else {
        RecordingDeliveries::default()
    });
    let processor = mail_processor(
        Arc::new(NoEquipment),
        Arc::new(NoAuctions),
        Arc::clone(&deliveries),
        Arc::clone(&users),
        reply_policy,
    );
    Service { processor, users, deliveries }
}

fn message(subject: &str, sender: &str, credits: i64) -> MailMessage {
    MailMessage {
        mailbox_key: "mooglemail:main".to_owned(),
        external_mail_id: format!("mid-{subject}-{credits}"),
        world_id: "main".to_owned(),
        received_at: at(NOW),
        sender: sender.to_owned(),
        subject: subject.to_owned(),
        body: String::new(),
        credits,
        cod: 0,
        attachments: Vec::new(),
        other_asset_count: 0,
        returnable: credits > 0,
        claimable: false,
        content_digest: [7; 32],
    }
}

fn run(
    service: &Service,
    message: MailMessage,
) -> auction_application::mail::MailProcessingDecision {
    let attempt = block_on(service.processor.process(message));
    attempt.result.expect("processing decision")
}

#[test]
fn rekey_sends_the_new_key_and_uses_the_account_cadence_template() {
    let service = service(false);
    let decision = run(&service, message("rekey", "ReKeyPlayer", 0));

    assert_eq!(decision.mail_kind, "rekey");
    assert_eq!(decision.decision_code, "rekey_accepted");
    assert_eq!(service.users.calls.lock().unwrap().as_slice(), &[MailUserCommandKind::Rekey]);
    let commands = service.deliveries.recorded();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].template, Some(MailNotificationTemplate::RekeyKey));
    assert_eq!(commands[0].result_code.as_deref(), Some("rekeyed"));
    assert_eq!(commands[0].user_key_user_id, Some(Uuid::from_u128(7)));
    assert_eq!(decision.metadata["notice_suppressed"], false);
}

#[test]
fn suppressed_account_notice_still_records_the_command_without_mailing() {
    let service = service(true);
    let decision = run(&service, message("rekey", "ReKeyPlayer", 0));

    assert_eq!(decision.decision_code, "rekey_accepted");
    assert_eq!(service.users.calls.lock().unwrap().len(), 1, "轮换命令仍必须提交");
    assert!(service.deliveries.recorded().is_empty(), "预算耗尽时不得入队回信");
    assert_eq!(decision.metadata["notice_suppressed"], true);
    assert_eq!(decision.metadata["delivery_ids"].as_array().map(Vec::len), Some(0));
}

#[test]
fn suppressed_explanation_keeps_the_asset_return_without_the_notice() {
    let service = service(true);
    let decision = run(&service, message("rebind", "AssetSender", 100));

    assert_eq!(decision.decision_code, "user_assets_rejected");
    let commands = service.deliveries.recorded();
    assert_eq!(commands.len(), 1, "退回操作必须仍然入队");
    assert_eq!(commands[0].operation, MailDeliveryOperation::Return);
    assert_eq!(decision.metadata["notice_suppressed"], true);
    assert_eq!(decision.metadata["delivery_ids"].as_array().map(Vec::len), Some(1));
}

/// 主题留空时游戏把它自动填成附件名，这类投稿按未知邮件整封退回。
fn blank_subject_submission(sender: &str) -> MailMessage {
    let mut mail = message("Legendary Ethereal Rapier of Slaughter", sender, 0);
    mail.attachments = vec![MailEquipmentAttachment {
        external_equipment_id: "424242".to_owned(),
        key: EquipmentKey::new("0123456789").unwrap(),
    }];
    mail.returnable = true;
    mail
}

/// 回归：未知主题带资产的来信只退回、不说明，发件人不知道投稿主题必须是 `auction`，只会
/// 原样重寄。退回与说明各自入队，说明信计入发件人的说明信预算。
#[test]
fn unknown_subject_with_assets_is_returned_with_an_explanation() {
    let service = service(false);
    let decision = run(&service, blank_subject_submission("BlankSubjectSeller"));

    assert_eq!(decision.mail_kind, "unknown");
    assert_eq!(decision.decision_code, "unknown_assets_rejected");
    let commands = service.deliveries.recorded();
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].operation, MailDeliveryOperation::Return);
    assert_eq!(commands[0].attachment_ids, ["424242"]);
    assert_eq!(commands[1].operation, MailDeliveryOperation::Send);
    assert_eq!(commands[1].template, Some(MailNotificationTemplate::UnknownAssetsRejected));
    assert_eq!(commands[1].result_code.as_deref(), Some("unknown_assets_rejected"));
    assert_eq!(commands[1].recipient, "BlankSubjectSeller");
    assert!(commands[1].attachment_ids.is_empty());
    let limit = service.deliveries.limits().last().copied().expect("说明信预算");
    assert!(limit.templates.contains(&"unknown_assets_rejected"));
    assert_eq!(decision.metadata["attachment_count"], 1);
    assert_eq!(decision.metadata["notice_suppressed"], false);
    assert_eq!(decision.metadata["delivery_ids"].as_array().map(Vec::len), Some(2));
}

#[test]
fn suppressed_unknown_explanation_keeps_the_asset_return() {
    let service = service(true);
    let decision = run(&service, blank_subject_submission("BlankSubjectSeller"));

    assert_eq!(decision.decision_code, "unknown_assets_rejected");
    assert_eq!(service.deliveries.operations(), [MailDeliveryOperation::Return]);
    assert_eq!(decision.metadata["notice_suppressed"], true);
    assert_eq!(decision.metadata["delivery_ids"].as_array().map(Vec::len), Some(1));
}

/// 系统发件人不是玩家：带资产的未知系统来信只退回，不向它寄说明信，也不占用预算。
#[test]
fn unknown_system_mail_with_assets_gets_no_explanation() {
    let service = service(false);
    let decision = run(&service, blank_subject_submission("MoogleMail"));

    assert_eq!(decision.decision_code, "unknown_assets_rejected");
    assert_eq!(service.deliveries.operations(), [MailDeliveryOperation::Return]);
    assert!(service.deliveries.limits().is_empty());
    assert_eq!(decision.metadata["notice_suppressed"], true);
}
/// 只带道具、材料或 Hath 的来信同样是带资产来信：投稿与账号邮件整封退回并说明，未知主题只退回，
/// 都不得当作无资产邮件归档或执行账号命令。
#[test]
fn other_assets_return_the_whole_mail_on_every_route() {
    for (subject, decision_code, notice) in [
        ("auction", "auction_assets_rejected", Some("auction_assets_rejected")),
        ("rebind", "user_assets_rejected", Some("user_assets_rejected")),
        ("hello", "unknown_assets_rejected", Some("unknown_assets_rejected")),
    ] {
        let service = service(false);
        let mut mail = message(subject, "AssetSender", 0);
        mail.other_asset_count = 1;
        mail.returnable = true;
        mail.claimable = true;
        assert_eq!(run(&service, mail).decision_code, decision_code, "{subject}");
        let commands = service.deliveries.recorded();
        assert_eq!(commands[0].operation, auction_application::mail::MailDeliveryOperation::Return);
        assert_eq!(commands.get(1).and_then(|command| command.result_code.as_deref()), notice);
        assert!(service.users.calls.lock().unwrap().is_empty(), "{subject}");
    }
}

#[test]
fn hot_policy_changes_explanation_limits_without_restart() {
    let source = Arc::new(TestPolicySource::new(MailReplyPolicy {
        account_reply_window_seconds: 120,
        explanation_mail_window_seconds: 60,
        explanation_mail_limit: 5,
    }));
    let service = service_with_policy(false, Arc::clone(&source) as Arc<_>);

    let first = run(&service, message("rebind", "AssetSender", 100));
    assert_eq!(first.decision_code, "user_assets_rejected");
    let first_limit = service.deliveries.limits().last().copied().expect("first budget");
    assert_eq!(first_limit.maximum, 5);
    assert_eq!(first_limit.since, at(NOW) - auction_time::Duration::seconds(60));

    source.replace(MailReplyPolicy {
        account_reply_window_seconds: 240,
        explanation_mail_window_seconds: 120,
        explanation_mail_limit: 2,
    });
    let mut second = message("rebind", "AssetSender", 100);
    second.external_mail_id = "mid-rebind-after-reload".to_owned();
    let second = run(&service, second);
    assert_eq!(second.decision_code, "user_assets_rejected");
    let second_limit = service.deliveries.limits().last().copied().expect("second budget");
    assert_eq!(second_limit.maximum, 2);
    assert_eq!(second_limit.since, at(NOW) - auction_time::Duration::seconds(120));
}

struct StubStore {
    write: Mutex<Option<MailUserRekeyWrite>>,
}

impl MailUserStore for StubStore {
    fn find_registration_user_id(&self, _username: String) -> ApplicationFuture<'_, Option<Uuid>> {
        Box::pin(async { Ok(Some(Uuid::from_u128(9))) })
    }

    fn find_mail_command(
        &self,
        _command_id: auction_domain::CommandId,
        _kind: MailUserCommandKind,
        _request_hash: RequestHash,
    ) -> ApplicationFuture<'_, Option<MailUserResult>> {
        Box::pin(async { Ok(None) })
    }

    fn register_or_recover(
        &self,
        _write: auction_application::mail::MailUserRegisterWrite,
    ) -> ApplicationFuture<'_, MailUserResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("register")) })
    }

    fn rebind_username(
        &self,
        _command: MailUserRebindCommand,
    ) -> ApplicationFuture<'_, MailUserResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("rebind")) })
    }

    fn rekey_login_key(&self, write: MailUserRekeyWrite) -> ApplicationFuture<'_, MailUserResult> {
        let user_id = write.user_id;
        *self.write.lock().unwrap() = Some(write);
        Box::pin(async move {
            Ok(MailUserResult { user_id: Some(user_id), code: MailUserResultCode::Rekeyed })
        })
    }
}

struct StubIssuer;

impl MailLoginKeyIssuer for StubIssuer {
    fn issue(&self, _user_id: Uuid) -> ApplicationFuture<'_, MailLoginKeyIssue> {
        Box::pin(async {
            Ok(MailLoginKeyIssue {
                public_key_hash: [42; 32],
                envelope: MailLoginKeyEnvelope::new(
                    vec![1; 24],
                    vec![2; 12],
                    "test-key".to_owned(),
                    "fingerprint".to_owned(),
                )
                .unwrap(),
            })
        })
    }
}

#[test]
fn rekey_service_writes_a_fresh_envelope_under_the_locked_user_id() {
    let store = Arc::new(StubStore { write: Mutex::new(None) });
    let service =
        auction_application::mail::MailUserService::new(Arc::clone(&store), Arc::new(StubIssuer));
    let command = MailUserRekeyCommand {
        command_id: auction_domain::CommandId::from_uuid(Uuid::from_u128(11)),
        request_hash: RequestHash::new([3; 32]),
        username: "ReKeyPlayer".to_owned(),
        now: at(NOW),
    };
    let result = block_on(service.rekey_login_key(command)).expect("rekey result");
    assert_eq!(result.code, MailUserResultCode::Rekeyed);
    let write = store.write.lock().unwrap().take().expect("store must receive rekey write");
    assert_eq!(write.user_id, Uuid::from_u128(9));
    assert_eq!(write.public_key_hash, [42; 32]);
    assert_eq!(write.envelope.ciphertext(), &[1; 24]);
    assert_eq!(write.envelope.nonce(), &[2; 12]);
    assert_eq!(write.envelope.encryption_key_id(), "test-key");
    assert_eq!(write.envelope.fingerprint(), "fingerprint");
}
