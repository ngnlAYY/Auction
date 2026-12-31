//! Admin 恢复确认的 PostgreSQL 18 用例：原付款履约收口、isekai 取消（`isekai`）、成交撤销后 Admin 投递台
//! 的重新激活门（`admin_retry`）、退件绑定到被收回的发送（`binding`）、`equipment_recovered` 依赖收口
//! （`recovered`）、资产对账按恢复去向计数（`reconciliation`）、funding 预览（`funding_preview`）、
//! 发送归属阻断的机器解除（`attribution`、`attribution_report`）、重挂被阻断时买方退款照常放行
//! （`refund_release`）、原 COD 被判失败后又到退件的出队与队头保护（`cod_admin_failed`）、资产冲突门
//! 对同一装备前场历史的口径（`conflict_history`）。
//!
//! - `reclaimed` 在确认事务内把原付款履约与不再可执行的依赖履约收口为 `failed`，追加 `cod_returned`
//!   处置与审计；确认前领取的旧 claim 不能再推进，命令重放不重复收口。
//! - 原付款投递仍可能外发、依赖履约已开始执行时拒绝确认，什么都不改。
//! - 领取资格按 resolution 与义务角色判定：撤销后付款与货款不再领取，`equipment_recovered` 后的买方
//!   退款照常领取。
//!
//! 夹具只用直接 SQL，被测路径走生产端口并以运行账号提交。

mod admin_retry;
mod attribution;
mod attribution_report;
mod binding;
mod cod_admin_failed;
mod conflict_history;
pub(crate) mod fixture;
mod funding_exit_gaps;
mod funding_preview;
mod isekai;
mod migration;
mod reconciliation;
mod recovered;
mod refund_release;

use std::assert_matches;

use auction_application::auction::{AuctionLifecycleActor, AuctionLifecycleActorType};
use auction_application::operations::{
    AuditFailureMode, DispositionReadMode, OperationsAlertCollectionOverdueRead,
    OperationsAlertSourceReader,
};
use auction_application::recovery::RecoveryResolutionStore;
use auction_application::recovery::{
    RecoveryCommandError, RecoveryCommandRepository, RecoveryConfirmationAction,
    RecoveryConfirmationCommand,
};
use auction_application::runtime_switches::{RuntimeSwitchRole, RuntimeSwitches};
use auction_application::settlement::{SettlementFulfillmentProof, SettlementFulfillmentStore};
use auction_domain::{CommandId, RecoveryStage, SettlementId};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use self::fixture::{Sale, SaleSpec, exhausted_sale, insert_reclaiming_sale};
use crate::support;
use crate::support::fixtures::historic_policy;
use crate::support::query_ext::{FetchExt, RunExt};

fn confirmation(sale: &Sale, action: RecoveryConfirmationAction) -> RecoveryConfirmationCommand {
    let reason =
        if action == RecoveryConfirmationAction::Reclaimed { "" } else { "buyer returned" };
    RecoveryConfirmationCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        recovery_id: SettlementId::from_uuid(sale.recovery_id),
        expected_state_version: sale.state_version,
        action,
        reason: reason.to_owned(),
        request_hash: RecoveryConfirmationCommand::legacy_request_hash(
            sale.recovery_id,
            sale.state_version,
            action,
            reason,
        )
        .expect("确认请求摘要"),
        request_id: None,
        actor: AuctionLifecycleActor {
            actor_type: AuctionLifecycleActorType::Admin,
            actor_id: "admin".to_owned(),
        },
    }
}

async fn fulfillment(pool: &PgPool, obligation: Uuid) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT execution_state, last_error_code
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(obligation)
    .one(pool, "读取履约")
    .await
}

async fn dispositions(pool: &PgPool, delivery_id: Uuid) -> Vec<(String, Option<String>, String)> {
    sqlx::query_as(
        "SELECT kind, reason_code, actor_source FROM public.delivery_dispositions
         WHERE delivery_id = $1 ORDER BY occurred_at",
    )
    .bind(delivery_id)
    .all(pool, "读取处置事实")
    .await
}

async fn closure_audits(pool: &PgPool, sale: &Sale) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'auction.fulfillment.failed' AND entity_type = 'settlement_obligation'
           AND metadata->>'recovery_id' = $1",
    )
    .bind(sale.recovery_id.to_string())
    .one(pool, "读取收口审计")
    .await
}

async fn claim_due(
    store: &DatabaseStore,
) -> Vec<auction_application::settlement::SettlementFulfillmentClaim> {
    let now = Timestamp::now();
    SettlementFulfillmentStore::claim_due(
        store,
        "b2-confirm-worker".to_owned(),
        now,
        now + Duration::minutes(5),
        20,
    )
    .await
    .expect("领取履约")
}

/// 确认 reclaimed 同事务收口原付款与卖方货款，买方退款保持 contingent；旧 claim 失败关闭，
/// 撤销后不再领取；重放不重复收口。
#[tokio::test]
async fn postgres_reclaim_confirmation_closes_payment_and_dependents() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let sale = exhausted_sale(pool, "main", 7_500_001).await;

    // 确认之前 Worker 已领取原付款（enqueued 等待 Sent 证据）。
    let stale = claim_due(&store)
        .await
        .into_iter()
        .find(|claim| claim.obligation_id.as_uuid() == sale.payment)
        .expect("确认前原付款仍可被领取");

    let command = confirmation(&sale, RecoveryConfirmationAction::Reclaimed);
    let result = store.confirm_recovery(command.clone()).await.expect("确认 reclaimed");
    assert_eq!(result.resolution, "reclaimed");
    assert_eq!(result.stage, RecoveryStage::RelistPending);

    assert_eq!(
        fulfillment(pool, sale.payment).await,
        ("failed".to_owned(), Some("recovery_reclaimed".to_owned()))
    );
    assert_eq!(
        fulfillment(pool, sale.seller).await,
        ("failed".to_owned(), Some("recovery_sale_voided".to_owned()))
    );
    assert_eq!(fulfillment(pool, sale.refund).await, ("pending".to_owned(), None));
    assert_eq!(
        dispositions(pool, sale.payment_delivery).await,
        vec![(
            "cod_returned".to_owned(),
            Some("recovery_reclaimed".to_owned()),
            "admin".to_owned()
        )]
    );
    assert_eq!(closure_audits(pool, &sale).await, 2);
    let (status,): (String,) = sqlx::query_as("SELECT status FROM public.deliveries WHERE id = $1")
        .bind(sale.payment_delivery)
        .one(pool, "读取原付款投递")
        .await;
    assert_eq!(status, "succeeded", "原投递与发送证明不改写");

    // 旧 claim 不能再满足或退避：版本与 fence 已变化。
    let proof = SettlementFulfillmentProof {
        kind: "mooglemail_sent_collected".to_owned(),
        reference: "1234567".to_owned(),
        digest: [7; 32],
        observed_at: Timestamp::now(),
    };
    assert!(store.satisfy(stale.clone(), proof).await.is_err(), "撤销后旧 claim 不能满足付款");
    assert!(
        store.fail(stale, Duration::seconds(30), "evidence_not_observed".to_owned()).await.is_err(),
        "撤销后旧 claim 不能写回退避"
    );
    assert!(
        claim_due(&store)
            .await
            .iter()
            .all(|claim| ![sale.payment, sale.seller].contains(&claim.obligation_id.as_uuid())),
        "撤销后的付款与货款不再领取"
    );

    // 告警分类口径：两条收口失败都由 cod_returned 处置解除；迁移前口径仍计入（影子期差异）。
    for (mode, expected) in [(DispositionReadMode::Classified, 0), (DispositionReadMode::Legacy, 2)]
    {
        let snapshot = store
            .clone()
            .with_runtime_switches(
                RuntimeSwitches::new(RuntimeSwitchRole::Worker, AuditFailureMode::Shadow, true)
                    .with_disposition_read_mode_baseline(mode),
            )
            .snapshot(Timestamp::now(), OperationsAlertCollectionOverdueRead::Skip)
            .await
            .expect("读取告警快照");
        assert_eq!(snapshot.fulfillment.expect("履约水位").failed, expected, "{mode:?}");
    }

    // 同一命令重放返回原结果，不重复收口、处置或审计。
    let replayed = store.confirm_recovery(command).await.expect("重放确认");
    assert_eq!(replayed.state_version, result.state_version);
    assert_eq!(dispositions(pool, sale.payment_delivery).await.len(), 1);
    assert_eq!(closure_audits(pool, &sale).await, 2);

    store.postgres_pool().close().await;
}

/// 反例：原付款投递仍在发送队列（外部写入未解决）或卖方货款已开始执行时，确认失败关闭且
/// 不改写任何履约、处置或恢复记录。
#[tokio::test]
async fn postgres_reclaim_confirmation_rejects_unresolved_writes() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    for (sequence, setup) in [
        (
            7_500_011,
            "UPDATE public.deliveries SET status = 'pending', completed_at = NULL,
                 external_reference = NULL WHERE id = $1",
        ),
        (
            7_500_012,
            "UPDATE public.settlement_obligation_fulfillments
             SET execution_state = 'prepared', delivery_id = $1,
                 prepare_command_id = gen_random_uuid(),
                 prepare_request_digest = decode(repeat('b1', 32), 'hex')
             WHERE obligation_id = $2",
        ),
    ] {
        let sale = insert_reclaiming_sale(
            pool,
            SaleSpec {
                world: "main",
                sequence,
                cod_return_count: 2,
                cod_return_limit: 2,
                blacklist_satisfied: true,
            },
        )
        .await;
        if sequence == 7_500_011 {
            sqlx::query(sqlx::AssertSqlSafe(setup))
                .bind(sale.payment_delivery)
                .run(pool, "模拟仍在队列中的原付款投递")
                .await;
        } else {
            let other_delivery = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO public.deliveries
                    (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
                     status)
                 VALUES ($1, gen_random_uuid(), decode(repeat('b2', 32), 'hex'), 'settlement',
                         $2, 'Recovery seller', '{\"operation\":\"send\"}'::jsonb, 'prepared')",
            )
            .bind(other_delivery)
            .bind(sale.seller.to_string())
            .run(pool, "写入卖方货款投递")
            .await;
            sqlx::query(sqlx::AssertSqlSafe(setup))
                .bind(other_delivery)
                .bind(sale.seller)
                .run(pool, "模拟已开始执行的卖方货款")
                .await;
        }
        let error = store
            .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Reclaimed))
            .await
            .expect_err("存在未解决外部写入时不能自动收口");
        assert_matches!(
            error,
            auction_application::core::ApplicationError::RecoveryCommand(
                RecoveryCommandError::NotConfirmable
            ),
            "{error:?}"
        );
        assert_eq!(fulfillment(pool, sale.payment).await.0, "enqueued");
        assert!(dispositions(pool, sale.payment_delivery).await.is_empty());
        let (stage, resolution): (String, Option<String>) = sqlx::query_as(
            "SELECT stage, resolution FROM public.settlement_recoveries WHERE id = $1",
        )
        .bind(sale.recovery_id)
        .one(pool, "读取恢复记录")
        .await;
        assert_eq!((stage.as_str(), resolution), ("reclaiming", None));
    }

    store.postgres_pool().close().await;
}

/// 领取资格按义务角色与 resolution 判定。成交撤销（reclaimed）后付款与货款不再领取；
/// `equipment_recovered` 之后买方退款照常领取，交付义务不再领取。
#[tokio::test]
async fn postgres_resolution_gates_claims_but_keeps_recovered_refunds() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let recovered = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "isekai",
            sequence: 7_500_021,
            cod_return_count: 1,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    let handoff = recovered.handoff.expect("isekai 夹具带交付义务");
    // 直接构造 equipment_recovered 之后的事实：载体已付款、交付就绪、退款已激活。
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', proof_kind = 'mooglemail_sent_collected',
             proof_reference = '1234567', proof_digest = decode(repeat('c1', 32), 'hex'),
             proof_observed_at = clock_timestamp(), completed_at = clock_timestamp()
         WHERE obligation_id = $1",
    )
    .bind(recovered.payment)
    .run(pool, "构造载体已付款")
    .await;
    // 退款激活与清除或有未激活标记同事务，与恢复确认的激活写法一致。
    sqlx::query(
        "WITH activated AS (
             UPDATE public.settlement_obligations SET business_state = 'ready'
             WHERE id = ANY($1) RETURNING id
         )
         UPDATE public.settlement_obligation_fulfillments SET dormant = false
         WHERE obligation_id IN (SELECT id FROM activated)",
    )
    .bind(vec![handoff, recovered.refund])
    .run(pool, "构造交付就绪与退款激活")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'refunding', resolution = 'equipment_recovered',
             relisted_auction_id = auction_id, relisted_lot_id = lot_id
         WHERE id = $1",
    )
    .bind(recovered.recovery_id)
    .run(pool, "构造 equipment_recovered")
    .await;

    let claimed: Vec<Uuid> =
        claim_due(&store).await.iter().map(|claim| claim.obligation_id.as_uuid()).collect();
    assert!(claimed.contains(&recovered.refund), "equipment_recovered 后的退款必须照常领取");
    assert!(!claimed.contains(&handoff), "装备已收回重列，交付不能再领取");
    assert!(!claimed.contains(&recovered.seller));

    store.postgres_pool().close().await;
}

/// `[ST-P1-10]` 回归：action 完成不得清空 `send_unattributed`/`evidence_mismatch` 等非动作阻断码，
/// 且在 recovery 已 `completed` 或 `resolution` 非空时必须失败关闭。
#[tokio::test]
async fn postgres_action_completion_rejects_completed_recovery_and_preserves_non_action_block() {
    use auction_application::recovery::RecoveryWorkStore;

    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    // 1) 领取 action 后并发出现 blocking_code = 'send_unattributed'：满足动作不得擦除该阻断码。
    let unattributed = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "main",
            sequence: 7_500_101,
            cod_return_count: 3,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    let action_one = Uuid::new_v4();
    let raw_future_retry = Timestamp::now() + Duration::hours(1);
    let future_retry = raw_future_retry.with_nanosecond(0).expect("截断到整秒精度");
    sqlx::query(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, state_version, reason,
             created_at, updated_at)
         VALUES ($1, $2, 'buyer_blacklist', 2, 'pending', 1, 'COD returned repeatedly',
                 clock_timestamp(), clock_timestamp())",
    )
    .bind(action_one)
    .bind(unattributed.recovery_id)
    .run(pool, "写入待完成 buyer_blacklist action")
    .await;

    let claim_now = Timestamp::now();
    let claim_one = RecoveryWorkStore::claim_due_action(
        &store,
        "action-resolution-test".to_owned(),
        claim_now,
        claim_now + Duration::minutes(2),
    )
    .await
    .expect("领取 action")
    .expect("应领取到 buyer_blacklist");
    assert_eq!(claim_one.action_id.as_uuid(), action_one);

    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET blocking_code = 'send_unattributed', next_attempt_at = $2
         WHERE id = $1",
    )
    .bind(unattributed.recovery_id)
    .bind(future_retry)
    .run(pool, "设置非动作阻断码")
    .await;

    RecoveryWorkStore::mark_action_satisfied(
        &store,
        claim_one,
        "users_blacklist_applied".to_owned(),
        "blacklist_ref_1".to_owned(),
        [0x5a_u8; 32],
        Timestamp::now(),
    )
    .await
    .expect("reclaiming 下完成 action 应成功");

    let (blocking_after, next_after): (Option<String>, Option<Timestamp>) = sqlx::query_as(
        "SELECT blocking_code, next_attempt_at FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(unattributed.recovery_id)
    .one(pool, "读取 recovery 阻断状态")
    .await;
    assert_eq!(blocking_after.as_deref(), Some("send_unattributed"), "非动作阻断码不得被抹掉");
    assert_eq!(next_after, Some(future_retry), "非动作重试时间不得被清空");

    // 动作转人工核对同样不覆盖保留码：它有自己的解除入口。
    let mismatched = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "main",
            sequence: 7_500_103,
            cod_return_count: 3,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, state_version, reason,
             created_at, updated_at)
         VALUES ($1, $2, 'buyer_blacklist', 2, 'pending', 1, 'COD returned repeatedly',
                 clock_timestamp(), clock_timestamp())",
    )
    .bind(Uuid::new_v4())
    .bind(mismatched.recovery_id)
    .run(pool, "写入待转人工的 action")
    .await;
    let claim_now = Timestamp::now();
    let claim_manual = RecoveryWorkStore::claim_due_action(
        &store,
        "action-resolution-test".to_owned(),
        claim_now,
        claim_now + Duration::minutes(2),
    )
    .await
    .expect("领取 action")
    .expect("应领取到 buyer_blacklist");
    sqlx::query(
        "UPDATE public.settlement_recoveries SET blocking_code = 'evidence_mismatch' WHERE id = $1",
    )
    .bind(mismatched.recovery_id)
    .run(pool, "设置保留阻断码")
    .await;
    RecoveryWorkStore::mark_action_manual_reconcile(
        &store,
        claim_manual,
        "recovery_outcome_unknown".to_owned(),
    )
    .await
    .expect("动作转人工核对应成功");
    let blocking: Option<String> =
        sqlx::query_scalar("SELECT blocking_code FROM public.settlement_recoveries WHERE id = $1")
            .bind(mismatched.recovery_id)
            .one(pool, "读取保留阻断码")
            .await;
    assert_eq!(blocking.as_deref(), Some("evidence_mismatch"), "保留码不得被动作失败覆盖");

    // 2) recovery 已 completed / resolution 非空时，完成 action 必须失败关闭。
    let completed = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "main",
            sequence: 7_500_102,
            cod_return_count: 3,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    let action_two = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, state_version, reason,
             created_at, updated_at)
         VALUES ($1, $2, 'buyer_blacklist', 2, 'pending', 1, 'COD returned repeatedly',
                 clock_timestamp(), clock_timestamp())",
    )
    .bind(action_two)
    .bind(completed.recovery_id)
    .run(pool, "写入第二个待完成 action")
    .await;

    let claim_now = Timestamp::now();
    let claim_two = RecoveryWorkStore::claim_due_action(
        &store,
        "action-resolution-test".to_owned(),
        claim_now,
        claim_now + Duration::minutes(2),
    )
    .await
    .expect("领取第二个 action")
    .expect("应领取到第二个 buyer_blacklist");
    assert_eq!(claim_two.action_id.as_uuid(), action_two);

    let completed_now = Timestamp::now();
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'completed', resolution = 'reclaimed',
             relisted_auction_id = auction_id, relisted_lot_id = lot_id,
             blocking_code = NULL, completed_at = $2, updated_at = $2
         WHERE id = $1",
    )
    .bind(completed.recovery_id)
    .bind(completed_now)
    .run(pool, "将 recovery 置为已终结")
    .await;

    let err = RecoveryWorkStore::mark_action_satisfied(
        &store,
        claim_two,
        "users_blacklist_applied".to_owned(),
        "blacklist_ref_2".to_owned(),
        [0x5b_u8; 32],
        Timestamp::now(),
    )
    .await
    .expect_err("recovery 已终结时不得再完成 action");
    assert!(!err.to_string().is_empty());

    let action_state: String = sqlx::query_scalar(
        "SELECT execution_state FROM public.settlement_recovery_actions WHERE id = $1",
    )
    .bind(action_two)
    .one(pool, "读取第二个 action 状态")
    .await;
    assert_eq!(action_state, "pending", "失败关闭必须回滚 action 变更");

    store.postgres_pool().close().await;
}

/// `[ST-P2-8]`：`confirm/relist.rs` 在延迟与阻断分支同样写入 `audit_records`。
#[tokio::test]
async fn postgres_advance_due_relist_writes_audit_records_when_deferred_or_blocked() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    // 1. 无可用草稿场次：defer 分支写入 auction.recovery.relist_deferred。
    let deferred_sale = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "main",
            sequence: 7_550_001,
            cod_return_count: 1,
            cod_return_limit: 3,
            blacklist_satisfied: true,
        },
    )
    .await;
    store
        .confirm_recovery(confirmation(&deferred_sale, RecoveryConfirmationAction::Reclaimed))
        .await
        .expect("确认进入 relist_pending");

    let deferred = store
        .advance_due_relist(Timestamp::now() + Duration::minutes(2), Duration::minutes(5))
        .await
        .expect("延迟重挂")
        .expect("应领取 relist_pending");
    assert!(!deferred.completed);
    assert_eq!(deferred.stage, RecoveryStage::RelistPending);
    let deferred_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE entity_type = 'settlement_recovery' AND entity_id = $1
           AND action = 'auction.recovery.relist_deferred'",
    )
    .bind(deferred_sale.recovery_id.to_string())
    .one(pool, "读取 relist_deferred 审计")
    .await;
    assert_eq!(deferred_audits, 1);

    // 2. 异世界旧赛季不可重挂：block 分支写入 auction.recovery.relist_blocked。
    let blocked_sale = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "isekai",
            sequence: 7_550_002,
            cod_return_count: 0,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    store
        .confirm_recovery(confirmation(&blocked_sale, RecoveryConfirmationAction::Cancelled))
        .await
        .expect("isekai 确认进入 relist_pending");
    // 为 isekai 装备插入已结束的季窗或通过已存在被取消/不可重挂状态触发 block：
    // 先把原 lot 置为来自已过期季窗，使 relist_recovery 判定为 relist_blocked。
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET next_attempt_at = NULL
         WHERE id = $1",
    )
    .bind(blocked_sale.recovery_id)
    .run(pool, "准备 blocked 候选")
    .await;
    // 将另一条 main recovery 设为被 strong claim 阻塞前，先把 deferred_sale 的 next_attempt_at 推后以免队头抢占。
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET next_attempt_at = clock_timestamp() + interval '1 day'
         WHERE id = $1",
    )
    .bind(deferred_sale.recovery_id)
    .run(pool, "推后已延迟记录")
    .await;
    // 写入带有已开启收件窗口的后续赛季边界场次，触发 relist_season_closed 永久阻断。
    let draft_auction = Uuid::new_v4();
    let boundary_open = Timestamp::now() + Duration::days(1);
    let boundary_end = boundary_open + Duration::days(1);
    let boundary_preview = boundary_open - Duration::hours(23);
    let boundary_policy = historic_policy(
        boundary_end,
        100,
        100_000,
        100,
        serde_json::json!({"version": 1, "mode": "hold_curve_v1", "anchors": []}),
        serde_json::json!({"version": 1, "payment_timeout_seconds": 604_800, "mode": "remind_v1"}),
    );
    let boundary_sql = format!(
        "BEGIN;
         INSERT INTO public.auctions
            (id, world_id, sequence, title, status, scheduled_open_at, preview_scheduled_at,
             scheduled_end_at, effective_end_at, intake_opens_at, policy_snapshot)
         VALUES ('{draft_auction}', 'isekai', 7550003, 'Blocked Season Boundary', 'draft',
                 '{open}', '{preview}', '{end}', '{end}',
                 clock_timestamp() - interval '1 minute', '{policy}'::jsonb);
         INSERT INTO public.auction_intake_targets (world_id, auction_id, target_status)
         VALUES ('isekai', '{draft_auction}', 'draft')
         ON CONFLICT (world_id) DO UPDATE
             SET auction_id = EXCLUDED.auction_id, target_status = EXCLUDED.target_status;
         COMMIT;",
        open = boundary_open.to_rfc3339(),
        preview = boundary_preview.to_rfc3339(),
        end = boundary_end.to_rfc3339(),
        policy = boundary_policy,
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(boundary_sql))
        .execute(pool)
        .await
        .expect("写入 isekai 赛季边界场次");

    let blocked = store
        .advance_due_relist(Timestamp::now() + Duration::minutes(2), Duration::minutes(5))
        .await
        .expect("阻断重挂")
        .expect("应领取 blocked 候选");
    assert!(!blocked.completed);
    let blocked_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE entity_type = 'settlement_recovery' AND entity_id = $1
           AND action = 'auction.recovery.relist_blocked'",
    )
    .bind(blocked_sale.recovery_id.to_string())
    .one(pool, "读取 relist_blocked 审计")
    .await;
    assert_eq!(blocked_audits, 1);
    let released: bool = sqlx::query_scalar(
        "SELECT refund_released_at IS NOT NULL FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(blocked_sale.recovery_id)
    .one(pool, "读取退款放行时刻")
    .await;
    assert!(!released, "cancelled 的重挂阻断不写买方退款放行时刻");

    store.postgres_pool().close().await;
}
