//! 隔离重检的残余停摆（QI1）：解除门、重读未被采信时的退避与滞留清单。
//!
//! 首次隔离、重检领取与收口、追加观察、解除全部经生产写端与生产应用用例，只有重读器是替身。
//! 期望行为：
//! - 重读的清单或会话绑定摘要与隔离内最新观察不一致时不被采信：不追加、不抬版本，重检保持待处理
//!   并按持久到期时间重读，解除门继续拒绝；原信恢复一致后同一条工作完成。
//! - 初始版本隔离的解除只认当前版本最近一次收口的重检：done 之后被取消即须重新重检。
//! - 指向已解除隔离的重检在重读到未入账内容时收口为 cancelled，不再重领。
//! - 滞留清单把“长期重试”与“最近一次被取消”的 active 隔离列为 quarantine_recheck_unconfirmed。
//!
//! 另有两条只钉住现状、不代表期望的用例：替身形状（重读结果指向另一条源观察行，生产读取器不会
//! 这样做）下的 A→B→A，以及同内容先无旧 owner、后有旧 owner 时 owner 被命令账本重放吞掉（夹具不是
//! 生产可达形状）。两者另行设计时须同步改写。

use std::sync::Arc;
use std::time::Instant;

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, DepositActor, DepositBusinessRejection,
    DepositCommandService, EnvelopeStore, ObservationReceipt, RecheckQuarantineCommand,
    ReleaseQuarantineCommand, ReleaseReceipt,
};
use auction_application::core::RequestHash;
use auction_application::mail::{
    DispositionReconcileReason, DispositionRetryReason, QuarantineRecheckClaim,
    QuarantineRecheckReadError, QuarantineRecheckReader, QuarantineRecheckRound,
    QuarantineRecheckService, QuarantineRecheckStore, QuarantineReobservation,
};
use auction_domain::CommandId;
use auction_domain::consignment::deposit::{
    EnvelopeCapabilities, EnvelopeDecision, EnvelopeObservation, LegacyAuctionOwner,
    QuarantineReason, ReleaseKind,
};
use auction_storage::{DatabaseStore, DepositRepository};
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::deposit::envelope_command::{accepted_command, observation};
use super::super::deposit::envelopes::{repository, seed_base, worker_command};
use super::super::deposit::owner_recheck::round_request;
use super::super::deposit::support::{CODE_SEED, RESERVATION, SESSION, body_codes};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

const UNPROVEN: ConsignmentError =
    ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven);
const DIGEST_A: [u8; 32] = [0x7c; 32];
const DIGEST_B: [u8; 32] = [0x7d; 32];
const STILL_ACTIVE: &str = "rechecked_quarantine_still_active";
const UNCONFIRMED: &str = "quarantine_recheck_unconfirmed";

fn at(value: &str) -> Timestamp {
    Timestamp::parse_from_rfc3339(value).expect("固定时刻")
}

/// 重读器替身。observation_id 为 None 时与生产读取器一致：观察身份取隔离内最新观察。
struct Reader {
    template: EnvelopeObservation,
    observation_id: Option<Uuid>,
    manifest_digest: [u8; 32],
    remote_observation_id: &'static str,
    legacy_auction_owner: Option<LegacyAuctionOwner>,
    /// 生产读取器只在身份为 Verified 且同 UID 续读时沿用旧会话摘要；其余情形保留本次读取的新摘要。
    session_binding_digest: Option<[u8; 32]>,
    /// 读取器直接判为不可采信（生产里是 AllowlistDenied、空远端身份或空摘要）。
    invalid: bool,
}

impl QuarantineRecheckReader for Reader {
    fn reread(
        &self,
        claim: &QuarantineRecheckClaim,
        _deadline: Instant,
    ) -> ConsignmentFuture<'_, Result<QuarantineReobservation, QuarantineRecheckReadError>> {
        let mut observed = self.template.clone();
        observed.observation_id = self.observation_id.unwrap_or(claim.previous_observation_id);
        observed.manifest_digest = self.manifest_digest;
        observed.legacy_auction_owner = self.legacy_auction_owner;
        if let Some(digest) = self.session_binding_digest {
            observed.session_binding_digest = digest;
        }
        let invalid = self.invalid;
        let remote_observation_id = self.remote_observation_id.to_owned();
        Box::pin(async move {
            if invalid {
                return Ok(Err(QuarantineRecheckReadError::InvalidObservation));
            }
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

/// 一封经生产写端首次隔离的 consign 原信（内容 A，版本 1，系统重检已自动排队）。
struct Quarantined {
    _database: TestDatabase,
    owner: DatabaseStore,
    repository: DepositRepository,
    quarantine_id: Uuid,
    /// 隔离内版本 1 的观察行（内容 A）。
    observation_a: Uuid,
    template: EnvelopeObservation,
}

impl Quarantined {
    async fn new(name: &str) -> Self {
        let (database, owner) = TestDatabase::owner().await;
        let runtime = database.store().await.expect("运行账号");
        seed_base(runtime.postgres_pool()).await;
        let repository = repository(&database).await;
        let source_id = Uuid::new_v4();
        insert_observation(runtime.postgres_pool(), source_id, DIGEST_A).await;
        let mut template = observation(false);
        template.observation_id = source_id;
        template.manifest_digest = DIGEST_A;
        template.credits = Some(0);
        template.cod = Some(0);
        template.takeable = Some(true);
        set_readiness(owner.postgres_pool(), false, false).await;
        let mut command = accepted_command(worker_command(name), at("2099-01-01T00:00:00Z"));
        command.request_hash = RequestHash::new([8; 32]);
        command.facts.observation = template.clone();
        command.facts.capabilities =
            EnvelopeCapabilities { safe_original_return: false, take_ready: false };
        command.decision = EnvelopeDecision::Quarantine(QuarantineReason::TakeUnproven);
        let receipt = repository.decide_envelope(command).await.expect("首次隔离");
        set_readiness(owner.postgres_pool(), true, true).await;
        let quarantine = receipt.quarantine.expect("隔离引用");
        assert_eq!(quarantine.version, 1);
        let observation_a: Uuid = sqlx::query_scalar(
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
            observation_a,
            template,
        }
    }

    fn pool(&self) -> &PgPool {
        self.owner.postgres_pool()
    }

    async fn recheck(
        &self,
        observation_id: Option<Uuid>,
        manifest_digest: [u8; 32],
        remote_observation_id: &'static str,
        legacy_auction_owner: Option<LegacyAuctionOwner>,
    ) -> QuarantineRecheckRound {
        self.try_recheck(
            observation_id,
            manifest_digest,
            remote_observation_id,
            legacy_auction_owner,
        )
        .await
        .expect("重检一轮")
    }

    async fn try_recheck(
        &self,
        observation_id: Option<Uuid>,
        manifest_digest: [u8; 32],
        remote_observation_id: &'static str,
        legacy_auction_owner: Option<LegacyAuctionOwner>,
    ) -> Result<QuarantineRecheckRound, ConsignmentError> {
        self.run_reader(Reader {
            template: self.template.clone(),
            observation_id,
            manifest_digest,
            remote_observation_id,
            legacy_auction_owner,
            session_binding_digest: None,
            invalid: false,
        })
        .await
    }

    async fn run_reader(&self, reader: Reader) -> Result<QuarantineRecheckRound, ConsignmentError> {
        let repository = Arc::new(self.repository.clone());
        let commands = Arc::new(DepositCommandService::new(
            repository.clone(),
            repository.clone(),
            repository.clone(),
            repository.clone(),
            repository.clone(),
        ));
        QuarantineRecheckService::new(commands, repository, Arc::new(reader))
            .run_once(round_request(self.pool()).await)
            .await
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

    async fn release(
        &self,
        kind: ReleaseKind,
        version: u64,
        observation_id: Uuid,
        byte: u8,
    ) -> Result<ReleaseReceipt, ConsignmentError> {
        self.repository
            .release_quarantine(ReleaseQuarantineCommand {
                command_id: CommandId::from_uuid(Uuid::new_v4()),
                actor: DepositActor::Admin("fake-admin".to_owned()),
                quarantine_id: self.quarantine_id,
                expected_version: version,
                observation_id,
                proposed_kind: kind,
                request_hash: RequestHash::new([byte; 32]),
                request_id: None,
                auto_binding: None,
                recheck: None,
            })
            .await
    }

    async fn quarantine(&self) -> (String, i64) {
        sqlx::query_as("SELECT state, version FROM public.mail_quarantines WHERE id = $1")
            .bind(self.quarantine_id)
            .one(self.pool(), "隔离状态")
            .await
    }

    /// 隔离内观察，按解除门与重检领取读“最新观察”的同一排序倒排：(id, 版本, 摘要首字节, 旧 owner)。
    async fn observations(&self) -> Vec<(Uuid, i64, i32, Option<String>)> {
        sqlx::query_as(
            "SELECT id, quarantine_version, get_byte(manifest_digest, 0),
                    derived_facts->>'legacy_auction_owner'
             FROM public.mail_envelope_observations WHERE quarantine_id = $1
             ORDER BY quarantine_version DESC, observed_at DESC, id DESC",
        )
        .bind(self.quarantine_id)
        .all(self.pool(), "隔离内观察")
        .await
    }

    async fn recheck_states(&self) -> Vec<(String, i64)> {
        sqlx::query_as(
            "SELECT state, requested_version FROM public.mail_quarantine_rechecks
             WHERE quarantine_id = $1 ORDER BY available_at, id",
        )
        .bind(self.quarantine_id)
        .all(self.pool(), "重检工作状态")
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

    async fn append_commands(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM public.consignment_commands
             WHERE operation = 'append_quarantine_observation' AND request_target = $1",
        )
        .bind(self.quarantine_id.to_string())
        .one(self.pool(), "追加观察命令数")
        .await
    }

    /// 唯一一条待处理重检：(状态, 领取次数, 到期时间是否晚于数据库当前时刻)。
    async fn pending_recheck(&self) -> (String, i32, bool) {
        sqlx::query_as(
            "SELECT state, attempt_count, available_at > clock_timestamp()
             FROM public.mail_quarantine_rechecks
             WHERE quarantine_id = $1 AND state IN ('queued', 'leased')",
        )
        .bind(self.quarantine_id)
        .one(self.pool(), "待处理重检")
        .await
    }

    /// 把退避中的重检改为立即到期（等价于等到持久化的到期时间）。
    async fn make_recheck_due(&self) {
        sqlx::query(
            "UPDATE public.mail_quarantine_rechecks
             SET available_at = clock_timestamp() - interval '1 second'
             WHERE quarantine_id = $1 AND state = 'queued'",
        )
        .bind(self.quarantine_id)
        .run(self.pool(), "让重检到期")
        .await;
    }

    /// 滞留清单里两项隔离统计的分组：(统计项, 分组键, 行数)。
    async fn quarantine_stuck_exits(&self) -> Vec<(&'static str, serde_json::Value, i64)> {
        self.owner
            .consignment_stuck_exits()
            .await
            .expect("滞留清单")
            .into_iter()
            .filter(|group| [STILL_ACTIVE, UNCONFIRMED].contains(&group.check))
            .map(|group| (group.check, group.detail, group.count))
            .collect()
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

/// 生产行形态的源观察（一件装备、正文带预约码、可领取）。
async fn insert_observation(pool: &PgPool, id: Uuid, digest: [u8; 32]) {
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
                 true, true, 0, 0, 1,
                 '[{\"ordinal\":1,\"kind\":\"equipment\",\"name\":\"Fake Gear\",
                    \"raw_eid\":\"42\",\"canonical_eid\":\"42\",
                    \"protected_ref\":\"83000000-0000-0000-0000-000000000001\"}]'::jsonb,
                 '{\"subject_is_consign\":true,\"sender_identity\":\"verified\",
                   \"list_detail_consistent\":true,\"duplicate_raw_eid\":false,
                   \"canonical_alias_ambiguous\":false,\"unknown_attachment\":false,
                   \"system_rts\":false,\"legacy_auction_owner\":null,
                   \"received_minute_raw\":\"2026-01-01T03:00\",
                   \"asset_count\":1,
                   \"items\":[{\"ordinal\":1,\"world\":\"main\",\"tradeable\":true,
                               \"history_ok\":true}]}'::jsonb,
                 NULL, $5)",
    )
    .bind(id)
    .bind(format!("source-{id}"))
    .bind(Uuid::parse_str(SESSION).expect("会话"))
    .bind(digest.as_slice())
    .bind(body_codes(&[CODE_SEED]).to_concat())
    .run(pool, "写入源观察")
    .await;
}

/// 现状（替身形状，生产不可达：生产重读器把重读观察绑定到最新观察，内容变成 B 的重读在追加前
/// 被拒，走不到版本 2）：A（版本 1）→ 重读到 B（版本 2）→ 重读回 A。第三次重读命中版本 1 的旧观察，
/// 不追加、不抬版本，重检按“回执版本低于领取版本”收口为 cancelled；最新观察停在 B。
/// 解除门：引用 A 被拒；引用 B 放行，接受时终局槽被占、预约被消费、Take 工作冻结的是 B 的清单。
#[tokio::test]
async fn postgres_quarantine_identity_flip_back_to_seen_content_keeps_the_middle_observation_latest()
 {
    let quarantined = Quarantined::new("qi1-flip").await;
    // 第一次重检（首次隔离自动排入）：重读到 B。替身让重读结果指向另一条内容为 B 的源观察行。
    let source_b = Uuid::new_v4();
    insert_observation(quarantined.pool(), source_b, DIGEST_B).await;
    let round = quarantined.recheck(Some(source_b), DIGEST_B, "reread-b", None).await;
    let QuarantineRecheckRound::Appended { quarantine_version: 2, observation_id: observation_b } =
        round
    else {
        panic!("读到 B 应追加观察并升到版本 2：{round:?}");
    };
    assert_eq!(quarantined.quarantine().await, ("active".to_owned(), 2));

    // 第二次重检：读回 A。
    quarantined.queue_admin_recheck(2).await;
    let round = quarantined.recheck(None, DIGEST_A, "reread-a", None).await;
    assert_eq!(round, QuarantineRecheckRound::Reconciled, "回到旧内容的重检被收口为 cancelled");
    assert_eq!(quarantined.quarantine().await, ("active".to_owned(), 2), "版本没有前进");
    assert_eq!(
        quarantined.observations().await,
        [
            (observation_b, 2, i32::from(DIGEST_B[0]), None),
            (quarantined.observation_a, 1, i32::from(DIGEST_A[0]), None),
        ],
        "没有追加第三条观察，最新观察仍是 B"
    );
    assert_eq!(
        quarantined.recheck_states().await,
        [("done".to_owned(), 1), ("cancelled".to_owned(), 2)]
    );

    // 再来一次也一样：同一内容以另一远端身份重读仍命中版本 1 的旧行。
    quarantined.queue_admin_recheck(2).await;
    let round = quarantined.recheck(None, DIGEST_A, "reread-a-again", None).await;
    assert_eq!(round, QuarantineRecheckRound::Reconciled);
    assert_eq!(quarantined.observations().await.len(), 2);

    // 解除门：引用 A（当前真实内容）被拒，隔离与预约不动。
    for (kind, byte) in [(ReleaseKind::Return, 0xa1), (ReleaseKind::Accept, 0xa2)] {
        let error = quarantined
            .release(kind, 2, quarantined.observation_a, byte)
            .await
            .expect_err("引用非最新观察");
        assert_eq!(error, UNPROVEN);
    }
    assert_eq!(quarantined.effects().await, (0, 0, 0, 0, 1));

    // 引用 B（已不是原信当前内容）放行：终局槽占用、预约消费、Take 工作冻结 B 的清单。
    let released = quarantined
        .release(ReleaseKind::Accept, 2, observation_b, 0xa3)
        .await
        .expect("引用最新观察 B 的接受过门");
    assert_eq!(released.decision_kind, ReleaseKind::Accept);
    assert_eq!(quarantined.quarantine().await, ("released".to_owned(), 3));
    assert_eq!(quarantined.effects().await, (1, 1, 1, 0, 0));
    let frozen: (Uuid, i32) = sqlx::query_as(
        "SELECT expected_observation_id, get_byte(manifest_digest, 0)
         FROM public.mail_disposition_work",
    )
    .one(quarantined.pool(), "Take 工作冻结清单")
    .await;
    assert_eq!(frozen, (observation_b, i32::from(DIGEST_B[0])));
}

/// 不变量 4、6（生产读取器形状）：重读观察的身份恒为隔离内最新观察，内容变化的重读在追加前被
/// EvidenceConflict 拒绝——不追加观察、不抬版本、不留命令行。重检不收口为 cancelled，而是带持久
/// 到期时间回到 queued：期间不能再排重检，版本 1 的解除因“仍有待处理重检”被拒、零副作用。
/// 内容读回 A 后同一条工作完成，解除恢复可用。
#[tokio::test]
async fn postgres_quarantine_reread_bound_to_the_latest_observation_never_appends_changed_content()
{
    let quarantined = Quarantined::new("qi1-bound").await;
    for attempt in 1..=2 {
        let round = quarantined
            .try_recheck(None, DIGEST_B, "content-b", None)
            .await
            .expect("内容变化的重读不再以错误结束本轮");
        assert_eq!(round, QuarantineRecheckRound::Retried);
        assert_eq!(quarantined.quarantine().await, ("active".to_owned(), 1));
        assert_eq!(
            quarantined.observations().await,
            [(quarantined.observation_a, 1, i32::from(DIGEST_A[0]), None)]
        );
        assert_eq!(quarantined.recheck_states().await, [("queued".to_owned(), 1)]);
        assert_eq!(
            quarantined.pending_recheck().await,
            ("queued".to_owned(), attempt, true),
            "退避到期时间已持久化且晚于当前时刻，领取次数递增"
        );
        assert_eq!(quarantined.append_commands().await, 0, "拒绝随事务回滚，不留命令行");
        let conflicts: i64 =
            sqlx::query_scalar("SELECT count(*) FROM public.mail_observation_conflicts")
                .one(quarantined.pool(), "观察冲突数")
                .await;
        assert_eq!(conflicts, 0, "这条拒绝路径不登记冲突事实");

        // 未到期不重领：再跑一轮是 Idle，不触发重读。
        let round = quarantined.recheck(None, DIGEST_A, "content-a", None).await;
        assert_eq!(round, QuarantineRecheckRound::Idle);

        // 工作仍待处理：不能再排重检，版本 1 的解除被拒。
        let error = quarantined
            .repository
            .recheck_quarantine(RecheckQuarantineCommand {
                command_id: CommandId::from_uuid(Uuid::new_v4()),
                admin_actor: "fake-admin".to_owned(),
                quarantine_id: quarantined.quarantine_id,
                expected_version: 1,
                request_hash: RequestHash::new([0x5c; 32]),
                request_id: None,
            })
            .await
            .expect_err("已有待处理重检");
        assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::DispositionConflict));
        for (kind, byte) in [(ReleaseKind::Return, 0xb1), (ReleaseKind::Accept, 0xb3)] {
            let error = quarantined
                .release(kind, 1, quarantined.observation_a, byte)
                .await
                .expect_err("没有已完成的重检且仍有待处理重检");
            assert_eq!(error, UNPROVEN);
        }
        assert_eq!(quarantined.effects().await, (0, 0, 0, 0, 1));

        // 到期后同一条工作被重新领取；内容仍是 B 时重复上面的结局。
        quarantined.make_recheck_due().await;
    }

    // 内容读回 A：命中版本 1 的观察，同一条工作完成，Admin 可解除。
    let round = quarantined.recheck(None, DIGEST_A, "content-a", None).await;
    assert_eq!(
        round,
        QuarantineRecheckRound::Appended {
            quarantine_version: 1,
            observation_id: quarantined.observation_a,
        }
    );
    assert_eq!(quarantined.recheck_states().await, [("done".to_owned(), 1)]);
    let released = quarantined
        .release(ReleaseKind::Return, 1, quarantined.observation_a, 0xb2)
        .await
        .expect("内容回到 A 且重检完成后可解除");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
    assert_eq!(quarantined.effects().await, (1, 1, 0, 1, 1));
}

async fn expire_recheck_lease(quarantined: &Quarantined) {
    sqlx::query(
        "UPDATE public.mail_quarantine_rechecks
         SET lease_until = clock_timestamp() - interval '1 minute'
         WHERE quarantine_id = $1 AND state = 'leased'",
    )
    .bind(quarantined.quarantine_id)
    .run(quarantined.pool(), "让重检租约过期")
    .await;
}

/// 现状（只证明 owner 被吞；夹具是 system_rts=false 的 consign 原信，生产的旧 owner 判定对它恒
/// 返回 None，不是生产可达形状）：远端观察身份只由内容派生，追加命令 ID 与请求摘要都不含旧 owner。
/// 同一内容第一次重读没有 owner（回执：版本 1）、之后读出 owner 时，追加命令按账本重放返回版本 1 的
/// 旧回执，owner 事实不落库；系统解除在版本 1 过不了门，重检回到排队重试，Admin 解除也因仍有待处理
/// 重检被拒。
#[tokio::test]
async fn postgres_quarantine_owner_found_after_an_ownerless_reread_is_swallowed_by_command_replay()
{
    let quarantined = Quarantined::new("qi1-owner-replay").await;
    let round = quarantined.recheck(None, DIGEST_A, "content-a", None).await;
    assert_eq!(
        round,
        QuarantineRecheckRound::Appended {
            quarantine_version: 1,
            observation_id: quarantined.observation_a,
        }
    );
    assert_eq!(quarantined.append_commands().await, 1);

    quarantined.queue_admin_recheck(1).await;
    let round = quarantined
        .recheck(None, DIGEST_A, "content-a", Some(LegacyAuctionOwner::SellerPayout))
        .await;
    assert_eq!(round, QuarantineRecheckRound::Retried, "自动交接失败后按退避重试");
    assert_eq!(quarantined.quarantine().await, ("active".to_owned(), 1));
    assert_eq!(
        quarantined.observations().await,
        [(quarantined.observation_a, 1, i32::from(DIGEST_A[0]), None)],
        "读出的 owner 没有追加成观察"
    );
    assert_eq!(quarantined.append_commands().await, 1, "第二次追加是同一命令的重放");
    assert_eq!(
        quarantined.recheck_states().await,
        [("done".to_owned(), 1), ("queued".to_owned(), 1)]
    );
    let error = quarantined
        .release(ReleaseKind::Return, 1, quarantined.observation_a, 0xc1)
        .await
        .expect_err("仍有待处理重检");
    assert_eq!(error, UNPROVEN);
}

fn invalid_reader(quarantined: &Quarantined) -> Reader {
    Reader {
        template: quarantined.template.clone(),
        observation_id: None,
        manifest_digest: DIGEST_A,
        remote_observation_id: "content-a",
        legacy_auction_owner: None,
        session_binding_digest: None,
        invalid: true,
    }
}

/// 不变量 4、6：版本 1 的解除门只认当前版本最近一次收口的重检。done 之后再排一次重检、读取器判为
/// 不可采信而收口为 cancelled，更早的 done 不再算确认：Return 与 Accept 都按证据未证明拒绝且零
/// 副作用；再排重检并得到 done 后解除恢复可用。
#[tokio::test]
async fn postgres_quarantine_release_needs_a_done_recheck_after_a_cancelled_one() {
    let quarantined = Quarantined::new("qi1-done-then-cancelled").await;
    let round = quarantined.recheck(None, DIGEST_A, "content-a", None).await;
    assert!(matches!(round, QuarantineRecheckRound::Appended { quarantine_version: 1, .. }));

    quarantined.queue_admin_recheck(1).await;
    let round = quarantined.run_reader(invalid_reader(&quarantined)).await.expect("重检一轮");
    assert_eq!(round, QuarantineRecheckRound::Reconciled);
    assert_eq!(
        quarantined.recheck_states().await,
        [("done".to_owned(), 1), ("cancelled".to_owned(), 1)]
    );

    for (kind, byte) in [(ReleaseKind::Return, 0xd1), (ReleaseKind::Accept, 0xd2)] {
        let error = quarantined
            .release(kind, 1, quarantined.observation_a, byte)
            .await
            .expect_err("最近一次重检被取消后，更早的 done 不再让解除过门");
        assert_eq!(error, UNPROVEN);
    }
    assert_eq!(quarantined.quarantine().await, ("active".to_owned(), 1));
    assert_eq!(quarantined.effects().await, (0, 0, 0, 0, 1));

    // 重新重检并完成：最近一次收口的重检回到 done，解除成立。
    quarantined.queue_admin_recheck(1).await;
    let round = quarantined.recheck(None, DIGEST_A, "content-a", None).await;
    assert!(matches!(round, QuarantineRecheckRound::Appended { quarantine_version: 1, .. }));
    assert_eq!(
        quarantined.recheck_states().await,
        [("done".to_owned(), 1), ("cancelled".to_owned(), 1), ("done".to_owned(), 1)]
    );
    let released = quarantined
        .release(ReleaseKind::Return, 1, quarantined.observation_a, 0xd3)
        .await
        .expect("最近一次重检完成后可解除");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
    assert_eq!(quarantined.effects().await, (1, 1, 0, 1, 1));
}

/// 不变量 4、6（生产读取器形状）：身份不是 Verified 的原信（读不出收件人等）重读时保留本次读取的
/// 会话绑定摘要，它含认证观察时刻、每次不同。清单逐字节相同也过不了“与最新观察同会话摘要”的
/// 核对：每轮都退避重读，永远得不到 done，隔离不可解除。
#[tokio::test]
async fn postgres_quarantine_unverified_reread_with_the_same_manifest_never_completes() {
    let quarantined = Quarantined::new("qi1-unverified").await;
    for (attempt, byte) in [(1, 0xe1_u8), (2, 0xe2)] {
        let round = quarantined
            .run_reader(Reader {
                template: quarantined.template.clone(),
                observation_id: None,
                manifest_digest: DIGEST_A,
                remote_observation_id: if byte == 0xe1 { "unverified-1" } else { "unverified-2" },
                legacy_auction_owner: None,
                session_binding_digest: Some([byte; 32]),
                invalid: false,
            })
            .await
            .expect("会话摘要不同的重读不以错误结束本轮");
        assert_eq!(round, QuarantineRecheckRound::Retried);
        assert_eq!(quarantined.quarantine().await, ("active".to_owned(), 1));
        assert_eq!(quarantined.observations().await.len(), 1);
        assert_eq!(quarantined.pending_recheck().await, ("queued".to_owned(), attempt, true));
        assert_eq!(quarantined.append_commands().await, 0);
        quarantined.make_recheck_due().await;
    }
    let error = quarantined
        .release(ReleaseKind::Return, 1, quarantined.observation_a, 0xe3)
        .await
        .expect_err("没有已完成的重检");
    assert_eq!(error, UNPROVEN);
    assert_eq!(quarantined.effects().await, (0, 0, 0, 0, 1));
}

/// 把隔离抬到版本 2（替身形状）、再排一条重检，随后由 Admin 解除（版本大于 1 不看待处理重检）。
/// 返回版本 2 的观察。
async fn release_with_a_pending_recheck(quarantined: &Quarantined) -> Uuid {
    let source_b = Uuid::new_v4();
    insert_observation(quarantined.pool(), source_b, DIGEST_B).await;
    let round = quarantined.recheck(Some(source_b), DIGEST_B, "reread-b", None).await;
    let QuarantineRecheckRound::Appended { quarantine_version: 2, observation_id } = round else {
        panic!("读到 B 应追加观察并升到版本 2：{round:?}");
    };
    quarantined.queue_admin_recheck(2).await;
    quarantined
        .release(ReleaseKind::Return, 2, observation_id, 0xf1)
        .await
        .expect("版本已前进的隔离可直接解除");
    assert_eq!(quarantined.quarantine().await, ("released".to_owned(), 3));
    assert_eq!(
        quarantined.recheck_states().await,
        [("done".to_owned(), 1), ("queued".to_owned(), 2)]
    );
    source_b
}

/// 不变量 5：隔离已解除而仍有待处理重检时，重读到未入账的内容（新的远端观察身份）由追加端口以
/// DispositionConflict 拒绝，重检收口为 cancelled，之后不再重领、不再重读。
/// 对照：重读到曾成功入账的同一远端身份时，命令账本先重放旧回执，重检以 done 收口；两种情形都
/// 不产生任何副作用。
#[tokio::test]
async fn postgres_quarantine_recheck_on_a_released_quarantine_is_cancelled() {
    let quarantined = Quarantined::new("qi1-released").await;
    release_with_a_pending_recheck(&quarantined).await;
    let effects = quarantined.effects().await;
    assert_eq!(effects, (1, 1, 0, 1, 1));
    let commands = quarantined.append_commands().await;

    let round = quarantined.recheck(None, DIGEST_B, "after-release", None).await;
    assert_eq!(round, QuarantineRecheckRound::Reconciled);
    assert_eq!(
        quarantined.recheck_states().await,
        [("done".to_owned(), 1), ("cancelled".to_owned(), 2)]
    );
    assert_eq!(quarantined.quarantine().await, ("released".to_owned(), 3));
    assert_eq!(quarantined.observations().await.len(), 2);
    assert_eq!(quarantined.append_commands().await, commands, "被拒的追加不留命令行");
    assert_eq!(quarantined.effects().await, effects);
    let round = quarantined.recheck(None, DIGEST_B, "after-release", None).await;
    assert_eq!(round, QuarantineRecheckRound::Idle, "收口后不再重领");

    // 对照：同一远端身份（已入账）重读已解除的隔离。
    let replayed = Quarantined::new("qi1-released-replay").await;
    let source_b = release_with_a_pending_recheck(&replayed).await;
    let effects = replayed.effects().await;
    let round = replayed.recheck(Some(source_b), DIGEST_B, "reread-b", None).await;
    assert!(matches!(round, QuarantineRecheckRound::Appended { quarantine_version: 2, .. }));
    assert_eq!(replayed.recheck_states().await, [("done".to_owned(), 1), ("done".to_owned(), 2)]);
    assert_eq!(replayed.quarantine().await, ("released".to_owned(), 3));
    assert_eq!(replayed.observations().await.len(), 2);
    assert_eq!(replayed.append_commands().await, 1);
    assert_eq!(replayed.effects().await, effects);
}

/// 重检工作行的租约身份：(状态, 令牌, 围栏)。
async fn recheck_lease(quarantined: &Quarantined) -> (String, Option<Uuid>, i64) {
    sqlx::query_as(
        "SELECT state, lease_token, fence FROM public.mail_quarantine_rechecks
         WHERE quarantine_id = $1",
    )
    .bind(quarantined.quarantine_id)
    .one(quarantined.pool(), "重检租约")
    .await
}

async fn claim_recheck(quarantined: &Quarantined, worker: &str) -> QuarantineRecheckClaim {
    let request = round_request(quarantined.pool()).await;
    QuarantineRecheckStore::claim_due(
        &quarantined.repository,
        worker.to_owned(),
        request.now,
        request.lease_until,
    )
    .await
    .expect("领取重检")
    .expect("有到期重检")
}

/// 重检工作仓储的包装：在退避释放之前让租约过期并由另一个领取接管，复刻“追加返回拒绝”与
/// “退避释放”之间的接管窗口。其余操作原样委托生产仓储。
struct TakeoverBeforeRetry {
    inner: DepositRepository,
    pool: PgPool,
    taken: std::sync::Mutex<Option<QuarantineRecheckClaim>>,
}

impl QuarantineRecheckStore for TakeoverBeforeRetry {
    fn claim_due(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> ConsignmentFuture<'_, Option<QuarantineRecheckClaim>> {
        QuarantineRecheckStore::claim_due(&self.inner, worker_id, now, lease_until)
    }

    fn check_current(&self, claim: &QuarantineRecheckClaim) -> ConsignmentFuture<'_, ()> {
        QuarantineRecheckStore::check_current(&self.inner, claim)
    }

    fn release_for_retry(
        &self,
        claim: &QuarantineRecheckClaim,
        reason: DispositionRetryReason,
        retry_at: Timestamp,
    ) -> ConsignmentFuture<'_, ()> {
        let claim = claim.clone();
        Box::pin(async move {
            sqlx::query(
                "UPDATE public.mail_quarantine_rechecks
                 SET lease_until = clock_timestamp() - interval '1 minute'
                 WHERE id = $1 AND state = 'leased'",
            )
            .bind(claim.work_id)
            .execute(&self.pool)
            .await
            .expect("让重检租约过期");
            let now: Timestamp = sqlx::query_scalar("SELECT clock_timestamp()")
                .fetch_one(&self.pool)
                .await
                .expect("数据库时刻");
            let taken = QuarantineRecheckStore::claim_due(
                &self.inner,
                "takeover-worker".to_owned(),
                now,
                now + auction_time::Duration::hours(1),
            )
            .await?
            .expect("接管过期租约");
            *self.taken.lock().expect("接管记录") = Some(taken);
            QuarantineRecheckStore::release_for_retry(&self.inner, &claim, reason, retry_at).await
        })
    }

    fn complete(
        &self,
        claim: &QuarantineRecheckClaim,
        receipt: &ObservationReceipt,
    ) -> ConsignmentFuture<'_, ()> {
        QuarantineRecheckStore::complete(&self.inner, claim, receipt)
    }

    fn reconcile(
        &self,
        claim: &QuarantineRecheckClaim,
        reason: DispositionReconcileReason,
    ) -> ConsignmentFuture<'_, ()> {
        QuarantineRecheckStore::reconcile(&self.inner, claim, reason)
    }
}

/// 不变量 5（并发）：退避释放以领取时的令牌与围栏作条件。租约过期被接管后，旧领取的退避释放得到
/// LeaseLost，工作仍归接管者——状态、令牌、围栏都不回退；接管者自己的释放成立。
/// 第二段经生产用例复刻释放竞争：接管落在“追加返回证据不一致”与“退避释放”之间时，本轮以
/// LeaseLost 结束，不把接管者的工作改回 queued。
#[tokio::test]
async fn postgres_quarantine_recheck_retry_loses_to_a_takeover() {
    let quarantined = Quarantined::new("qi1-retry-takeover").await;
    let first = claim_recheck(&quarantined, "worker-a").await;
    expire_recheck_lease(&quarantined).await;
    let second = claim_recheck(&quarantined, "worker-b").await;
    assert_eq!(second.work_id, first.work_id);
    assert_eq!(second.fence, first.fence + 1);
    let held = ("leased".to_owned(), Some(second.claim_token), 2);
    assert_eq!(recheck_lease(&quarantined).await, held);

    let retry_at = round_request(quarantined.pool()).await.now + auction_time::Duration::seconds(5);
    let error = QuarantineRecheckStore::release_for_retry(
        &quarantined.repository,
        &first,
        DispositionRetryReason::TemporaryUnavailable,
        retry_at,
    )
    .await
    .expect_err("旧领取的退避释放");
    assert_eq!(error, ConsignmentError::LeaseLost);
    assert_eq!(recheck_lease(&quarantined).await, held, "接管者的租约不受影响");

    // 正例：当前持有者的释放成立，工作回到 queued 并带到期时间。
    QuarantineRecheckStore::release_for_retry(
        &quarantined.repository,
        &second,
        DispositionRetryReason::TemporaryUnavailable,
        retry_at,
    )
    .await
    .expect("当前领取的退避释放");
    assert_eq!(quarantined.pending_recheck().await, ("queued".to_owned(), 2, true));
    assert_eq!(recheck_lease(&quarantined).await, ("queued".to_owned(), None, 2));

    // 经生产用例：读到不一致内容，追加被拒之后、退避释放之前被接管。
    quarantined.make_recheck_due().await;
    let repository = Arc::new(quarantined.repository.clone());
    let commands = Arc::new(DepositCommandService::from_repository(repository));
    let work = Arc::new(TakeoverBeforeRetry {
        inner: quarantined.repository.clone(),
        pool: quarantined.pool().clone(),
        taken: std::sync::Mutex::new(None),
    });
    let reader = Reader {
        template: quarantined.template.clone(),
        observation_id: None,
        manifest_digest: DIGEST_B,
        remote_observation_id: "content-b",
        legacy_auction_owner: None,
        session_binding_digest: None,
        invalid: false,
    };
    let error = QuarantineRecheckService::new(commands, work.clone(), Arc::new(reader))
        .run_once(round_request(quarantined.pool()).await)
        .await
        .expect_err("释放竞争中落败的一轮");
    assert_eq!(error, ConsignmentError::LeaseLost);
    let taken = work.taken.lock().expect("接管记录").clone().expect("已接管");
    assert_eq!(taken.fence, 4);
    assert_eq!(
        recheck_lease(&quarantined).await,
        ("leased".to_owned(), Some(taken.claim_token), 4),
        "工作仍归接管者，围栏不回退"
    );
    assert_eq!(quarantined.quarantine().await, ("active".to_owned(), 1));
    assert_eq!(quarantined.append_commands().await, 0);
}

/// 滞留清单（只读，不变量 9）：同一封隔离信依次走过各状态，核对两项隔离统计。
/// - retrying：有待处理重检且已被领取 7 次以上；
/// - rechecked_quarantine_still_active：与解除门同口径，只在“最近一次收口是 done 且没有待处理
///   重检”时计入；done 之后被取消的不计入，改列 quarantine_recheck_unconfirmed 的 cancelled。
#[tokio::test]
async fn postgres_consignment_stuck_exits_lists_unconfirmed_quarantine_rechecks() {
    let quarantined = Quarantined::new("qi1-stuck-exits").await;
    let retrying = (UNCONFIRMED, serde_json::json!({"recheck": "retrying"}), 1);
    let cancelled = (UNCONFIRMED, serde_json::json!({"recheck": "cancelled"}), 1);
    let releasable = || (STILL_ACTIVE, serde_json::json!({}), 1);
    assert!(
        DatabaseStore::consignment_stuck_exit_checks().any(|check| check == UNCONFIRMED),
        "统计项闭集含新代码"
    );

    // 刚隔离、系统重检排队中，以及只退避过一次：都不算滞留。
    assert_eq!(quarantined.quarantine_stuck_exits().await, []);
    let round = quarantined.recheck(None, DIGEST_B, "content-b", None).await;
    assert_eq!(round, QuarantineRecheckRound::Retried);
    assert_eq!(quarantined.quarantine_stuck_exits().await, []);

    // 领取次数到 7（退避已到上限）：列为 retrying；6 次不列。
    for (attempts, expected) in [(6, vec![]), (7, vec![retrying.clone()])] {
        sqlx::query(
            "UPDATE public.mail_quarantine_rechecks SET attempt_count = $2
             WHERE quarantine_id = $1 AND state = 'queued'",
        )
        .bind(quarantined.quarantine_id)
        .bind(attempts)
        .run(quarantined.pool(), "设置领取次数")
        .await;
        assert_eq!(quarantined.quarantine_stuck_exits().await, expected);
    }

    // 原信恢复一致、重检完成：现在可由 Admin 解除。
    quarantined.make_recheck_due().await;
    let round = quarantined.recheck(None, DIGEST_A, "content-a", None).await;
    assert!(matches!(round, QuarantineRecheckRound::Appended { quarantine_version: 1, .. }));
    assert_eq!(quarantined.quarantine_stuck_exits().await, [releasable()]);

    // 再排重检：有待处理重检时解除门拒绝，不再计入“可解除”。
    quarantined.queue_admin_recheck(1).await;
    assert_eq!(quarantined.quarantine_stuck_exits().await, []);

    // 这次重检被取消：done 之后 cancelled 的隔离只列为 cancelled。
    let round = quarantined.run_reader(invalid_reader(&quarantined)).await.expect("重检一轮");
    assert_eq!(round, QuarantineRecheckRound::Reconciled);
    assert_eq!(quarantined.quarantine_stuck_exits().await, [cancelled]);

    // 重新重检并完成后回到可解除；解除后两项都清零。
    quarantined.queue_admin_recheck(1).await;
    let round = quarantined.recheck(None, DIGEST_A, "content-a", None).await;
    assert!(matches!(round, QuarantineRecheckRound::Appended { quarantine_version: 1, .. }));
    assert_eq!(quarantined.quarantine_stuck_exits().await, [releasable()]);
    quarantined
        .release(ReleaseKind::Return, 1, quarantined.observation_a, 0xf2)
        .await
        .expect("解除");
    assert_eq!(quarantined.quarantine_stuck_exits().await, []);
}
