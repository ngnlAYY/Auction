//! 寄售隔离信的 Admin 解除（OLD2）：内容不变的重检不抬隔离版本，版本 1 的隔离在一次完成的重检之后
//! 必须能由管理员解除；解除接受与首判共用资产边界。
//!
//! 保护不变量 1、2、4、6：解除只建立在“最新观察 + 已完成重检”之上，同命令重放不建第二条工作，
//! 并发解除只有一个终局；Credits / COD 非零、Take 未证明或取得能力未就绪时接受被拒且不消费预约。
//! 首次隔离、重检领取与收口、解除全部经生产写端，只有重读器是替身。
//!
//! 夹具取生产解析器能产生的形状：默认是一封逐件可对应、但首判时取得能力未就绪的原信
//! （`TakeUnproven`，观察 `takeable=true`、无重复编号），解除前能力恢复就绪。重复原文编号的
//! 观察在生产里 `takeable` 恒为空，只出现在接受被拒的反例里。

use std::sync::Arc;
use std::time::Instant;

use auction_application::consignment::{
    AutoReleaseBinding, ConsignmentError, ConsignmentFuture, DepositActor,
    DepositBusinessRejection, DepositCommandService, EnvelopeStore, QuarantineRecheckFence,
    RecheckQuarantineCommand, ReleaseQuarantineCommand, ReleaseReceipt,
};
use auction_application::core::RequestHash;
use auction_application::mail::{
    QuarantineRecheckClaim, QuarantineRecheckReadError, QuarantineRecheckReader,
    QuarantineRecheckRound, QuarantineRecheckService, QuarantineRecheckStore,
    QuarantineReobservation,
};
use auction_domain::CommandId;
use auction_domain::consignment::deposit::{
    EnvelopeCapabilities, EnvelopeDecision, EnvelopeObservation, QuarantineReason, ReleaseKind,
};
use auction_storage::{DatabaseStore, DepositRepository};
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::deposit::envelope_command::{accepted_command, observation};
use super::super::deposit::envelopes::{repository, seed_base, worker_command};
use super::super::deposit::owner_recheck::round_request;
use super::super::deposit::support::{CODE_SEED, LISTING, RESERVATION, SESSION, body_codes};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

const UNPROVEN: ConsignmentError =
    ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven);

fn at(value: &str) -> Timestamp {
    Timestamp::parse_from_rfc3339(value).expect("固定时刻")
}

/// 被隔离原信在观察时的资产事实；默认是恢复取得能力后可整封接受的形状。
#[derive(Clone, Copy)]
struct Assets {
    credits: i64,
    cod: i64,
    takeable: Option<bool>,
    /// 原文编号重复；生产解析器在这种观察上必然把 `takeable` 置空。
    duplicate_raw_eid: bool,
}

const CLEAN: Assets = Assets { credits: 0, cod: 0, takeable: Some(true), duplicate_raw_eid: false };

/// 重读器替身：内容不变（复用隔离内最新观察）、内容变化（指向另一条源观察）或证据不可采信。
enum Reread {
    Same,
    // 以独立源观察行模拟内容变化即追加，不是生产读取器形状（生产重读器绑定最新观察，内容变化在追加前被拒）。
    Changed { observation_id: Uuid, manifest_digest: [u8; 32] },
    Invalid,
}

struct Reader {
    template: EnvelopeObservation,
    reread: Reread,
}

impl QuarantineRecheckReader for Reader {
    fn reread(
        &self,
        claim: &QuarantineRecheckClaim,
        _deadline: Instant,
    ) -> ConsignmentFuture<'_, Result<QuarantineReobservation, QuarantineRecheckReadError>> {
        let mut observed = self.template.clone();
        let remote_observation_id = match self.reread {
            Reread::Same => {
                observed.observation_id = claim.previous_observation_id;
                "reread-same".to_owned()
            }
            Reread::Changed { observation_id, manifest_digest } => {
                observed.observation_id = observation_id;
                observed.manifest_digest = manifest_digest;
                "reread-changed".to_owned()
            }
            Reread::Invalid => {
                return Box::pin(async { Ok(Err(QuarantineRecheckReadError::InvalidObservation)) });
            }
        };
        Box::pin(async move {
            Ok(Ok(QuarantineReobservation {
                remote_observation_id,
                observed_at: at("2026-01-01T05:00:00Z"),
                observation: observed,
                evidence_ref: None,
                attachments: Default::default(),
            }))
        })
    }
}

/// 一封经生产写端首次隔离的 `consign` 原信（版本 1，系统重检已自动排队）。
///
/// 首判时世界的取得与退回能力都未就绪：逐件可对应的原信按 `TakeUnproven` 隔离，重复编号的反例为
/// `DuplicateRawEid`，金额非零的反例为 `ReturnUnproven`。隔离落库后能力恢复就绪，之后的重检与
/// 解除都在就绪状态下进行。
struct Quarantined {
    _database: TestDatabase,
    owner: DatabaseStore,
    repository: DepositRepository,
    quarantine_id: Uuid,
    observation_id: Uuid,
    template: EnvelopeObservation,
}

impl Quarantined {
    async fn new(name: &str, assets: Assets) -> Self {
        let (database, owner) = TestDatabase::owner().await;
        let runtime = database.store().await.expect("运行账号");
        seed_base(runtime.postgres_pool()).await;
        let repository = repository(&database).await;
        let source_id = Uuid::new_v4();
        insert_observation(runtime.postgres_pool(), source_id, [0x7c; 32], assets).await;
        let mut template = observation(assets.duplicate_raw_eid);
        template.observation_id = source_id;
        template.manifest_digest = [0x7c; 32];
        template.credits = Some(assets.credits);
        template.cod = Some(assets.cod);
        template.takeable = assets.takeable;
        // 首判由存储在锁内按领域规则复算，夹具给出的原因必须与复算一致：重复编号先于匹配隔离；
        // 金额非零不可接受、退回能力未就绪时按退回未证明隔离；其余逐件可对应、取得未就绪。
        let reason = if assets.duplicate_raw_eid {
            QuarantineReason::DuplicateRawEid
        } else if assets.credits != 0 || assets.cod != 0 {
            QuarantineReason::ReturnUnproven
        } else {
            QuarantineReason::TakeUnproven
        };
        set_readiness(owner.postgres_pool(), false, false).await;
        let mut command = accepted_command(worker_command(name), at("2099-01-01T00:00:00Z"));
        command.request_hash = RequestHash::new([8; 32]);
        command.facts.observation = template.clone();
        command.facts.capabilities =
            EnvelopeCapabilities { safe_original_return: false, take_ready: false };
        command.decision = EnvelopeDecision::Quarantine(reason);
        let receipt = repository.decide_envelope(command).await.expect("首次隔离");
        set_readiness(owner.postgres_pool(), true, true).await;
        let quarantine = receipt.quarantine.expect("隔离引用");
        assert_eq!(quarantine.version, 1);
        // 首次隔离把源观察复制成隔离内的观察行；解除引用的是隔离内那一条。
        let observation_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM public.mail_envelope_observations WHERE quarantine_id = $1",
        )
        .bind(quarantine.quarantine_id)
        .one(owner.postgres_pool(), "隔离内观察")
        .await;
        Self {
            _database: database,
            owner,
            repository,
            quarantine_id: quarantine.quarantine_id,
            observation_id,
            template,
        }
    }

    fn pool(&self) -> &PgPool {
        self.owner.postgres_pool()
    }

    /// 经生产重检用例跑一轮：领取持久工作、重读、追加观察并收口。
    async fn recheck(&self, reread: Reread) -> QuarantineRecheckRound {
        let repository = Arc::new(self.repository.clone());
        let commands = Arc::new(DepositCommandService::new(
            repository.clone(),
            repository.clone(),
            repository.clone(),
            repository.clone(),
            repository.clone(),
        ));
        let reader = Arc::new(Reader { template: self.template.clone(), reread });
        QuarantineRecheckService::new(commands, repository, reader)
            .run_once(round_request(self.pool()).await)
            .await
            .expect("重检一轮")
    }

    /// 内容不变的重检：复用原观察，隔离版本保持 1，工作收口为 done。
    async fn confirm_unchanged(&self) {
        assert_eq!(
            self.recheck(Reread::Same).await,
            QuarantineRecheckRound::Appended {
                quarantine_version: 1,
                observation_id: self.observation_id,
            }
        );
        assert_eq!(self.quarantine().await, ("active".to_owned(), 1));
    }

    async fn queue_admin_recheck(&self, expected_version: u64) {
        self.repository
            .recheck_quarantine(RecheckQuarantineCommand {
                command_id: CommandId::from_uuid(Uuid::new_v4()),
                admin_actor: "fake-admin".to_owned(),
                quarantine_id: self.quarantine_id,
                expected_version,
                request_hash: RequestHash::new([0x5b; 32]),
                request_id: None,
            })
            .await
            .expect("排 Admin 重检");
    }

    fn admin(&self, kind: ReleaseKind, version: u64, byte: u8) -> ReleaseQuarantineCommand {
        ReleaseQuarantineCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            actor: DepositActor::Admin("fake-admin".to_owned()),
            quarantine_id: self.quarantine_id,
            expected_version: version,
            observation_id: self.observation_id,
            proposed_kind: kind,
            request_hash: RequestHash::new([byte; 32]),
            request_id: None,
            auto_binding: None,
            recheck: None,
        }
    }

    async fn release(
        &self,
        command: ReleaseQuarantineCommand,
    ) -> Result<ReleaseReceipt, ConsignmentError> {
        self.repository.release_quarantine(command).await
    }

    async fn quarantine(&self) -> (String, i64) {
        sqlx::query_as("SELECT state, version FROM public.mail_quarantines WHERE id = $1")
            .bind(self.quarantine_id)
            .one(self.pool(), "隔离状态")
            .await
    }

    /// (解除数, 终局数, Take 工作数, Return 工作数, 仍 active 的预约数)
    async fn effects(&self) -> (i64, i64, i64, i64, i64) {
        sqlx::query_as(
            "SELECT
                (SELECT count(*) FROM public.mail_quarantine_releases WHERE quarantine_id = $1),
                (SELECT count(*) FROM public.mail_final_dispositions),
                (SELECT count(*) FROM public.mail_disposition_work WHERE action = 'take'),
                (SELECT count(*) FROM public.mail_disposition_work WHERE action = 'return'),
                (SELECT count(*) FROM public.consignment_deposit_reservations
                 WHERE id = $2 AND state = 'active')",
        )
        .bind(self.quarantine_id)
        .bind(Uuid::parse_str(RESERVATION).expect("预约"))
        .one(self.pool(), "解除效果")
        .await
    }

    async fn assert_untouched(&self, version: i64, context: &str) {
        assert_eq!(self.quarantine().await, ("active".to_owned(), version), "{context}");
        assert_eq!(self.effects().await, (0, 0, 0, 0, 1), "{context}");
    }

    async fn recheck_states(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT state FROM public.mail_quarantine_rechecks
             WHERE quarantine_id = $1 ORDER BY available_at, id",
        )
        .bind(self.quarantine_id)
        .all(self.pool(), "重检工作状态")
        .await
    }
}

async fn set_readiness(pool: &PgPool, take_ready: bool, return_ready: bool) {
    sqlx::query(
        "UPDATE public.consignment_mail_readiness
         SET take_ready = $1, return_ready = $2, version = version + 1",
    )
    .bind(take_ready)
    .bind(return_ready)
    .run(pool, "切换世界能力")
    .await;
}

/// 生产行形态的源观察（派生事实带 `asset_count`，清单一件装备、正文带预约码）。
async fn insert_observation(pool: &PgPool, id: Uuid, digest: [u8; 32], assets: Assets) {
    sqlx::query(
        "INSERT INTO public.mail_envelope_observations
            (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
             mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
             evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
             returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
             season_window_id, body_code_digests)
         VALUES ($1, '12345', 'main', '555', $2, $3, 'fake-mailbox', NULL, NULL,
                 '2026-01-01T03:00:00Z', 'parser-v1', NULL, decode(repeat('66', 32), 'hex'),
                 decode(repeat('67', 32), 'hex'), $4, 'FakeSellerOne', 'FakeBot',
                 true, $5, $6, $7, 1,
                 '[{\"ordinal\":1,\"kind\":\"equipment\",\"name\":\"Fake Gear\",
                    \"raw_eid\":\"42\",\"canonical_eid\":\"42\",
                    \"protected_ref\":\"83000000-0000-0000-0000-000000000001\"}]'::jsonb,
                 jsonb_set('{\"subject_is_consign\":true,\"sender_identity\":\"verified\",
                   \"list_detail_consistent\":true,\"duplicate_raw_eid\":false,
                   \"canonical_alias_ambiguous\":false,\"unknown_attachment\":false,
                   \"system_rts\":false,\"legacy_auction_owner\":null,
                   \"received_minute_raw\":\"2026-01-01T03:00\",
                   \"asset_count\":1,
                   \"items\":[{\"ordinal\":1,\"world\":\"main\",\"tradeable\":true,
                               \"history_ok\":true}]}'::jsonb,
                   '{duplicate_raw_eid}', to_jsonb($9::boolean)),
                 NULL, $8)",
    )
    .bind(id)
    .bind(format!("source-{id}"))
    .bind(Uuid::parse_str(SESSION).expect("会话"))
    .bind(digest.as_slice())
    .bind(assets.takeable)
    .bind(assets.credits)
    .bind(assets.cod)
    .bind(body_codes(&[CODE_SEED]).to_concat())
    .bind(assets.duplicate_raw_eid)
    .run(pool, "写入源观察")
    .await;
}

/// 正例（退回）：版本 1 的隔离经一次内容不变的已完成重检后，Admin Return 成功，只建一条退回工作；
/// 同命令重放返回同一回执、不建第二条工作。
#[tokio::test]
async fn postgres_quarantine_release_return_succeeds_at_version_one_after_a_done_recheck() {
    let quarantined = Quarantined::new("old2-return", CLEAN).await;
    quarantined.confirm_unchanged().await;
    assert_eq!(quarantined.recheck_states().await, ["done"]);

    let command = quarantined.admin(ReleaseKind::Return, 1, 0x41);
    let released = quarantined.release(command.clone()).await.expect("Admin 解除并整封退回");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
    assert_eq!(quarantined.quarantine().await, ("released".to_owned(), 2));
    assert_eq!(quarantined.effects().await, (1, 1, 0, 1, 1), "只建一条退回工作，预约不动");

    let replay = quarantined.release(command).await.expect("同命令重放");
    assert_eq!(replay.release_id, released.release_id);
    assert_eq!(replay.decision_id, released.decision_id);
    assert_eq!(quarantined.effects().await, (1, 1, 0, 1, 1), "重放不建第二条工作");
}

/// 正例（接受）：首判因取得能力未就绪而隔离的原信，能力恢复且重检内容不变后 Admin Accept 成功，
/// 只建一条 Take 工作并消费预约；同命令重放幂等。
#[tokio::test]
async fn postgres_quarantine_release_accept_succeeds_at_version_one_after_a_done_recheck() {
    let quarantined = Quarantined::new("old2-accept", CLEAN).await;
    quarantined.confirm_unchanged().await;

    let command = quarantined.admin(ReleaseKind::Accept, 1, 0x42);
    let released = quarantined.release(command.clone()).await.expect("Admin 解除并整封接受");
    assert_eq!(released.decision_kind, ReleaseKind::Accept);
    assert_eq!(released.listing_changes.len(), 1);
    assert_eq!(released.listing_changes[0].listing_id, Uuid::parse_str(LISTING).expect("挂单"));
    assert_eq!(quarantined.effects().await, (1, 1, 1, 0, 0), "只建一条 Take 工作，预约已消费");

    let replay = quarantined.release(command).await.expect("同命令重放");
    assert_eq!(replay.decision_id, released.decision_id);
    assert_eq!(quarantined.effects().await, (1, 1, 1, 0, 0), "重放不建第二条工作");
}

/// 反例：没有已完成的重检（仍排队）、重检被取消、或完成后又排了新的重检时，版本 1 的解除被拒，
/// 隔离与预约不动；新排的重检完成后恢复可解除（离开再回来）。
#[tokio::test]
async fn postgres_quarantine_release_at_version_one_requires_a_done_recheck_and_none_pending() {
    // 首次隔离自动排入的系统重检还没跑。
    let queued = Quarantined::new("old2-queued", CLEAN).await;
    assert_eq!(queued.recheck_states().await, ["queued"]);
    for (kind, byte) in [(ReleaseKind::Return, 0x51), (ReleaseKind::Accept, 0x52)] {
        let error = queued.release(queued.admin(kind, 1, byte)).await.expect_err("未重检不能解除");
        assert_eq!(error, UNPROVEN);
    }
    queued.assert_untouched(1, "未完成重检").await;

    // 重读证据不可采信：工作收口为 cancelled，不算确认。
    let cancelled = Quarantined::new("old2-cancelled", CLEAN).await;
    assert_eq!(cancelled.recheck(Reread::Invalid).await, QuarantineRecheckRound::Reconciled);
    assert_eq!(cancelled.recheck_states().await, ["cancelled"]);
    let error = cancelled
        .release(cancelled.admin(ReleaseKind::Return, 1, 0x53))
        .await
        .expect_err("取消的重检不算确认");
    assert_eq!(error, UNPROVEN);
    cancelled.assert_untouched(1, "重检被取消").await;

    // 完成之后又排了新的重检：原信可能正在变化，先等它完成。
    let pending = Quarantined::new("old2-pending", CLEAN).await;
    pending.confirm_unchanged().await;
    pending.queue_admin_recheck(1).await;
    assert_eq!(pending.recheck_states().await, ["done", "queued"]);
    let error = pending
        .release(pending.admin(ReleaseKind::Return, 1, 0x54))
        .await
        .expect_err("仍有排队重检不能解除");
    assert_eq!(error, UNPROVEN);
    pending.assert_untouched(1, "仍有排队重检").await;
    pending.confirm_unchanged().await;
    assert_eq!(pending.recheck_states().await, ["done", "done"]);
    let released = pending
        .release(pending.admin(ReleaseKind::Return, 1, 0x55))
        .await
        .expect("新重检完成后可解除");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
    assert_eq!(pending.effects().await, (1, 1, 0, 1, 1));
}

/// 反例：重检读到新内容后隔离升到版本 2，引用版本 1 的旧观察被拒；引用最新观察照常解除。
#[tokio::test]
async fn postgres_quarantine_release_rejects_an_observation_that_is_not_the_latest() {
    let quarantined = Quarantined::new("old2-stale-observation", CLEAN).await;
    let changed = Uuid::new_v4();
    insert_observation(quarantined.pool(), changed, [0x7d; 32], CLEAN).await;
    let round = quarantined
        .recheck(Reread::Changed { observation_id: changed, manifest_digest: [0x7d; 32] })
        .await;
    let QuarantineRecheckRound::Appended { quarantine_version: 2, observation_id: latest } = round
    else {
        panic!("内容变化的重检应追加观察并抬到版本 2：{round:?}");
    };
    assert_ne!(latest, quarantined.observation_id);

    let error = quarantined
        .release(quarantined.admin(ReleaseKind::Return, 2, 0x61))
        .await
        .expect_err("旧观察不能支撑解除");
    assert_eq!(error, UNPROVEN);
    quarantined.assert_untouched(2, "引用非最新观察").await;

    let mut command = quarantined.admin(ReleaseKind::Return, 2, 0x62);
    command.observation_id = latest;
    let released = quarantined.release(command).await.expect("引用最新观察可解除");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
    assert_eq!(quarantined.effects().await, (1, 1, 0, 1, 1));
}

/// 资产边界反例：观察的 Credits 或 COD 非零、Take 未知或被否定、取得能力未就绪时，Accept 被拒，
/// 不消费预约、不建 Take；同一封信的 Return 不受资产边界约束。
#[tokio::test]
async fn postgres_quarantine_release_accept_is_bound_by_the_first_decision_asset_boundary() {
    let cases = [
        ("old2-credits", Assets { credits: 5, ..CLEAN }),
        ("old2-cod", Assets { cod: 7, ..CLEAN }),
        ("old2-take-unknown", Assets { takeable: None, ..CLEAN }),
        ("old2-take-denied", Assets { takeable: Some(false), ..CLEAN }),
    ];
    for (name, assets) in cases {
        let quarantined = Quarantined::new(name, assets).await;
        quarantined.confirm_unchanged().await;
        let error = quarantined
            .release(quarantined.admin(ReleaseKind::Accept, 1, 0x71))
            .await
            .expect_err("资产边界未证明不能接受");
        assert_eq!(error, UNPROVEN, "{name}");
        quarantined.assert_untouched(1, name).await;
    }

    // 取得能力未就绪：观察本身可接受，世界能力在锁内读出为未就绪。
    let unready = Quarantined::new("old2-take-unready", CLEAN).await;
    unready.confirm_unchanged().await;
    set_readiness(unready.pool(), false, true).await;
    let error = unready
        .release(unready.admin(ReleaseKind::Accept, 1, 0x72))
        .await
        .expect_err("取得能力未就绪不能接受");
    assert_eq!(error, UNPROVEN);
    unready.assert_untouched(1, "取得能力未就绪").await;
    // 退回只看退回能力与观察可退回；同一封信仍可由管理员整封退回。
    let released = unready
        .release(unready.admin(ReleaseKind::Return, 1, 0x73))
        .await
        .expect("取得未就绪不妨碍整封退回");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
    assert_eq!(unready.effects().await, (1, 1, 0, 1, 1));
}

/// 反例（重复原文编号）：首判必隔离的重复编号信，生产观察的 `takeable` 为空；重检完成后 Accept
/// 仍被拒、不消费预约，同一封信可由管理员整封退回。
#[tokio::test]
async fn postgres_quarantine_release_accept_rejects_a_duplicate_raw_eid_observation() {
    let duplicate = Assets { takeable: None, duplicate_raw_eid: true, ..CLEAN };
    let quarantined = Quarantined::new("old2-duplicate-eid", duplicate).await;
    quarantined.confirm_unchanged().await;

    let error = quarantined
        .release(quarantined.admin(ReleaseKind::Accept, 1, 0x74))
        .await
        .expect_err("重复编号的原信不能接受");
    assert_eq!(error, UNPROVEN);
    quarantined.assert_untouched(1, "重复原文编号").await;

    let released = quarantined
        .release(quarantined.admin(ReleaseKind::Return, 1, 0x75))
        .await
        .expect("重复编号的原信仍可整封退回");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
    assert_eq!(quarantined.effects().await, (1, 1, 0, 1, 1));
}

/// 并发：重检完成后两条不同命令同时解除（一退一收），只有一个终局、只建一条工作。
#[tokio::test]
async fn postgres_quarantine_release_concurrent_admin_commands_reach_one_final() {
    let quarantined = Quarantined::new("old2-concurrent", CLEAN).await;
    quarantined.confirm_unchanged().await;
    let (returned, accepted) = tokio::join!(
        quarantined.release(quarantined.admin(ReleaseKind::Return, 1, 0x81)),
        quarantined.release(quarantined.admin(ReleaseKind::Accept, 1, 0x82)),
    );
    assert_eq!(
        usize::from(returned.is_ok()) + usize::from(accepted.is_ok()),
        1,
        "只有一条解除成立：{returned:?} / {accepted:?}"
    );
    let (releases, finals, takes, returns, _) = quarantined.effects().await;
    assert_eq!((releases, finals, takes + returns), (1, 1, 1));
    assert_eq!(quarantined.quarantine().await, ("released".to_owned(), 2));
}

/// 自动路径沿用旧门：系统代行的解除在版本 1 不成立、不产生处置工作；外来或过期的重检围栏在任何
/// 判定之前返回 `LeaseLost`。
#[tokio::test]
async fn postgres_quarantine_release_system_path_keeps_the_version_gate_and_the_lease_fence() {
    let quarantined = Quarantined::new("old2-system", CLEAN).await;
    quarantined.confirm_unchanged().await;
    quarantined.queue_admin_recheck(1).await;
    let request = round_request(quarantined.pool()).await;
    let claim = quarantined
        .repository
        .claim_due(request.worker_id, request.now, request.lease_until)
        .await
        .expect("领取重检")
        .expect("应有重检工作");
    let current = QuarantineRecheckFence {
        work_id: claim.work_id,
        claim_token: claim.claim_token,
        fence: claim.fence,
    };
    let system = |recheck: QuarantineRecheckFence, byte: u8| ReleaseQuarantineCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        actor: DepositActor::System,
        quarantine_id: quarantined.quarantine_id,
        expected_version: 1,
        observation_id: quarantined.observation_id,
        proposed_kind: ReleaseKind::Return,
        request_hash: RequestHash::new([byte; 32]),
        request_id: None,
        auto_binding: Some(AutoReleaseBinding {
            observation_digest: [0x7c; 32],
            source_ref: "legacy-auction-owner:seller_payout".to_owned(),
        }),
        recheck: Some(recheck),
    };

    // 当前围栏通过围栏门，但版本 1 的系统解除没有“已完成重检”这条证明。
    let error = quarantined.release(system(current, 0x91)).await.expect_err("版本 1 不自动解除");
    assert_eq!(error, UNPROVEN);

    let foreign = QuarantineRecheckFence { fence: current.fence + 1, ..current };
    let error = quarantined.release(system(foreign, 0x92)).await.expect_err("外来围栏");
    assert_eq!(error, ConsignmentError::LeaseLost);

    sqlx::query(
        "UPDATE public.mail_quarantine_rechecks
         SET lease_until = clock_timestamp() - interval '1 minute' WHERE id = $1",
    )
    .bind(claim.work_id)
    .run(quarantined.pool(), "让重检租约过期")
    .await;
    let error = quarantined.release(system(current, 0x93)).await.expect_err("过期围栏");
    assert_eq!(error, ConsignmentError::LeaseLost);
    quarantined.assert_untouched(1, "系统路径").await;
}
