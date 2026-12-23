//! RT2：按线上真实退件形状核对接管门（同 MID 正向证明、逐项来源证明与退回清单期望）。
//!
//! 线上事实（docs/guide/mail-flows.md“收件轮询”“结算退件”）：系统退件沿用原邮件的 MID，COD 为 0。
//! 装备腿在这个形状下被接管并建一份冻结 COD 为 0 的 Take 工作；任何一项证明不成立、MID 不同、
//! 清单不符或现金腿都只隔离，零 intake、零 Take 工作（不变量 4、6）。库层由
//! `c6_intake_mail_same_ck` 兜底。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, DepositActor, DepositBusinessRejection, EnvelopeStore,
    ReleaseQuarantineCommand,
};
use auction_application::core::RequestHash;
use auction_domain::CommandId;
use auction_domain::consignment::deposit::ReleaseKind;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::super::contracts::fixture::{OBLIGATION_2, OBLIGATION_3};
use super::super::super::deposit::envelopes::repository;
use super::super::super::deposit::support::{SESSION, fails, succeeds};
use super::super::super::ledger136::fixture::{
    Intake, PAY_ROUND, PRICE, REFUND_MID, refund_dispatch_sql, seed_purchased,
};
use super::super::fixture::{
    Rts, original_facts, payout_facts, production_service, quarantine_of, quarantined_rts_sql,
    seed_original_rts, seed_original_sent, seed_payout_rts, seed_refund_rts,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

async fn intake_and_work(pool: &PgPool) -> (i64, i64) {
    let intake: i64 = sqlx::query_scalar("SELECT count(*) FROM public.consignment_return_intakes")
        .one(pool, "读取 intake 数")
        .await;
    // 只数接管终局名下的工作：夹具里寄件原信自己的 Take 工作不算。
    let work: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.mail_disposition_work AS w
         JOIN public.mail_final_dispositions AS f ON f.id = w.decision_id
         WHERE f.kind = 'acquire_return'",
    )
    .one(pool, "读取工作数")
    .await;
    (intake, work)
}

fn rejection(error: &ConsignmentError) -> Option<DepositBusinessRejection> {
    match error {
        ConsignmentError::Deposit(rejection) => Some(*rejection),
        _ => None,
    }
}

/// 正例：同 MID、六项来源证明成立、装备集合相等、COD 为 0 的装备腿退件被接管。
#[tokio::test]
async fn postgres_rt2_same_mid_equipment_rts_is_acquired_with_a_zero_cod_take() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    let rts = Rts { n: 1 };
    seed_original_rts(pool, rts).await;

    production_service(&store).acquire(original_facts(rts)).await.expect("真实形状被接管");
    assert_eq!(intake_and_work(pool).await, (1, 1));
    let (external_mid, sent_mid): (String, String) =
        sqlx::query_as("SELECT external_mid, sent_mid FROM public.consignment_return_intakes")
            .one(pool, "读取接管行")
            .await;
    assert_eq!(
        (external_mid.as_str(), sent_mid.as_str()),
        (rts.mid().as_str(), rts.mid().as_str())
    );
    // Take 工作冻结的 COD 是 0：领取带 COD 的信会由 Bot 付款，这里从接管起就排除。
    let (origin_kind, cod, attachments): (String, i64, i64) = sqlx::query_as(
        "SELECT d.origin_kind, (d.payload -> 'expected_manifest' ->> 'cod')::bigint,
                jsonb_array_length(d.payload -> 'expected_manifest' -> 'attachments')::bigint
         FROM public.mail_disposition_work AS w
         JOIN public.deliveries AS d ON d.id = w.delivery_id
         JOIN public.mail_final_dispositions AS f ON f.id = w.decision_id
         WHERE f.kind = 'acquire_return'",
    )
    .one(pool, "读取 Take 投递")
    .await;
    assert_eq!((origin_kind.as_str(), cod, attachments), ("consignment_disposition", 0, 1));
}

/// 保护不变量 1、2：同一 K 的接管并发提交（同一份持久事实、同一条派生命令）恰落一条接管行、
/// 一份 Take 工作与一个终局；各方要么拿到同一回执，要么以冲突或暂不可用失败，不产生第二条。
#[tokio::test]
async fn postgres_rt2_concurrent_acquires_of_one_mail_key_leave_one_intake() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    let rts = Rts { n: 1 };
    seed_original_rts(pool, rts).await;

    let attempt = || async {
        let service = production_service(&store);
        for _ in 0..6 {
            match service.acquire(original_facts(rts)).await {
                Err(ConsignmentError::Unavailable) => {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                other => return other,
            }
        }
        Err(ConsignmentError::Unavailable)
    };
    let results = tokio::join!(attempt(), attempt(), attempt(), attempt());
    let results = [results.0, results.1, results.2, results.3];

    assert_eq!(intake_and_work(pool).await, (1, 1));
    let finals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.mail_final_dispositions WHERE external_mid = $1",
    )
    .bind(rts.mid())
    .one(pool, "终局数")
    .await;
    assert_eq!(finals, 1);
    let (intake, work): (uuid::Uuid, uuid::Uuid) =
        sqlx::query_as("SELECT id, take_work_id FROM public.consignment_return_intakes")
            .one(pool, "读取接管行")
            .await;
    let mut first_writers = 0;
    for result in results {
        match result {
            Ok(receipt) => {
                assert_eq!((receipt.intake_id, receipt.work_id), (intake, work));
                first_writers += usize::from(!receipt.replayed);
            }
            Err(error) => assert!(
                matches!(
                    rejection(&error),
                    Some(
                        DepositBusinessRejection::DispositionConflict
                            | DepositBusinessRejection::EvidenceUnproven
                    )
                ) || error == ConsignmentError::Unavailable,
                "败者只能是业务冲突或暂不可用：{error:?}"
            ),
        }
    }
    assert_eq!(first_writers, 1, "恰一方是首次写入，其余是重放");
}

/// 六项来源证明与清单期望逐项缺一：每一项单独不成立都只隔离，零行。
#[tokio::test]
async fn postgres_rt2_each_missing_proof_or_manifest_mismatch_only_quarantines() {
    let session_name =
        format!("(SELECT player_name FROM public.mail_evidence_sessions WHERE id = '{SESSION}')");
    let broken: [(&str, &str, &str, i64, i64); 11] = [
        // 存储写端的 trusted_rts 两项：发件人不是系统账号、观察被识别为旧拍卖 owner 的退件。
        ("观察不是系统退件", "'system_rts', true", "'system_rts', false", 0, 0),
        (
            "观察属于旧拍卖 owner",
            "'legacy_auction_owner', NULL",
            "'legacy_auction_owner', 'buyer_refund'",
            0,
            0,
        ),
        (
            "派发引用指向别的轮",
            "'dispatch_reference', src.reference",
            "'dispatch_reference', '0f3c2a9e-1f0d-4c6b-9a7e-3d2f1e0c9b8a'",
            0,
            0,
        ),
        ("派发引用缺失", "'dispatch_reference', src.reference", "'dispatch_reference', NULL", 0, 0),
        (
            "退回方不是冻结收件人",
            "'returned_from', src.returned_from",
            "'returned_from', 'SomeoneElse'",
            0,
            0,
        ),
        (
            "原正文摘要不符",
            "'body_digest', src.body_digest",
            "'body_digest', repeat('ab', 32)",
            0,
            0,
        ),
        ("主题摘要不符", "COALESCE(src.subject_digest, ", "COALESCE(NULL, ", 0, 0),
        ("收件人不是会话角色", session_name.as_str(), "'OtherBot'", 0, 0),
        ("观察不可领取", "true, true, 0, 0,", "true, false, 0, 0,", 0, 0),
        // 清单期望：COD 必须为 0（原信 COD 是成交价，退件带同样的 COD 就不是系统退件的形状）。
        ("COD 等于成交价", "", "", 0, PRICE),
        ("Credits 与原发送不等", "", "", 7, 0),
    ];
    for (case, from, to, credits, cod) in broken {
        let (database, owner) = TestDatabase::owner().await;
        let store = Arc::new(database.store().await.expect("运行账号"));
        let pool = owner.postgres_pool();
        let rts = Rts { n: 1 };
        seed_original_sent(pool, rts).await;
        let plain = rts.sql(credits, cod);
        let sql = if from.is_empty() { plain.clone() } else { plain.replace(from, to) };
        assert!(from.is_empty() || sql != plain, "{case}：夹具形状变了");
        succeeds(pool, &sql).await;

        let error = production_service(&store)
            .acquire(original_facts(rts))
            .await
            .expect_err("证明不成立不接管");
        assert_eq!(rejection(&error), Some(DepositBusinessRejection::EvidenceUnproven), "{case}");
        assert_eq!(intake_and_work(pool).await, (0, 0), "{case}：零 intake、零 Take 工作");
    }
}

/// 装备集合不等（退件没带回那件装备）只隔离。
#[tokio::test]
async fn postgres_rt2_missing_equipment_only_quarantines() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    let rts = Rts { n: 1 };
    seed_original_sent(pool, rts).await;
    let plain = rts.sql(0, 0);
    let emptied = plain.replace("src.equipment_ids", "'[]'::jsonb");
    assert_ne!(emptied, plain, "夹具形状变了");
    succeeds(pool, &emptied).await;

    let error =
        production_service(&store).acquire(original_facts(rts)).await.expect_err("空清单不接管");
    assert_eq!(rejection(&error), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(intake_and_work(pool).await, (0, 0));
}

/// MID 不同的来信永远不接管：其余内容与真实退件逐项相同也一样。
#[tokio::test]
async fn postgres_rt2_different_mid_never_acquires() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    let (sent, other) = (Rts { n: 1 }, Rts { n: 2 });
    seed_original_sent(pool, sent).await;
    // 另一个 MID 的观察行照抄同 MID 退件的全部证明内容（来源按原 Sent MID 反查）。
    let copied = other.sql(0, 0).replace(
        &format!("binding.external_mail_id = '{}'", other.mid()),
        &format!("binding.external_mail_id = '{}'", sent.mid()),
    );
    assert!(copied.contains(&format!("binding.external_mail_id = '{}'", sent.mid())));
    succeeds(pool, &copied).await;

    let mut facts = original_facts(other);
    facts.sent_mid = sent.mid();
    let error = production_service(&store).acquire(facts).await.expect_err("不同 MID 不接管");
    assert_eq!(rejection(&error), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(intake_and_work(pool).await, (0, 0));
}

/// 现金腿（退款、卖款）走生产路径只隔离：清单期望要求装备非空，现金腿永远不满足。
#[tokio::test]
async fn postgres_rt2_cash_legs_stay_quarantined_on_the_production_path() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    let rts = Rts { n: 1 };
    seed_refund_rts(pool, &store, rts).await;
    let error = production_service(&store)
        .acquire(rts.facts(OBLIGATION_3))
        .await
        .expect_err("退款腿不接管");
    assert_eq!(rejection(&error), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(intake_and_work(pool).await, (0, 0));

    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    seed_payout_rts(pool, &store, rts).await;
    let facts = payout_facts(rts);
    assert_eq!(facts.obligation_id.to_string(), OBLIGATION_2);
    let error = production_service(&store).acquire(facts).await.expect_err("卖款腿不接管");
    assert_eq!(rejection(&error), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(intake_and_work(pool).await, (0, 0));
}

/// 运维手册“寄售退件的人工解除接管”的只读清点（ops/README.md）：列出仍 active 的疑似系统退件隔离，
/// 并预判 MID、COD、引用与腿。
const INVENTORY_RELEASE_CANDIDATES: &str = "WITH latest AS (
    SELECT DISTINCT ON (o.bot_uid, o.world_id, o.external_mid)
           o.bot_uid, o.world_id, o.external_mid, o.id AS observation_id, o.observed_at,
           o.sender, o.takeable, o.credits, o.cod, o.raw_count,
           o.derived_facts->>'dispatch_reference' AS dispatch_reference,
           o.derived_facts->>'returned_from'      AS returned_from,
           jsonb_array_length(o.manifest)         AS item_count
    FROM public.mail_envelope_observations AS o
    ORDER BY o.bot_uid, o.world_id, o.external_mid, o.observed_at DESC
)
SELECT q.id AS quarantine_id, q.world_id, q.external_mid, q.version, q.created_at,
       l.observed_at, l.takeable, l.credits, l.cod, l.item_count,
       l.dispatch_reference, l.returned_from,
       b.delivery_id IS NOT NULL                    AS mid_is_bound_sent_mid,
       r.contract_id, r.obligation_id, r.round,
       (r.round_id::text = l.dispatch_reference)    AS reference_matches,
       a.leg,
       (SELECT count(*) FROM public.delivery_sent_bindings AS b2
         WHERE b2.delivery_id = r.delivery_id AND b2.world_id = q.world_id) AS sent_bindings,
       i.id AS existing_intake,
       sale.buyer_user_id, sale.cod_return_limit,
       (SELECT count(*) FROM public.consignment_refusals AS f
          JOIN public.consignment_refusal_cycles AS y ON y.id = f.cycle_id
         WHERE f.contract_id = r.contract_id AND f.kind = 'main_cod_return'
           AND y.state = 'open'
           AND NOT EXISTS (SELECT 1 FROM public.consignment_sanction_members AS m
                            WHERE m.return_fact_id = f.return_fact_id)) AS counted_refusals,
       EXISTS (SELECT 1 FROM public.consignment_sanctions AS x
                 JOIN public.consignment_refusal_cycles AS y ON y.id = x.cycle_id
                WHERE x.buyer_user_id = sale.buyer_user_id
                  AND y.state = 'open')              AS cycle_sanctioned
FROM public.mail_quarantines AS q
JOIN latest AS l USING (bot_uid, world_id, external_mid)
LEFT JOIN public.delivery_sent_bindings AS b
       ON b.world_id = q.world_id AND b.external_mail_id = q.external_mid
LEFT JOIN public.consignment_dispatch_rounds AS r ON r.delivery_id = b.delivery_id
LEFT JOIN public.consignment_dispatch_attempts AS a
       ON a.delivery_id = b.delivery_id AND a.fence = b.fencing_version
LEFT JOIN public.consignment_return_intakes AS i
       ON i.contract_id = r.contract_id AND i.obligation_id = r.obligation_id
      AND i.original_round = r.round
LEFT JOIN public.consignment_sales AS sale ON sale.contract_id = r.contract_id
WHERE q.state = 'active' AND q.responsibility_code = 'suspected_system_rts'
ORDER BY q.created_at";

/// (MID, COD, 装备数, MID 是已绑定的 Sent MID, 引用相符, 腿, Sent 绑定数)
type InventoryRow = (String, Option<i64>, Option<i32>, bool, Option<bool>, Option<String>, i64);

/// (MID, 冻结的拒收上限, 本周期已计的合格拒收数, 本周期已有处罚, 已有接管)
type RefusalOutlook = (String, Option<i16>, i64, bool, bool);

async fn refusal_outlook(pool: &PgPool) -> Vec<RefusalOutlook> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT external_mid, cod_return_limit, counted_refusals, cycle_sanctioned,
                existing_intake IS NOT NULL
         FROM ({INVENTORY_RELEASE_CANDIDATES}) AS inventory ORDER BY external_mid"
    )))
    .fetch_all(pool)
    .await
    .expect("执行清点")
}

/// 清点语句与手册逐字一致并能在当前表结构上执行：同 MID 的装备腿隔离被标为候选，来源不明的不是。
#[tokio::test]
async fn postgres_rt2_ops_inventory_marks_the_release_candidates() {
    let manual = include_str!("../../../../../../../ops/README.md");
    assert!(manual.contains(INVENTORY_RELEASE_CANDIDATES), "运维手册的清点语句与本用例不一致");
    let (database, owner, _store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let (candidate, unknown) = (Rts { n: 5 }, Rts { n: 6 });
    seed_original_sent(pool, candidate).await;
    succeeds(pool, &quarantined_rts_sql(candidate, PAY_ROUND)).await;
    succeeds(pool, &quarantined_rts_sql(unknown, PAY_ROUND)).await;

    let rows: Vec<InventoryRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT external_mid, cod, item_count, mid_is_bound_sent_mid, reference_matches, leg,
                    sent_bindings
             FROM ({INVENTORY_RELEASE_CANDIDATES}) AS inventory ORDER BY external_mid"
    )))
    .fetch_all(pool)
    .await
    .expect("执行清点");
    assert_eq!(
        rows,
        [
            (candidate.mid(), Some(0), Some(1), true, Some(true), Some("original".to_owned()), 1),
            (unknown.mid(), Some(0), Some(0), false, None, None, 0),
        ]
    );

    // 拒收预判列：候选行带出成交冻结的上限，接管之前该合同本周期没有已计的合格拒收与处罚。
    assert_eq!(
        refusal_outlook(pool).await,
        [(candidate.mid(), Some(3), 0, false, false), (unknown.mid(), None, 0, false, false)]
    );
    // 解除为接管在同一事务登记一次合格拒收：它正落在预判列所数的表与条件里（同合同、
    // main_cod_return、open 周期、未被处罚占用），下一封同合同退件的预判因此会数到它。
    repository(&database)
        .await
        .release_quarantine(ReleaseQuarantineCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            actor: DepositActor::Admin("fake-admin".to_owned()),
            quarantine_id: quarantine_of(candidate),
            expected_version: 2,
            observation_id: candidate.observation(),
            proposed_kind: ReleaseKind::AcquireReturn,
            request_hash: RequestHash::new([0x71; 32]),
            request_id: None,
            auto_binding: None,
            recheck: None,
        })
        .await
        .expect("解除并接管");
    let counted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_refusals AS f
         JOIN public.consignment_refusal_cycles AS y ON y.id = f.cycle_id
         JOIN public.consignment_return_intakes AS i ON i.contract_id = f.contract_id
         WHERE f.kind = 'main_cod_return' AND y.state = 'open' AND i.external_mid = $1
           AND NOT EXISTS (SELECT 1 FROM public.consignment_sanction_members AS m
                            WHERE m.return_fact_id = f.return_fact_id)",
    )
    .bind(candidate.mid())
    .one(pool, "接管后的合格拒收数")
    .await;
    assert_eq!(counted, 1);
    assert_eq!(refusal_outlook(pool).await.len(), 1, "已解除的隔离不再列为候选");
}

/// 库层兜底：000177 之后 `c6_intake_mail_same_ck` 以 NOT VALID 存在、旧约束已摘除，MID 与 Sent MID
/// 不同的新接管行被拒绝。
#[tokio::test]
async fn postgres_rt2_schema_rejects_an_intake_whose_mid_differs_from_the_sent_mid() {
    let (_database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let constraints: Vec<(String, bool, String)> = sqlx::query_as(
        "SELECT conname::text, convalidated, pg_get_constraintdef(oid) FROM pg_constraint
         WHERE conrelid = 'public.consignment_return_intakes'::regclass
           AND conname IN ('c6_intake_mail_same_ck', 'c6_intake_mail_distinct_ck')",
    )
    .fetch_all(pool)
    .await
    .expect("读取约束");
    let [(name, validated, definition)] = constraints.as_slice() else {
        panic!("应只剩同 MID 约束：{constraints:?}")
    };
    assert_eq!(name, "c6_intake_mail_same_ck");
    assert!(!validated, "NOT VALID：存量行不回头校验");
    assert!(definition.contains("external_mid = sent_mid"), "{definition}");

    seed_purchased(pool).await;
    succeeds(pool, &refund_dispatch_sql()).await;
    let intake = Intake { n: 1, leg: "cash_refund" };
    let same_mid = intake.sql();
    // 把接管行改回旧形状：指向 fence 1 的原 Send 绑定（MID 9003），与自己的 MID 不同。
    let different_mid = same_mid.replace(
        &format!("{}, '{}',", intake.send_fence(), intake.mid()),
        &format!("1, '{REFUND_MID}',"),
    );
    assert_ne!(different_mid, same_mid, "夹具形状变了");
    fails(pool, &different_mid, "23514", Some("c6_intake_mail_same_ck")).await;
    succeeds(pool, &same_mid).await;
}
