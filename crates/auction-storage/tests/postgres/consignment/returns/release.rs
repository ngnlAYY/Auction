//! 隔离解除为 `acquire_return`：与直接接管同一个写端、同一事务；来源读不出就继续隔离。

use std::sync::Arc;
use std::time::Instant;

use auction_application::consignment::{
    AcquireReceipt, AdminDepositQuery, ConsignmentError, ConsignmentFuture, DecideEnvelopeCommand,
    DepositActor, DepositBusinessRejection, DepositCommandService, DepositRead, EnvelopeStore,
    QuarantineState, ReceiptDisposition, RecheckQuarantineCommand, ReleaseQuarantineCommand,
    ReleaseReceipt,
};
use auction_application::core::RequestHash;
use auction_application::mail::{
    QuarantineRecheckClaim, QuarantineRecheckReadError, QuarantineRecheckReader,
    QuarantineRecheckRound, QuarantineRecheckService, QuarantineReobservation,
};
use auction_domain::CommandId;
use auction_domain::consignment::deposit::{
    EnvelopeCapabilities, EnvelopeDecision, EnvelopeObservation, LockedEnvelopeFacts,
    QuarantineReason, ReleaseKind, SenderIdentity,
};
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::deposit::envelopes::repository;
use super::super::deposit::owner_recheck::round_request;
use super::super::deposit::support::{SESSION, succeeds};
use super::super::funding::fixture::seed_refund_spent_as;
use super::super::ledger136::fixture::{PAY_DELIVERY, PAY_ROUND, PRICE, REFUND_ROUND};
use super::fixture::{
    MANIFEST, Rts, original_facts, quarantine_of, quarantined_rts_sql, seed_main_readiness,
    seed_original_sent, service,
};
use super::rt1_subject_digest::quarantined_rts_count;
use crate::support::TestDatabase;
use crate::support::fixtures::count;
use crate::support::query_ext::FetchExt;

fn release(rts: Rts, byte: u8) -> ReleaseQuarantineCommand {
    ReleaseQuarantineCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        actor: DepositActor::Admin("fake-admin".to_owned()),
        quarantine_id: quarantine_of(rts),
        expected_version: 2,
        observation_id: rts.observation(),
        proposed_kind: ReleaseKind::AcquireReturn,
        request_hash: RequestHash::new([byte; 32]),
        request_id: None,
        auto_binding: None,
        recheck: None,
    }
}

#[tokio::test]
async fn postgres_consignment_returns_quarantine_release_acquires_through_the_same_write_end() {
    let (database, owner, _store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    // 被隔离的退件与原件首派的 Sent 绑定同 MID（系统退件沿用原信 MID），装备腿。
    let (good, unknown) = (Rts { n: 5 }, Rts { n: 6 });
    seed_original_sent(pool, good).await;
    succeeds(pool, &quarantined_rts_sql(good, PAY_ROUND)).await;
    succeeds(pool, &quarantined_rts_sql(unknown, &Uuid::from_u128(9).to_string())).await;
    let repository = repository(&database).await;

    // 反例：RTS 正文的派发引用指不到任何持久的轮，来源不明，继续隔离，零接管行、零解除行。
    let error = repository.release_quarantine(release(unknown, 31)).await.expect_err("不得放行");
    assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(count(pool, "SELECT count(*) FROM public.consignment_return_intakes").await, 0);
    assert_eq!(count(pool, "SELECT count(*) FROM public.mail_quarantine_releases").await, 0);

    // 正例：引用指认原轮时，解除、终局、intake 与唯一 Take 工作同事务提交。
    let receipt = repository.release_quarantine(release(good, 32)).await.expect("解除并接管");
    assert_eq!(receipt.decision_kind, ReleaseKind::AcquireReturn);
    let intake = receipt.return_intake_id.expect("回执带 intake");
    let (work, round): (Uuid, i32) = sqlx::query_as(
        "SELECT take_work_id, original_round FROM public.consignment_return_intakes WHERE id = $1",
    )
    .bind(intake)
    .one(pool, "读取 intake")
    .await;
    assert_eq!(
        (receipt.take_work_id, receipt.original_round),
        (Some(work), u32::try_from(round).ok())
    );
    assert_eq!(count(pool, "SELECT count(*) FROM public.consignment_return_intakes").await, 1);
    assert_eq!(
        count(
            pool,
            "SELECT count(*) FROM public.mail_quarantine_releases WHERE kind = 'acquire_return'"
        )
        .await,
        1
    );
    assert_eq!(
        count(pool, "SELECT count(*) FROM public.mail_quarantines WHERE state = 'released'").await,
        1
    );

    // 解除为接管之后隔离详情仍可读（Admin 详情页是唯一入口）：最终决定带回与解除回执相同的接管四项，
    // 原观察照常列出，不带旧拍卖归属与案件、恢复引用。
    let detail = repository
        .quarantine(AdminDepositQuery {
            quarantine_id: quarantine_of(good),
            cursor: None,
            limit: 10,
        })
        .await
        .expect("读取已解除为接管的隔离详情")
        .expect("隔离存在");
    assert_eq!(detail.state, QuarantineState::Released);
    assert!(detail.allowed_actions.is_empty());
    assert!(detail.observations.iter().any(|seen| seen.observation_id == good.observation()));
    let decision = detail.final_decision.expect("最终决定");
    assert_eq!(
        (decision.kind, decision.release_id, decision.decision_id),
        (ReleaseKind::AcquireReturn, receipt.release_id, receipt.decision_id)
    );
    assert_eq!(
        (
            decision.return_intake_id,
            decision.original_round,
            decision.take_work_id,
            decision.take_delivery_id
        ),
        (Some(intake), receipt.original_round, Some(work), receipt.take_delivery_id)
    );
    assert!(receipt.take_delivery_id.is_some());
    assert_eq!(
        (decision.owner, decision.obligation_id, decision.return_mail_id, decision.recovery_id),
        (None, None, None, None)
    );
}

/// 现金腿的退件解除不了隔离：来源、同 MID 与逐项证明都成立，清单期望要求装备非空，仍只隔离。
#[tokio::test]
async fn postgres_consignment_returns_quarantine_release_keeps_a_cash_leg_quarantined() {
    let (database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_refund_spent_as(pool, &store, &rts.mid()).await;
    succeeds(pool, &quarantined_rts_sql(rts, REFUND_ROUND)).await;
    let repository = repository(&database).await;

    let error = repository.release_quarantine(release(rts, 33)).await.expect_err("现金腿不放行");
    assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(count(pool, "SELECT count(*) FROM public.consignment_return_intakes").await, 0);
    assert_eq!(count(pool, "SELECT count(*) FROM public.mail_quarantine_releases").await, 0);
    assert_eq!(
        count(pool, "SELECT count(*) FROM public.mail_quarantines WHERE state = 'active'").await,
        1
    );
}

/// 隔离状态快照：(active 隔离数, 接管行数, 解除行数)。
async fn still_quarantined(pool: &PgPool) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.mail_quarantines WHERE state = 'active'),
                (SELECT count(*) FROM public.consignment_return_intakes),
                (SELECT count(*) FROM public.mail_quarantine_releases)",
    )
    .one(pool, "读取隔离状态")
    .await
}

/// Admin 解除入口的逐项反例（唯一的生产接管入口）：六项来源证明与退回清单期望任一项不成立，
/// 解除都返回“证据未证明”，隔离保持 active、零接管行、零解除行（不变量 4、6）。
#[tokio::test]
async fn postgres_consignment_returns_quarantine_release_refuses_each_missing_proof() {
    let session_name =
        format!("(SELECT player_name FROM public.mail_evidence_sessions WHERE id = '{SESSION}')");
    let other_round = Uuid::from_u128(0x0f3c_2a9e_1f0d_4c6b_9a7e_3d2f_1e0c_9b8a).to_string();
    let cod_is_price = format!("true, true, 0, {PRICE},");
    // (名称, 派发引用, 观察行里被替换的片段, 替换成)
    let broken: [(&str, &str, &str, &str); 10] = [
        // 存储写端的 trusted_rts：观察不是系统退件时不接管（其余来源证明与清单期望全部成立）。
        ("观察不是系统退件", PAY_ROUND, "'system_rts', true", "'system_rts', false"),
        ("派发引用指向别的轮", other_round.as_str(), "", ""),
        (
            "退回方不是冻结收件人",
            PAY_ROUND,
            "'returned_from', src.returned_from",
            "'returned_from', 'SomeoneElse'",
        ),
        (
            "原正文摘要不符",
            PAY_ROUND,
            "'body_digest', src.body_digest",
            "'body_digest', repeat('ab', 32)",
        ),
        ("主题摘要不符", PAY_ROUND, "COALESCE(src.subject_digest, ", "COALESCE(NULL, "),
        ("收件人不是会话角色", PAY_ROUND, session_name.as_str(), "'OtherBot'"),
        ("观察不可领取", PAY_ROUND, "true, true, 0, 0,", "true, false, 0, 0,"),
        ("COD 等于成交价", PAY_ROUND, "true, true, 0, 0,", cod_is_price.as_str()),
        ("Credits 与原发送不等", PAY_ROUND, "true, true, 0, 0,", "true, true, 7, 0,"),
        ("没带回装备", PAY_ROUND, "src.equipment_ids", "'[]'::jsonb"),
    ];
    for (index, (case, reference, from, to)) in broken.into_iter().enumerate() {
        let (database, owner, _store) = TestDatabase::owner_runtime().await;
        let pool = owner.postgres_pool();
        let rts = Rts { n: 5 };
        seed_original_sent(pool, rts).await;
        let plain = quarantined_rts_sql(rts, reference);
        let sql = if from.is_empty() { plain.clone() } else { plain.replace(from, to) };
        assert!(from.is_empty() || sql != plain, "{case}：夹具形状变了");
        succeeds(pool, &sql).await;
        let repository = repository(&database).await;

        let byte = 0x60 + u8::try_from(index).expect("用例序号");
        let error =
            repository.release_quarantine(release(rts, byte)).await.expect_err("证明不成立不放行");
        assert_eq!(
            error,
            ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven),
            "{case}"
        );
        assert_eq!(still_quarantined(pool).await, (1, 0, 0), "{case}：隔离保持、零接管");
    }
}

/// 观察带旧拍卖 owner 而没有可核对的旧入站证据（义务、主题与既有入站行都缺）时，解除在分类之前就
/// 失败关闭（能力不可用），到不了来源分类与存储写端的 trusted_rts——后者的旧 owner 半边由
/// rt2 生产形态的直接接管表守住。隔离保持、零接管行、零解除行，也没有 Take 工作。
#[tokio::test]
async fn postgres_consignment_returns_quarantine_release_refuses_a_legacy_auction_owner_rts() {
    let (database, owner, _store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    let plain = quarantined_rts_sql(rts, PAY_ROUND);
    let legacy =
        plain.replace("'legacy_auction_owner', NULL", "'legacy_auction_owner', 'buyer_refund'");
    assert_ne!(legacy, plain, "夹具形状变了");
    succeeds(pool, &legacy).await;
    let repository = repository(&database).await;

    let error =
        repository.release_quarantine(release(rts, 37)).await.expect_err("旧拍卖来源不接管");
    assert_eq!(error, ConsignmentError::Unavailable);
    assert_eq!(still_quarantined(pool).await, (1, 0, 0));
    assert_eq!(terminal_counts(pool, rts).await, (0, 0, 0), "零终局、零接管、零 Take 工作");
}

/// 系统退件不得解除为“退回”（不变量 4、6）：即使观察可退回、所在世界退回能力就绪，也按证据未证明
/// 拒绝——隔离保持 active，没有解除行、终局处置与 Return 工作；随后同一封仍可解除为接管。
/// 放行会让终局槽被 return 占用：远端对系统退件的 Return 恒不可用，之后既不能接管，退款各出口也
/// 因没有接管记录被拒。
#[tokio::test]
async fn postgres_consignment_returns_system_rts_cannot_be_released_as_return() {
    let (database, owner, _store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    // 夹具观察 returnable = true；世界就绪行的 return_ready 为真（退回能力不是拒绝的原因）。
    succeeds(pool, &quarantined_rts_sql(rts, PAY_ROUND)).await;
    seed_main_readiness(pool).await;
    let (returnable, return_ready): (Option<bool>, bool) = sqlx::query_as(
        "SELECT o.returnable, r.return_ready AND r.valid_until > clock_timestamp()
         FROM public.mail_envelope_observations AS o
         JOIN public.consignment_mail_readiness AS r ON r.world_id = o.world_id
         WHERE o.id = $1",
    )
    .bind(rts.observation())
    .one(pool, "退回前提")
    .await;
    assert_eq!((returnable, return_ready), (Some(true), true));
    let repository = repository(&database).await;
    assert_eq!(quarantined_rts_count(pool).await, 1, "清点 C 按隔离计数，不按观察行");

    let mut as_return = release(rts, 38);
    as_return.proposed_kind = ReleaseKind::Return;
    let error = repository.release_quarantine(as_return).await.expect_err("系统退件不得退回");
    assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(still_quarantined(pool).await, (1, 0, 0));
    assert_eq!(terminal_counts(pool, rts).await, (0, 0, 0), "零终局、零接管、零处置工作");

    let mut as_accept = release(rts, 39);
    as_accept.proposed_kind = ReleaseKind::Accept;
    // 接受另有更早的拒绝（卖家映射、历史与预约都对不上），这里只钉住“被业务拒绝、零写入”。
    let error = repository.release_quarantine(as_accept).await.expect_err("系统退件不得接受");
    assert!(matches!(error, ConsignmentError::Deposit(_)), "{error:?}");
    assert_eq!(still_quarantined(pool).await, (1, 0, 0));
    assert_eq!(terminal_counts(pool, rts).await, (0, 0, 0));

    // 隔离没有被误占：同一封随后照常解除为接管。
    let receipt = repository.release_quarantine(release(rts, 40)).await.expect("解除并接管");
    assert_eq!(receipt.decision_kind, ReleaseKind::AcquireReturn);
    assert_eq!(terminal_counts(pool, rts).await, (1, 1, 1));
    assert_eq!(quarantined_rts_count(pool).await, 0, "已解除的隔离不计入清点 C");
    let action: String =
        sqlx::query_scalar("SELECT action FROM public.mail_disposition_work WHERE id = $1")
            .bind(receipt.take_work_id.expect("Take 工作"))
            .one(pool, "工作动作")
            .await;
    assert_eq!(action, "take", "唯一的处置工作是接管的 Take");
}

/// 同一轮投递在该世界不是恰一条 Sent 绑定时指认不出“被退回的是哪一封”：多一条绑定（另一个 fence、
/// 另一个 MID）之后，内容逐项成立的退件也只隔离。零条绑定的反例见上面的“来源不明”。
#[tokio::test]
async fn postgres_consignment_returns_quarantine_release_refuses_an_ambiguous_sent_binding() {
    let (database, owner, _store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    succeeds(pool, &quarantined_rts_sql(rts, PAY_ROUND)).await;
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.delivery_send_attempts
                (delivery_id, fencing_version, command_id, request_digest, world_id, sending_at,
                 expectation)
             SELECT delivery_id, 2, gen_random_uuid(), request_digest, world_id, sending_at,
                    expectation
             FROM public.delivery_send_attempts
             WHERE delivery_id = '{PAY_DELIVERY}' AND fencing_version = 1;
             INSERT INTO public.delivery_sent_bindings
                (world_id, external_mail_id, delivery_id, fencing_version,
                 expectation_fencing_version)
             VALUES ('main', '699', '{PAY_DELIVERY}', 2, 2);"
        ),
    )
    .await;
    let repository = repository(&database).await;

    let error = repository.release_quarantine(release(rts, 36)).await.expect_err("绑定不唯一");
    assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(still_quarantined(pool).await, (1, 0, 0));
}

/// 重检重读器替身：按给定观察回报一次重读。
struct Reread {
    observation: EnvelopeObservation,
    /// 为真时观察 ID 取被重检的那条（内容不变的重读）；为假时保留给定的新 ID。
    same: bool,
}

impl QuarantineRecheckReader for Reread {
    fn reread(
        &self,
        claim: &QuarantineRecheckClaim,
        _deadline: Instant,
    ) -> ConsignmentFuture<'_, Result<QuarantineReobservation, QuarantineRecheckReadError>> {
        let mut observation = self.observation.clone();
        if self.same {
            observation.observation_id = claim.previous_observation_id;
        }
        Box::pin(async move {
            Ok(Ok(QuarantineReobservation {
                remote_observation_id: "reread".to_owned(),
                observed_at: Timestamp::now(),
                observation,
                evidence_ref: None,
                attachments: Default::default(),
            }))
        })
    }
}

async fn observation_rows(pool: &PgPool, rts: Rts) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.mail_envelope_observations WHERE external_mid = $1",
    )
    .bind(rts.mid())
    .one(pool, "观察行数")
    .await
}

/// 现状（没有出口的情形）：隔离内的观察没证明“可领取”（首次观察读到的页面不可领取）时，Admin
/// 解除被拒。之后页面变好也没用——内容变好的重读与已存观察的清单摘要不同，被重检拒绝、不追加
/// 观察；内容不变的重读只确认原观察。决定能否接管的始终是首判那一次观察，解除仍被拒，隔离保持
/// active、零接管行。放宽观察追加口径才会让这条用例失败。
#[tokio::test]
async fn postgres_consignment_returns_quarantine_release_has_no_exit_for_an_unproven_observation() {
    let (database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    let plain = quarantined_rts_sql(rts, PAY_ROUND);
    let untakeable = plain.replace("true, true, 0, 0,", "true, false, 0, 0,");
    assert_ne!(untakeable, plain, "夹具形状变了");
    succeeds(pool, &untakeable).await;
    let repository = Arc::new(repository(&database).await);

    let error =
        repository.release_quarantine(release(rts, 34)).await.expect_err("证明不成立不放行");
    assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(still_quarantined(pool).await, (1, 0, 0));

    // 页面恢复后的重读：同一封信、现在可领取，清单摘要随之不同。
    let stored = store
        .test_stored_envelope_observation(&rts.key(), rts.observation())
        .await
        .expect("读取观察")
        .expect("观察存在");
    assert_eq!(stored.takeable, Some(false));
    let improved = EnvelopeObservation {
        observation_id: Uuid::new_v4(),
        manifest_digest: [0x9a; 32],
        takeable: Some(true),
        ..stored.clone()
    };
    let commands = Arc::new(DepositCommandService::new(
        repository.clone(),
        repository.clone(),
        repository.clone(),
        repository.clone(),
        repository.clone(),
    ));
    let recheck = |observation: EnvelopeObservation, same: bool| {
        QuarantineRecheckService::new(
            commands.clone(),
            repository.clone(),
            Arc::new(Reread { observation, same }),
        )
    };
    let queue = |byte: u8| {
        repository.recheck_quarantine(RecheckQuarantineCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            admin_actor: "fake-admin".to_owned(),
            quarantine_id: quarantine_of(rts),
            expected_version: 2,
            request_hash: RequestHash::new([byte; 32]),
            request_id: None,
        })
    };
    let rows = observation_rows(pool, rts).await;
    queue(0x5b).await.expect("排 Admin 重检");
    let refused =
        recheck(improved, false).run_once(round_request(pool).await).await.expect("重检一轮");
    assert_eq!(refused, QuarantineRecheckRound::Retried, "内容变好的重读不被采信，只持久退避");
    assert_eq!(observation_rows(pool, rts).await, rows, "不追加观察");
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM public.mail_quarantines WHERE id = $1")
            .bind(quarantine_of(rts))
            .one(pool, "隔离版本")
            .await;
    assert_eq!(version, 2, "隔离版本不前进");

    let error =
        repository.release_quarantine(release(rts, 35)).await.expect_err("重读被拒之后仍不放行");
    assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(still_quarantined(pool).await, (1, 0, 0));
    let takeable: Option<bool> =
        sqlx::query_scalar("SELECT takeable FROM public.mail_envelope_observations WHERE id = $1")
            .bind(rts.observation())
            .one(pool, "原观察")
            .await;
    assert_eq!(takeable, Some(false), "原观察不被改写");
}

/// 隔离时的 RTS 观察事实；首回执重放只按命令账本命中，事实仅需自洽。
fn rts_observation(rts: Rts) -> EnvelopeObservation {
    EnvelopeObservation {
        observation_id: rts.observation(),
        session_binding_digest: [0x33; 32],
        manifest_digest: MANIFEST,
        parser_version: "fake-rts-parser".to_owned(),
        subject_is_consign: true,
        sender_identity: SenderIdentity::Verified,
        list_detail_consistent: true,
        asset_count: Some(0),
        duplicate_raw_eid: false,
        canonical_alias_ambiguous: false,
        unknown_attachment: false,
        credits: Some(0),
        cod: Some(0),
        returnable: true,
        takeable: Some(true),
        system_rts: true,
        legacy_auction_owner: None,
        body_codes: None,
        items: Vec::new(),
    }
}

/// 旧拍卖案件与预约消费侧的快照：旧案件证据 / 案件行数、预约总数与非 active 预约数（消费 / 退役）、寄存件行数。
/// 夹具的购买前置会自带一条预约，故按前后快照相等断言“零消费”，不写绝对零。
async fn old_owner_snapshot(pool: &PgPool) -> (i64, i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.settlement_return_evidence),
                (SELECT count(*) FROM public.settlement_return_cases),
                (SELECT count(*) FROM public.consignment_deposit_reservations),
                (SELECT count(*) FROM public.consignment_deposit_reservations
                 WHERE state <> 'active'),
                (SELECT count(*) FROM public.consignment_deposit_items)",
    )
    .one(pool, "读取旧 owner 快照")
    .await
}

/// 自动复判：系统 actor 的解除命令，命令 ID 取 UUIDv5（账本约束）。
fn automatic_release(rts: Rts, byte: u8) -> ReleaseQuarantineCommand {
    let mut command = release(rts, byte);
    command.command_id =
        CommandId::from_uuid(Uuid::new_v5(&Uuid::NAMESPACE_URL, b"pit2-b8-automatic-release"));
    command.actor = DepositActor::System;
    command
}

/// 对序列化冲突 / 死锁（应用层归为 Unavailable）有界重试，与生产的有界重试同形；其余错误原样返回。
async fn release_retry(
    repository: &auction_storage::DepositRepository,
    command: ReleaseQuarantineCommand,
) -> Result<ReleaseReceipt, ConsignmentError> {
    let mut last = ConsignmentError::Unavailable;
    for _ in 0..4 {
        match repository.release_quarantine(command.clone()).await {
            Err(ConsignmentError::Unavailable) => {
                last = ConsignmentError::Unavailable;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => return other,
        }
    }
    Err(last)
}

async fn acquire_retry(
    store: &Arc<auction_storage::DatabaseStore>,
    rts: Rts,
) -> Result<AcquireReceipt, ConsignmentError> {
    let service = service(store);
    let mut last = ConsignmentError::Unavailable;
    for _ in 0..4 {
        match service.acquire(original_facts(rts)).await {
            Err(ConsignmentError::Unavailable) => {
                last = ConsignmentError::Unavailable;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => return other,
        }
    }
    Err(last)
}

/// 同 K 的终局、intake、Take 工作与接管命令计数：(终局, intake, 工作)。
async fn terminal_counts(pool: &PgPool, rts: Rts) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.mail_final_dispositions
                 WHERE bot_uid = '12345' AND world_id = 'main' AND external_mid = $1),
                (SELECT count(*) FROM public.consignment_return_intakes
                 WHERE bot_uid = '12345' AND world_id = 'main' AND external_mid = $1),
                (SELECT count(*) FROM public.mail_disposition_work
                 WHERE bot_uid = '12345' AND world_id = 'main' AND external_mid = $1)",
    )
    .bind(rts.mid())
    .one(pool, "读取终局计数")
    .await
}

/// 保护不变量 2、3：同一原信键 K 只有一个终局。Admin 解除、自动复判与直接接管三方并发，
/// 恰一个终局、一个 intake、一个 Take 工作；胜者之外要么幂等回到同一结果、要么以冲突失败，不产生第二个终局。
/// 寄售退款原轮不进旧拍卖案件，也不消费预约。
#[tokio::test]
async fn postgres_consignment_returns_release_auto_and_direct_acquire_race_has_one_terminal() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    succeeds(pool, &quarantined_rts_sql(rts, PAY_ROUND)).await;
    let repository = repository(&database).await;
    let old_owner_before = old_owner_snapshot(pool).await;
    assert_eq!(&old_owner_before.0, &0);
    assert_eq!(&old_owner_before.1, &0);

    let (admin, automatic, direct) = tokio::join!(
        release_retry(&repository, release(rts, 41)),
        release_retry(&repository, automatic_release(rts, 42)),
        acquire_retry(&store, rts),
    );

    // 至少有一方成功；失败方只能是处置冲突 / 证据不成立这类业务拒绝，不能是未归类的失败。
    for result in [admin.as_ref().err(), automatic.as_ref().err(), direct.as_ref().err()]
        .into_iter()
        .flatten()
    {
        assert!(
            matches!(
                result,
                ConsignmentError::Deposit(
                    DepositBusinessRejection::DispositionConflict
                        | DepositBusinessRejection::EvidenceUnproven
                )
            ),
            "败者必须是业务冲突：{result:?}"
        );
    }
    assert!(admin.is_ok() || automatic.is_ok() || direct.is_ok(), "三方不得全部失败");

    // 恰一个终局、一个 intake、一个 Take 工作。
    assert_eq!(terminal_counts(pool, rts).await, (1, 1, 1));
    let (intake, work, decision): (Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT id, take_work_id, decision_id FROM public.consignment_return_intakes",
    )
    .one(pool, "读取 intake")
    .await;
    // 所有成功方指向同一个终局；解除回执的 intake 字段另见 loser 回执用例。
    for receipt in [admin, automatic].into_iter().flatten() {
        assert_eq!(receipt.decision_id, decision);
    }
    if let Ok(receipt) = direct {
        assert_eq!(
            (receipt.intake_id, receipt.work_id, receipt.decision_id),
            (intake, work, decision)
        );
    }
    assert!(
        count(pool, "SELECT count(*) FROM public.mail_quarantine_releases").await <= 1,
        "同一隔离至多一条解除行"
    );
    assert_eq!(old_owner_snapshot(pool).await, old_owner_before);

    // 反例：竞争结束后换一个新命令再解除，不得产生第二个终局、intake 或工作。
    drop(repository.release_quarantine(release(rts, 43)).await);
    assert_eq!(terminal_counts(pool, rts).await, (1, 1, 1));
    assert_eq!(old_owner_snapshot(pool).await, old_owner_before);
}

/// 保护不变量 1：解除重放（同命令 ID 同请求）原样返回同一 intake / Take 工作，零新增行；
/// 首次隔离回执重放仍是隔离，不因后续的解除而变成接管。
#[tokio::test]
async fn postgres_consignment_returns_release_replay_keeps_same_intake_and_first_receipt_stays_quarantined()
 {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    succeeds(pool, &quarantined_rts_sql(rts, PAY_ROUND)).await;
    let repository = repository(&database).await;
    let old_owner_before = old_owner_snapshot(pool).await;

    let command = release(rts, 44);
    let first = repository.release_quarantine(command.clone()).await.expect("解除并接管");
    let (intake, work) =
        (first.return_intake_id.expect("intake"), first.take_work_id.expect("工作"));
    let ledger = "SELECT count(*) FROM public.consignment_commands";
    let commands_before = count(pool, ledger).await;

    // 正例：同命令同请求重放，回执逐字段相同，账本与终局零新增。
    let replay = repository.release_quarantine(command.clone()).await.expect("重放");
    assert_eq!(replay, first);
    assert_eq!((replay.return_intake_id, replay.take_work_id), (Some(intake), Some(work)));
    assert_eq!(count(pool, ledger).await, commands_before);
    assert_eq!(terminal_counts(pool, rts).await, (1, 1, 1));

    // 反例：同命令 ID 异请求（摘要不同）是冲突，不得返回原回执、不改写既有接管。
    let mut changed = command;
    changed.request_hash = RequestHash::new([45; 32]);
    let conflict = repository.release_quarantine(changed).await.expect_err("异请求必须冲突");
    assert_eq!(conflict, ConsignmentError::CommandIdConflict);
    assert_eq!(terminal_counts(pool, rts).await, (1, 1, 1));

    // 首回执重放：隔离时提交的首次决定命令（夹具账本里的 c7c0… / 摘要 e5）重放，仍是隔离且带原引用。
    let quarantine = DecideEnvelopeCommand {
        command_id: CommandId::from_uuid(Uuid::from_u128(
            0xc7c0_0000_0000_5000_8000_0000_0000_0000 + u128::from(rts.n),
        )),
        request_hash: RequestHash::new([0xe5; 32]),
        mail_key: rts.key(),
        facts: LockedEnvelopeFacts {
            mail_key: Some(rts.key()),
            observation: rts_observation(rts),
            reservations: Vec::new(),
            envelope_seller_user_id: None,
            capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready: true },
            read_failure: false,
            already_decided: false,
            now: Timestamp::UNIX_EPOCH,
            equipment_evidence: auction_domain::consignment::deposit::EquipmentEvidence::Read,
        },
        decision: EnvelopeDecision::Quarantine(QuarantineReason::DuplicateRawEid),
    };
    let first_receipt: Result<_, ConsignmentError> =
        EnvelopeStore::decide_envelope(&repository, quarantine).await;
    let first_receipt = first_receipt.expect("首回执重放");
    assert_eq!(first_receipt.disposition, ReceiptDisposition::Quarantined);
    assert_eq!(first_receipt.quarantine.map(|q| q.quarantine_id), Some(quarantine_of(rts)));
    assert!(first_receipt.return_intake.is_none());
    assert_eq!(terminal_counts(pool, rts).await, (1, 1, 1));
    assert_eq!(old_owner_snapshot(pool).await, old_owner_before);
}

/// 保护不变量 1、6：同一隔离已被某命令解除为接管后，另一个命令提议同种结果得到的回执
/// 必须带同一个 intake / 轮 / Take 工作 / 投递（回执形状由应用层 `validate_shape` 校验，缺字段会被判不可用）。
/// 复现：已知生产缺陷，见报告（`release_receipt_from_existing` 不回填 intake 字段）。
#[tokio::test]
async fn postgres_consignment_returns_release_second_command_receipt_carries_same_intake() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    succeeds(pool, &quarantined_rts_sql(rts, PAY_ROUND)).await;
    let repository = repository(&database).await;

    let first = repository.release_quarantine(release(rts, 46)).await.expect("首个解除");
    let second = repository.release_quarantine(release(rts, 47)).await.expect("同结果的第二命令");
    assert_eq!(second.release_id, first.release_id);
    assert_eq!(second.validate_shape(), Ok(()), "第二命令的回执必须是合法的接管回执");
    assert_eq!(
        (second.return_intake_id, second.take_work_id, second.take_delivery_id),
        (first.return_intake_id, first.take_work_id, first.take_delivery_id)
    );
    assert_eq!(terminal_counts(pool, rts).await, (1, 1, 1));
}
