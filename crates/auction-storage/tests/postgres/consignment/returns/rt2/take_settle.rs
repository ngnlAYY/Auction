//! RT2：退件 Take 写前准备失败的两条持久化出口（放回重试、转人工核对）。
//!
//! 另核对资金预览：写前转人工的退件 Take（没有起写事实）不按结果未知阻断开户与追加额度，只进
//! 提示；已起写、冻结金额非 0、或不是退件 Take 的处置投递照常阻断。
//!
//! 保护不变量 4、5：重领时刻持久在投递上，内存定时器不决定何时重试；已有起写事实的工作不得
//! 回到可执行状态，只能转人工核对；转人工核对之后不再被领取。

use std::sync::Arc;

use auction_application::consignment::{ConsignmentError, StartTakeInput, WriteStart};
use auction_application::mail::{
    DispositionReconcileReason, DispositionWorkStore, ReturnTakeClaim, ReturnTakeLease,
    ReturnTakeWorkStore,
};
use auction_application::settlement::{FundingPreview, FundingReconciliationReader};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::super::deposit::envelopes::repository;
use super::super::super::deposit::support::{DELIVERY, seed_accepted, succeeds};
use super::super::super::funding::fixture::UID;
use super::super::fixture::{
    MANIFEST, Rts, original_facts, production_service, seed_main_readiness, seed_original_rts,
    session_binding,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

async fn claim(store: &DatabaseStore) -> Option<ReturnTakeClaim> {
    let now = Timestamp::now();
    store
        .claim_due_return_take("rt2-take-worker".to_owned(), now, now + Duration::minutes(5))
        .await
        .expect("退件 Take 领取")
}

fn lease(claim: &ReturnTakeClaim) -> ReturnTakeLease {
    ReturnTakeLease {
        intake_id: claim.intake_id,
        attempt_id: claim.work.attempt_id,
        fence: claim.work.fence,
        claim_token: claim.work.claim_token,
    }
}

/// 线上形状的装备腿退件经生产路径接管，并领取它唯一的 Take 工作。
async fn acquired_and_claimed() -> (TestDatabase, PgPool, Arc<DatabaseStore>, ReturnTakeClaim) {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool().clone();
    let rts = Rts { n: 1 };
    seed_original_rts(&pool, rts).await;
    production_service(&store).acquire(original_facts(rts)).await.expect("接管");
    seed_main_readiness(&pool).await;
    let claimed = claim(&store).await.expect("退件 Take 可领取");
    (database, pool, store, claimed)
}

/// (状态, 是否仍持租约, 持久的重领时刻, 失败码)
async fn delivery(
    pool: &PgPool,
    delivery_id: Uuid,
) -> (String, bool, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT status, lease_token IS NOT NULL, payload->>'retry_at', failure_code
         FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "读取 Take 投递")
    .await
}

/// 放回重试：投递回到 `prepared`、租约清空、重领时刻持久；到期前领不到，到期后以更高 fence 重领；
/// 旧租约再放回是 `LeaseLost`，零写入。
#[tokio::test]
async fn postgres_rt2_released_take_is_reclaimed_only_after_the_persisted_retry_time() {
    let (_database, pool, store, first) = acquired_and_claimed().await;
    let delivery_id = first.work.delivery_id;

    // 重领时刻已过：立刻可以重领，fence 递增。
    store
        .release_return_take(lease(&first), Timestamp::now() - Duration::seconds(1))
        .await
        .expect("放回");
    let (status, leased, retry_at, failure) = delivery(&pool, delivery_id).await;
    assert_eq!((status.as_str(), leased, failure), ("prepared", false, None));
    assert!(retry_at.is_some(), "重领时刻持久在投递上");
    let second = claim(&store).await.expect("到期后可重领");
    assert_eq!(second.intake_id, first.intake_id);
    assert_eq!(second.work.fence, first.work.fence + 1);

    // 旧租约不能再放回。
    let stale = store.release_return_take(lease(&first), Timestamp::now()).await;
    assert!(matches!(stale, Err(ConsignmentError::LeaseLost)), "{stale:?}");
    assert_eq!(delivery(&pool, delivery_id).await.0, "claimed", "旧租约零写入");

    // 重领时刻在将来（读不出页面的长退避）：到期前不被领取。
    store
        .release_return_take(lease(&second), Timestamp::now() + Duration::minutes(15))
        .await
        .expect("放回并长退避");
    assert_eq!(delivery(&pool, delivery_id).await.0, "prepared");
    assert!(claim(&store).await.is_none(), "重领时刻未到不领取");
}

/// 转人工核对：投递进入 `manual_reconcile` 并记原因，此后不再被领取；接管行保留。
#[tokio::test]
async fn postgres_rt2_reconciled_take_is_never_reclaimed() {
    let (_database, pool, store, claimed) = acquired_and_claimed().await;
    let delivery_id = claimed.work.delivery_id;

    store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::ManifestChanged)
        .await
        .expect("转人工核对");
    let (status, leased, _, failure) = delivery(&pool, delivery_id).await;
    assert_eq!(
        (status.as_str(), leased, failure.as_deref()),
        ("manual_reconcile", false, Some("manifest_changed"))
    );
    assert!(claim(&store).await.is_none(), "人工核对中的 Take 不再被领取");
    let released = store.release_return_take(lease(&claimed), Timestamp::now()).await;
    assert!(matches!(released, Err(ConsignmentError::LeaseLost)), "{released:?}");
    let again = store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::ManifestChanged)
        .await;
    assert!(matches!(again, Err(ConsignmentError::LeaseLost)), "{again:?}");
    let intakes: i64 = sqlx::query_scalar("SELECT count(*) FROM public.consignment_return_intakes")
        .one(&pool, "接管行数")
        .await;
    assert_eq!(intakes, 1, "接管行只追加，不随 Take 收口而变");
}

/// 已有起写事实：放回被拒（`LeaseLost`，投递仍在 `claimed`），只能转人工核对，之后不再被领取。
#[tokio::test]
async fn postgres_rt2_take_with_a_write_start_cannot_go_back_to_retry() {
    let (_database, pool, store, claimed) = acquired_and_claimed().await;
    let delivery_id = claimed.work.delivery_id;
    let started = production_service(&store)
        .start_take(StartTakeInput {
            intake_id: claimed.intake_id,
            work_id: claimed.work.work_id,
            delivery_id,
            attempt_id: claimed.work.attempt_id,
            fence: claimed.work.fence,
            claim_token: claimed.work.claim_token,
            session_binding_digest: session_binding(&pool).await,
            expected_manifest_digest: MANIFEST,
        })
        .await
        .expect("起写");
    assert!(matches!(started, WriteStart::FirstCommitted { .. }), "{started:?}");

    let released = store.release_return_take(lease(&claimed), Timestamp::now()).await;
    assert!(matches!(released, Err(ConsignmentError::LeaseLost)), "{released:?}");
    let (status, leased, retry_at, _) = delivery(&pool, delivery_id).await;
    assert_eq!((status.as_str(), leased, retry_at), ("claimed", true, None), "放回零写入");

    store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::WriteUnknown)
        .await
        .expect("已起写的工作转人工核对");
    assert_eq!(delivery(&pool, delivery_id).await.0, "manual_reconcile");
    assert!(claim(&store).await.is_none(), "不再被领取");
}

async fn preview(store: &DatabaseStore) -> FundingPreview {
    store.preview_funding(UID.to_owned()).await.expect("资金预览")
}

fn unknown(delivery_id: Uuid) -> String {
    format!("delivery:\"{delivery_id}\":outcome_unknown")
}

fn notice(delivery_id: Uuid) -> String {
    format!("delivery:\"{delivery_id}\":return_take_reconciled_unwritten")
}

/// 该投递是否以结果未知挡住（首次开户, 追加额度），以及是否只进提示。
fn blocked(preview: &FundingPreview, delivery_id: Uuid) -> (bool, bool, bool) {
    let code = unknown(delivery_id);
    (
        preview.blockers.contains(&code),
        preview.blocks.add_funds.contains(&code),
        preview.notices.contains(&notice(delivery_id)),
    )
}

/// 正例：退件 Take 经生产端口写前转人工（没有起写事实）之后，资金预览不再以结果未知挡首次开户与
/// 追加额度，只列一条提示。反例两条：冻结清单的 Credits 或 COD 不为 0 的同一投递照常阻断（生产
/// 写不出这种形状——接管门要求 COD 为 0、装备腿不带 Credits——夹具停用触发器改写载荷来构造）。
#[tokio::test]
async fn postgres_rt2_unwritten_reconciled_take_does_not_block_the_funding_preview() {
    let (_database, pool, store, claimed) = acquired_and_claimed().await;
    let delivery_id = claimed.work.delivery_id;
    let before = preview(&store).await;
    assert_eq!(blocked(&before, delivery_id), (false, false, false), "领取中的 Take 不涉及预览");

    store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::ManifestChanged)
        .await
        .expect("转人工核对");
    assert_eq!(delivery(&pool, delivery_id).await.0, "manual_reconcile");
    let starts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.mail_disposition_write_starts WHERE delivery_id = $1",
    )
    .bind(delivery_id)
    .one(&pool, "起写事实数")
    .await;
    assert_eq!(starts, 0);

    let after = preview(&store).await;
    assert_eq!(blocked(&after, delivery_id), (false, false, true), "只进提示，不挡开户与追加");
    assert_ne!(after.digest, before.digest, "投递事实变化进入预览摘要");

    for (case, path) in [("Credits 非 0", "credits"), ("COD 非 0", "cod")] {
        let set = |value: i64| {
            format!(
                "ALTER TABLE public.deliveries DISABLE TRIGGER USER;
                 UPDATE public.deliveries
                 SET payload = jsonb_set(payload, '{{expected_manifest,{path}}}', '{value}')
                 WHERE id = '{delivery_id}';
                 ALTER TABLE public.deliveries ENABLE TRIGGER USER;"
            )
        };
        succeeds(&pool, &set(7)).await;
        let tampered = preview(&store).await;
        assert_eq!(blocked(&tampered, delivery_id), (true, true, false), "{case}：照常阻断");
        succeeds(&pool, &set(0)).await;
    }
    assert_eq!(
        blocked(&preview(&store).await, delivery_id),
        (false, false, true),
        "还原后回到提示"
    );
}

/// 反例（表驱动）：写前转人工的同一退件 Take，例外判据任一项单独不成立就照常以结果未知阻断、
/// 不列提示。缺键、非空发送时刻与远端引用、载荷改成非 take 都是生产写不出的形状，夹具停用触发器
/// 改写；每行之后还原并回到提示，保证每行只破坏一项。缺顶层金额键时预览另报资产无界，这里只看
/// 结果未知与提示。
#[tokio::test]
async fn postgres_rt2_funding_preview_exception_fails_closed_on_each_single_defect() {
    let (_database, pool, store, claimed) = acquired_and_claimed().await;
    let delivery_id = claimed.work.delivery_id;
    store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::ManifestChanged)
        .await
        .expect("转人工核对");
    let original: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(&pool, "原载荷")
            .await;
    assert_eq!(blocked(&preview(&store).await, delivery_id), (false, false, true));
    succeeds(&pool, "ALTER TABLE public.deliveries DISABLE TRIGGER USER;").await;

    let defects = [
        ("缺冻结清单 credits 键", "payload = payload #- '{expected_manifest,credits}'"),
        ("缺冻结清单 cod 键", "payload = payload #- '{expected_manifest,cod}'"),
        ("缺顶层 credits 键", "payload = payload - 'credits'"),
        ("缺顶层 cod 键", "payload = payload - 'cod'"),
        ("有发送时刻", "sending_at = clock_timestamp()"),
        ("有远端引用", "external_reference = 'mooglemail:main:take:999'"),
        ("载荷动作不是 take", "payload = jsonb_set(payload, '{operation}', '\"return\"')"),
    ];
    for (case, set) in defects {
        succeeds(&pool, &format!("UPDATE public.deliveries SET {set} WHERE id = '{delivery_id}';"))
            .await;
        let tampered = preview(&store).await;
        assert_eq!(blocked(&tampered, delivery_id), (true, true, false), "{case}：照常阻断");
        sqlx::query(
            "UPDATE public.deliveries
             SET payload = $2, sending_at = NULL, external_reference = NULL WHERE id = $1",
        )
        .bind(delivery_id)
        .bind(&original)
        .run(&pool, "还原投递")
        .await;
        let restored = preview(&store).await;
        assert_eq!(blocked(&restored, delivery_id), (false, false, true), "{case}：还原后只提示");
    }
}

/// 反例：同一条退件 Take 已有起写事实（POST 许可已发出）时转人工，外写结果未知，照常阻断。
#[tokio::test]
async fn postgres_rt2_started_reconciled_take_still_blocks_the_funding_preview() {
    let (_database, pool, store, claimed) = acquired_and_claimed().await;
    let delivery_id = claimed.work.delivery_id;
    let started = production_service(&store)
        .start_take(StartTakeInput {
            intake_id: claimed.intake_id,
            work_id: claimed.work.work_id,
            delivery_id,
            attempt_id: claimed.work.attempt_id,
            fence: claimed.work.fence,
            claim_token: claimed.work.claim_token,
            session_binding_digest: session_binding(&pool).await,
            expected_manifest_digest: MANIFEST,
        })
        .await
        .expect("起写");
    assert!(matches!(started, WriteStart::FirstCommitted { .. }), "{started:?}");
    store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::WriteUnknown)
        .await
        .expect("已起写的工作转人工核对");

    assert_eq!(blocked(&preview(&store).await, delivery_id), (true, true, false));
}

/// 反例：不是退件 Take 的寄售处置（卖家寄件的取得工作，没有接管行指认它）经生产端口转人工，即使
/// 同样没有起写事实、冻结金额为 0，也照常阻断——普通寄售处置在 manual_reconcile 的既有阻断不在
/// 这条例外之内。
#[tokio::test]
async fn postgres_rt2_plain_disposition_in_manual_reconcile_still_blocks_the_funding_preview() {
    let (database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool().clone();
    seed_accepted(&pool).await;
    seed_main_readiness(&pool).await;
    // 夹具的处置载荷只有身份键；补上生产写入的金额键与冻结清单（与 create_work_in_tx 同形）。
    succeeds(
        &pool,
        &format!(
            "UPDATE public.deliveries
             SET payload = payload || jsonb_build_object('credits', 0, 'cod', 0,
                 'expected_manifest', '{manifest}'::jsonb)
             WHERE id = '{DELIVERY}';",
            manifest = serde_json::json!({
                "world": "main", "external_mail_id": "555", "sender": "FakeSellerOne",
                "recipient": "FakeBot", "subject": "consign", "body_digest": vec![0x67_u8; 32],
                "credits": 0, "cod": 0, "received_minute_raw": "2026-01-01T03:00",
                "received_at": "2026-01-01T03:00:00Z",
                "attachments": [{"ordinal": 1, "name": "Fake Gear", "canonical_eid": "42"}],
                "manifest_digest": vec![0x68_u8; 32],
            }),
        ),
    )
    .await;
    let plain = Uuid::parse_str(DELIVERY).expect("处置投递");
    let deposits = repository(&database).await;
    let now = Timestamp::now();
    let claim = deposits
        .claim_due("rt2-plain-worker".to_owned(), now, now + Duration::minutes(5))
        .await
        .expect("领取普通处置")
        .expect("有可领取的普通处置");
    assert_eq!(claim.delivery_id, plain);
    deposits
        .reconcile(&claim, DispositionReconcileReason::ManifestChanged, None)
        .await
        .expect("普通处置转人工核对");
    assert_eq!(delivery(&pool, plain).await.0, "manual_reconcile");
    let (intakes, starts): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.consignment_return_intakes),
                (SELECT count(*) FROM public.mail_disposition_write_starts)",
    )
    .one(&pool, "接管与起写")
    .await;
    assert_eq!((intakes, starts), (0, 0), "不是退件 Take，也没有起写");

    assert_eq!(blocked(&preview(&store).await, plain), (true, true, false));
}
