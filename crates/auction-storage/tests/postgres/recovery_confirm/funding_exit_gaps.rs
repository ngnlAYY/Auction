//! 已走完正式出口的终态记录不再在 funding 预览里永久产生证明类阻断（终审 X-RC-2、X-FD-1）。
//!
//! - 重挂阻断：`equipment_recovered` 的重挂被赛季边界阻断、买方退款已付清，或成交已撤销
//!   （`cancelled` / `reclaimed`）后重挂被阻断时，`lot:*:recovery_blocked` 不再报，改给 notice
//!   `lot:*:relist_blocked_settled`。退款未付清、没有放行时刻、换成其他阻断码、带人工核对指针、
//!   没有在库证明的照常归证明类。
//! - 原付款收口：原 COD 先被 Admin 判失败、之后经 Admin 确认撤销的成交，以及原 COD 停在
//!   `manual_reconcile`、之后经 Admin 确认或达上限自动退回收口的成交，付款、原投递的结果与资产不再
//!   报阻断，COD 面额不再计入收款预留。只判失败未确认、没有人工判定事实、失败码不符、原因码不在
//!   集合内、投递状态已变的照常阻断。isekai 付款载体在账户存在时留下的 `unknown` 载体占用不在
//!   修复范围内，账户级 `funding_outcome_unknown` 仍在（现状用例钉住）。
//!
//! 被测路径走生产端口；夹具与无法经生产端口到达的前置用直接 SQL，逐处注明。逐条件的反例以
//! `settlement/funding/preview` 的单元测试为主，这里只留经真实查询的代表项。

use auction_application::recovery::{
    RecoveryCommandRepository, RecoveryConfirmationAction, RecoveryResolutionStore,
};
use auction_application::settlement::{
    FundingPreview, FundingReconciliationReader, SettlementInternalCommitOutcome,
};
use auction_domain::RecoveryStage;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::cod_admin_failed::{
    mark_payment_admin_failed, reclaim_in_order, reconcile_failed, record_return,
    send_cod_with_unknown_outcome,
};
use super::fixture::{Sale, SaleSpec, exhausted_sale, insert_reclaiming_sale};
use super::recovered::fixture::{FUNDING_UID, insert_funding, insert_recovered_sale};
use super::refund_release::{
    attempt_refund, claim_refund, enqueue_refund, insert_next_draft, label, recovery_row,
};
use super::{confirmation, fulfillment};
use crate::support;
use crate::support::query_ext::{FetchExt, RunExt};

/// 没有资金账户的预览 UID（首次开户视角）。
const OPENING_UID: &str = "7654321";

/// 预览阻断里属于给定 ID（lot、投递，按 JSON 文本输出）的条目。
fn mentioning(items: &[String], ids: &[Uuid]) -> Vec<String> {
    items
        .iter()
        .filter(|item| ids.iter().any(|id| item.contains(&id.to_string())))
        .cloned()
        .collect()
}

async fn preview(store: &DatabaseStore, uid: &str) -> FundingPreview {
    store.preview_funding(uid.to_owned()).await.expect("读取 funding 预览")
}

fn recovery_blocked(lot: Uuid) -> String {
    format!("lot:\"{lot}\":recovery_blocked")
}

fn relist_settled(lot: Uuid) -> String {
    format!("lot:\"{lot}\":relist_blocked_settled")
}

/// 该 lot 的重挂阻断已按“资金事实全部了结”处理：没有任何阻断，notice 里列出。
async fn assert_relist_settled(store: &DatabaseStore, uid: &str, lot: Uuid, context: &str) {
    let preview = preview(store, uid).await;
    assert_eq!(mentioning(&preview.blockers, &[lot]), Vec::<String>::new(), "{context}");
    assert!(preview.notices.contains(&relist_settled(lot)), "{context}：{:?}", preview.notices);
}

/// 该 lot 的重挂阻断仍归证明类：挡追加额度，不给 notice。
async fn assert_relist_blocked(store: &DatabaseStore, uid: &str, lot: Uuid, context: &str) {
    let preview = preview(store, uid).await;
    assert!(
        preview.blocks.add_funds.contains(&recovery_blocked(lot)),
        "{context}：{:?}",
        preview.blocks.add_funds
    );
    assert!(!preview.notices.contains(&relist_settled(lot)), "{context}");
}

async fn set_recovery(pool: &PgPool, recovery_id: Uuid, assignment: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE public.settlement_recoveries SET {assignment} WHERE id = $1"
    )))
    .bind(recovery_id)
    .run(pool, "改写恢复记录")
    .await;
}

async fn set_payment_error(pool: &PgPool, payment: Uuid, code: &str) {
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments SET last_error_code = $2
         WHERE obligation_id = $1",
    )
    .bind(payment)
    .bind(code)
    .run(pool, "改写付款履约失败码")
    .await;
}

/// X-RC-2 形态 A：已注资的 isekai 成交确认 `equipment_recovered` 后重挂被赛季边界阻断，买方退款按
/// 000173 的放行完成资金转换、寄出并被领取。退款付清前 `lot:*:recovery_blocked` 归证明类（R-N1）；
/// 付清后这笔成交没有未了结的资金事实，只给 notice，不再挡追加额度。随后逐项破坏判据，每项都回到
/// 证明类（R-N2 至 R-N5），还原后判据重新成立。
#[tokio::test]
async fn postgres_funding_preview_releases_relist_block_after_refund_paid() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let recovered = insert_recovered_sale(pool, 7_920_011).await;
    insert_next_draft(pool, 7_920_012, Some(Timestamp::now() - Duration::minutes(1))).await;
    let credential = insert_funding(pool, &recovered).await;
    let recovery_id = recovered.sale.recovery_id;
    let refund = recovered.sale.refund;
    let lot = recovered.lot_id;

    let result = store
        .confirm_recovery(confirmation(
            &recovered.sale,
            RecoveryConfirmationAction::EquipmentRecovered,
        ))
        .await
        .expect("确认 equipment_recovered");
    assert_eq!(result.stage, RecoveryStage::RelistPending);
    let blocked = ("relist_pending".to_owned(), Some("relist_season_closed".to_owned()), true);
    assert_eq!(recovery_row(pool, recovery_id).await, blocked);

    // R-N1：退款尚未付出、已入队时照常归证明类。
    let unpaid = preview(&store, FUNDING_UID).await;
    assert_eq!(mentioning(&unpaid.blocks.add_funds, &[lot]), vec![recovery_blocked(lot)]);
    assert!(!unpaid.notices.contains(&relist_settled(lot)));

    let claim = claim_refund(&store, refund).await;
    let outcome = attempt_refund(&store, &claim, credential).await;
    assert!(
        matches!(outcome, Ok(SettlementInternalCommitOutcome::Committed)),
        "重挂阻断下退款资金转换应提交，实际 {}",
        label(&outcome)
    );
    enqueue_refund(&store, claim, credential, refund).await;
    let queued = preview(&store, FUNDING_UID).await;
    assert_eq!(mentioning(&queued.blocks.add_funds, &[lot]), vec![recovery_blocked(lot)]);
    // 退款在远端寄出并被买家领取（外部结果，SQL 模拟；与 refund_release 的既有用例同形）。
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', proof_kind = 'mooglemail_sent_collected',
             proof_reference = '7920011', proof_digest = decode(repeat('e1', 32), 'hex'),
             proof_observed_at = date_trunc('second', clock_timestamp()),
             completed_at = date_trunc('second', clock_timestamp()),
             claim_token = NULL, claimed_at = NULL, claim_expires_at = NULL
         WHERE obligation_id = $1",
    )
    .bind(refund)
    .run(pool, "退款履约已满足")
    .await;
    assert_eq!(recovery_row(pool, recovery_id).await, blocked, "退款付清不推进恢复记录");

    // 付清后：这笔成交不在任何阻断集合里，notice 列出；恢复记录原样保留。
    // 夹具的收回 Take 投递载荷不带 credits / cod，另有一条与本条无关的 assets_unbounded（按投递 ID）。
    let paid = preview(&store, FUNDING_UID).await;
    assert_eq!(mentioning(&paid.blockers, &[lot]), Vec::<String>::new());
    assert!(paid.notices.contains(&relist_settled(lot)), "{:?}", paid.notices);

    // R-N2：没有放行时刻（升级前存量）。
    set_recovery(pool, recovery_id, "refund_released_at = NULL").await;
    assert_relist_blocked(&store, FUNDING_UID, lot, "没有放行时刻").await;
    set_recovery(pool, recovery_id, "refund_released_at = updated_at").await;
    assert_relist_settled(&store, FUNDING_UID, lot, "还原放行时刻").await;
    // R-N3：其他阻断码表示外部结果或证据未决。
    for code in ["recovery_delivery_failed", "send_unattributed", "cod_delivery_admin_failed"] {
        sqlx::query("UPDATE public.settlement_recoveries SET blocking_code = $2 WHERE id = $1")
            .bind(recovery_id)
            .bind(code)
            .run(pool, "改写阻断码")
            .await;
        assert_relist_blocked(&store, FUNDING_UID, lot, code).await;
    }
    set_recovery(pool, recovery_id, "blocking_code = 'relist_season_closed'").await;
    assert_relist_settled(&store, FUNDING_UID, lot, "还原阻断码").await;
    // R-N4：带人工核对指针。
    sqlx::query(
        "UPDATE public.settlement_recoveries SET manual_reconcile_delivery_id = $2 WHERE id = $1",
    )
    .bind(recovery_id)
    .bind(recovered.take_delivery)
    .run(pool, "写入人工核对指针")
    .await;
    assert_relist_blocked(&store, FUNDING_UID, lot, "带人工核对指针").await;
    set_recovery(pool, recovery_id, "manual_reconcile_delivery_id = NULL").await;
    assert_relist_settled(&store, FUNDING_UID, lot, "清除人工核对指针").await;
    // R-N5：没有在库证明（四个证明列同空同有）。
    let custody: (String, String, Vec<u8>, Timestamp) = sqlx::query_as(
        "SELECT custody_proof_kind, custody_proof_reference, custody_proof_digest,
                custody_proof_observed_at
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(recovery_id)
    .one(pool, "读取在库证明")
    .await;
    set_recovery(
        pool,
        recovery_id,
        "custody_proof_kind = NULL, custody_proof_reference = NULL, custody_proof_digest = NULL,
         custody_proof_observed_at = NULL",
    )
    .await;
    assert_relist_blocked(&store, FUNDING_UID, lot, "没有在库证明").await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET custody_proof_kind = $2, custody_proof_reference = $3, custody_proof_digest = $4,
             custody_proof_observed_at = $5
         WHERE id = $1",
    )
    .bind(recovery_id)
    .bind(&custody.0)
    .bind(&custody.1)
    .bind(custody.2.as_slice())
    .bind(custody.3)
    .run(pool, "还原在库证明")
    .await;
    assert_relist_settled(&store, FUNDING_UID, lot, "还原在库证明").await;
    assert_eq!(recovery_row(pool, recovery_id).await, blocked);

    // 恢复记录仍没有系统内出口：到期重挂与退款收口都不触碰它，预览只读、不改它。
    let later = Timestamp::now() + Duration::days(1);
    assert_eq!(
        store.advance_due_relist(later, Duration::minutes(5)).await.expect("到期重挂"),
        None
    );
    assert_eq!(store.complete_due_refund(later).await.expect("退款收口扫描"), None);
    assert_eq!(recovery_row(pool, recovery_id).await, blocked);

    store.postgres_pool().close().await;
}

/// X-RC-2 形态 B：isekai 载体付款被退回、Admin 确认 `cancelled` 撤销成交后，重挂被赛季边界阻断。
/// 原付款、交付与卖方货款都已由同一恢复处置收口，退款从未激活，没有任何资金义务：只给 notice。
/// 付款失败码换成普通失败、退款义务变成就绪（R-N10）各自回到证明类。
#[tokio::test]
async fn postgres_funding_preview_releases_relist_block_after_cancellation() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let sale = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "isekai",
            sequence: 7_920_021,
            cod_return_count: 1,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    insert_next_draft(pool, 7_920_022, Some(Timestamp::now() - Duration::minutes(1))).await;

    let result = store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Cancelled))
        .await
        .expect("确认 cancelled");
    assert_eq!(result.stage, RecoveryStage::RelistPending);
    assert_eq!(
        recovery_row(pool, sale.recovery_id).await,
        ("relist_pending".to_owned(), Some("relist_season_closed".to_owned()), false),
        "cancelled 的重挂阻断不写退款放行时刻"
    );
    let handoff = sale.handoff.expect("isekai 交付义务");
    for (obligation, code) in [
        (sale.payment, "recovery_cancelled"),
        (handoff, "recovery_sale_voided"),
        (sale.seller, "recovery_sale_voided"),
    ] {
        assert_eq!(
            fulfillment(pool, obligation).await,
            ("failed".to_owned(), Some(code.to_owned()))
        );
    }

    let after = preview(&store, OPENING_UID).await;
    assert_eq!(
        mentioning(&after.blockers, &[sale.lot_id, sale.payment_delivery]),
        Vec::<String>::new()
    );
    assert!(after.notices.contains(&relist_settled(sale.lot_id)), "{:?}", after.notices);
    assert_eq!(after.collection_reserve, 0);

    // R-N10：付款不再是恢复收口的精确事实。
    set_payment_error(pool, sale.payment, "send_rejected").await;
    assert_relist_blocked(&store, OPENING_UID, sale.lot_id, "付款换成普通失败").await;
    set_payment_error(pool, sale.payment, "recovery_cancelled").await;
    assert_relist_settled(&store, OPENING_UID, sale.lot_id, "还原付款失败码").await;
    // R-N10：退款义务已就绪说明买家付过款，不属于这个形态。义务与履约的或有标记同事务一起改
    // （000110 的延迟一致性约束）。
    let mut transaction = pool.begin().await.expect("开启退款激活事务");
    sqlx::query("UPDATE public.settlement_obligations SET business_state = 'ready' WHERE id = $1")
        .bind(sale.refund)
        .run(&mut *transaction, "退款义务就绪")
        .await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments SET dormant = false
         WHERE obligation_id = $1",
    )
    .bind(sale.refund)
    .run(&mut *transaction, "退款履约激活")
    .await;
    transaction.commit().await.expect("提交退款激活");
    assert_relist_blocked(&store, OPENING_UID, sale.lot_id, "退款义务已就绪").await;

    store.postgres_pool().close().await;
}

/// 预览读取的原付款投递与履约列：状态、失败码、是否有寄出时刻、COD 面额，以及履约状态与失败码。
async fn payment_dispatch(
    pool: &PgPool,
    delivery: Uuid,
    payment: Uuid,
) -> (String, Option<String>, bool, i64, String, Option<String>) {
    sqlx::query_as(
        "SELECT d.status, d.failure_code, d.sending_at IS NOT NULL, (d.payload->>'cod')::bigint,
                f.execution_state, f.last_error_code
         FROM public.deliveries AS d
         JOIN public.settlement_obligation_fulfillments AS f ON f.delivery_id = d.id
         WHERE d.id = $1 AND f.obligation_id = $2",
    )
    .bind(delivery)
    .bind(payment)
    .one(pool, "读取原付款派发")
    .await
}

/// 原付款投递当前 fence 上的 Admin 判失败事实：`admin_failed` 处置的失败码，以及投递结果里的处置标记。
async fn admin_judgement(pool: &PgPool, delivery: Uuid) -> Vec<(Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT disposition.reason_code, delivery.result_metadata->>'resolution'
         FROM public.delivery_dispositions AS disposition
         JOIN public.deliveries AS delivery
           ON delivery.id = disposition.delivery_id
          AND delivery.fencing_version = disposition.fencing_version
         WHERE disposition.delivery_id = $1 AND disposition.kind = 'admin_failed'",
    )
    .bind(delivery)
    .all(pool, "读取 Admin 判失败事实")
    .await
}

/// 生产的 `ReconcileFailed` 与投递、履约改写同事务写下命令账本与当前 fence 上的 `admin_failed` 处置；
/// `mark_payment_admin_failed` 只改了投递与履约，这里补上这两行，使夹具与生产写出的事实一致。
async fn record_admin_judgement(pool: &PgPool, delivery: Uuid) {
    let command = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.delivery_admin_commands
            (command_id, command_kind, request_digest, delivery_id, result_payload)
         VALUES ($1, 'reconcile', decode(repeat('b7', 32), 'hex'), $2, '{}'::jsonb)",
    )
    .bind(command)
    .bind(delivery)
    .run(pool, "写入 Admin 对账命令")
    .await;
    sqlx::query(
        "INSERT INTO public.delivery_dispositions
            (delivery_id, fencing_version, kind, admin_command_id, actor_source, actor_id,
             reason_code, resolves_alert, detail)
         SELECT id, fencing_version, 'admin_failed', $2, 'admin', 'admin', failure_code, true,
                '{\"admin_action\": \"reconcile_failed\", \"status\": \"failed\"}'::jsonb
         FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery)
    .bind(command)
    .run(pool, "写入 Admin 判失败处置")
    .await;
}

/// Admin 判失败之后，预览对原付款派发报出的四条阻断（前三条证明类，最后一条在途收款类）。
fn admin_failed_blockers(lot: Uuid, delivery: Uuid) -> Vec<String> {
    vec![
        format!("delivery:\"{delivery}\":failed_assets_unproven"),
        format!("delivery:\"{delivery}\":outcome_unknown"),
        format!("lot:\"{lot}\":payment_collection_unclosed"),
        format!("lot:\"{lot}\":payment_state:unproven"),
    ]
}

/// 只判失败、恢复记录尚未确认（F-N1），经生产端口到达：原 COD 结果未知 → Admin `ReconcileFailed` →
/// 买家退回 → Bot 取回。没有恢复来源的收口处置，预览照常报四条阻断并把 COD 面额计入收款预留；下一条
/// 用例在等价事实上走 Admin 确认。两条用例里预览读取的投递与履约列逐项相同。
///
/// SQL 只用于：成交与结算夹具、卖方货款与买方退款的待发履约行（生产结算会写，本夹具没有）、
/// 取回投递在远端成功这一外部结果（`reclaim_in_order` 内）。
#[tokio::test]
async fn postgres_funding_preview_reports_admin_failed_cod_reached_through_production_ports() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let case = send_cod_with_unknown_outcome(&store, 7_920_031).await;
    reconcile_failed(&store, case.delivery_id, "verified_not_sent").await;
    record_return(&store, &case).await;
    reclaim_in_order(&store, &[&case]).await;
    for obligation in [case.sale.seller_obligation, case.sale.refund_obligation] {
        sqlx::query(
            "INSERT INTO public.settlement_obligation_fulfillments
                (obligation_id, execution_state, dispatch_world, delivery_operation, dormant)
             VALUES ($1, 'pending', 'main', 'send', $2)",
        )
        .bind(obligation)
        .bind(obligation == case.sale.refund_obligation)
        .run(pool, "写入尚未开始的履约")
        .await;
    }

    assert_eq!(
        payment_dispatch(pool, case.delivery_id, case.sale.payment_obligation).await,
        (
            "failed".to_owned(),
            Some("verified_not_sent".to_owned()),
            true,
            100,
            "failed".to_owned(),
            Some("verified_not_sent".to_owned())
        )
    );
    assert_eq!(
        admin_judgement(pool, case.delivery_id).await,
        vec![(Some("verified_not_sent".to_owned()), Some("admin_reconciled_failed".to_owned()))]
    );
    let reached = preview(&store, OPENING_UID).await;
    assert_eq!(
        mentioning(&reached.blockers, &[case.sale.lot_id, case.delivery_id]),
        admin_failed_blockers(case.sale.lot_id, case.delivery_id)
    );
    assert_eq!(reached.collection_reserve, 100);

    store.postgres_pool().close().await;
}

/// Admin 判失败后的终态夹具：守卫禁止在恢复接管退件之后再经生产端口判失败，而确认要求的成交夹具
/// 是退件已被接管的形态，所以沿用 `cod_admin_failed` 的 SQL 写法，并补上同事务的命令账本与
/// `admin_failed` 处置（上一条用例证明生产端口写出的事实与之相同）。
async fn judge_payment_failed(pool: &PgPool, sale: &Sale) {
    mark_payment_admin_failed(pool, sale).await;
    record_admin_judgement(pool, sale.payment_delivery).await;
    assert_eq!(
        admin_judgement(pool, sale.payment_delivery).await,
        vec![(Some("verified_not_sent".to_owned()), Some("admin_reconciled_failed".to_owned()))]
    );
}

/// 原付款投递当前 fence 上来源为该恢复记录的 `cod_returned` 处置的原因码。
async fn closure_reasons(pool: &PgPool, sale: &Sale) -> Vec<Option<String>> {
    sqlx::query_scalar(
        "SELECT disposition.reason_code
         FROM public.delivery_dispositions AS disposition
         JOIN public.deliveries AS delivery
           ON delivery.id = disposition.delivery_id
          AND delivery.fencing_version = disposition.fencing_version
         WHERE disposition.delivery_id = $1 AND disposition.kind = 'cod_returned'
           AND disposition.settlement_recovery_id = $2",
    )
    .bind(sale.payment_delivery)
    .bind(sale.recovery_id)
    .all(pool, "读取收口处置")
    .await
}

/// 预览 `facts.deliveries` 里该投递的一个判定列。
fn delivery_fact(preview: &FundingPreview, delivery: Uuid, column: &str) -> serde_json::Value {
    let id = delivery.to_string();
    preview.facts["deliveries"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id.as_str()))
        .map(|row| row[column].clone())
        .expect("facts.deliveries 含该投递")
}

/// 预览为该 lot 计入的收款预留面额（没有预留条目为 0）。
fn reserved(preview: &FundingPreview, lot: Uuid) -> i64 {
    preview
        .collection_reserve_lots
        .iter()
        .filter(|item| item.lot_id == lot)
        .map(|item| item.face_amount)
        .sum()
}

/// 数据库以给定 SQLSTATE 拒绝这条语句。
async fn assert_rejected(
    query: sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
    pool: &PgPool,
    code: &str,
    context: &str,
) {
    let error = query.execute(pool).await.expect_err(context);
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some(code),
        "{context}：{error}"
    );
}

/// X-FD-1：已达退回上限、拉黑已完成、原 COD 被 Admin 判失败的成交，由 Admin 确认 `reclaimed` 收口。
/// 确认在原付款投递当前 fence 上追加来源为本恢复记录的 `cod_returned` 处置，付款履约保留人工失败码；
/// 预览按这两条只追加事实认收口：付款、原投递的结果与资产不再报阻断，COD 面额不再计入收款预留。
/// 确认前四条阻断都在（F-N1）。
///
/// 收口后 fence 与处置来源由 000130 的触发器冻结（F-N2、F-N3 的形态建不出来，这里断言数据库拒绝）；
/// 履约失败码与投递失败码不同（F-N5）、投递被改成 `succeeded`（F-N6，生产没有这条路径，防御性反例，
/// 只用 SQL 改状态、不动 fence）各自回到阻断；`succeeded` 又保留失败码的形态由表约束拒绝。
#[tokio::test]
async fn postgres_funding_preview_closes_admin_failed_cod_after_reclaim_confirmation() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_920_041).await;
    judge_payment_failed(pool, &sale).await;
    let ids = [sale.lot_id, sale.payment_delivery];
    let dispatch = payment_dispatch(pool, sale.payment_delivery, sale.payment).await;
    assert_eq!(
        dispatch,
        (
            "failed".to_owned(),
            Some("verified_not_sent".to_owned()),
            true,
            100,
            "failed".to_owned(),
            Some("verified_not_sent".to_owned())
        )
    );
    let expected = admin_failed_blockers(sale.lot_id, sale.payment_delivery);
    let before = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&before.blockers, &ids), expected);
    assert_eq!(before.collection_reserve, 100);
    assert_eq!(
        delivery_fact(&before, sale.payment_delivery, "admin_failed_recovery_closed"),
        false
    );

    let confirmed = store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Reclaimed))
        .await
        .expect("Admin 确认 reclaimed");
    assert_eq!(confirmed.resolution, "reclaimed");
    assert_eq!(
        payment_dispatch(pool, sale.payment_delivery, sale.payment).await,
        dispatch,
        "确认不改写人工判定"
    );
    assert_eq!(
        admin_judgement(pool, sale.payment_delivery).await,
        vec![(Some("verified_not_sent".to_owned()), Some("admin_reconciled_failed".to_owned()))],
        "确认不推进 fence"
    );
    assert_eq!(
        fulfillment(pool, sale.seller).await,
        ("failed".to_owned(), Some("recovery_sale_voided".to_owned()))
    );
    assert_eq!(closure_reasons(pool, &sale).await, vec![Some("recovery_reclaimed".to_owned())]);

    let after = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&after.blockers, &ids), Vec::<String>::new());
    assert_eq!(after.collection_reserve, 0, "已撤销成交的 COD 面额不再计入收款预留");
    assert!(after.collection_reserve_lots.is_empty());
    assert_eq!(after.cash_floor.add_funds_base, 0);
    assert_eq!(delivery_fact(&after, sale.payment_delivery, "admin_failed_recovery_closed"), true);
    assert_ne!(after.digest, before.digest, "判定列进入 facts，摘要随之改变");

    // F-N2：收口后投递 fence 不可推进（000130），处置不会落到旧 fence 上。
    assert_rejected(
        sqlx::query(
            "UPDATE public.deliveries SET fencing_version = fencing_version + 1 WHERE id = $1",
        )
        .bind(sale.payment_delivery),
        pool,
        "55000",
        "已有 cod_returned 处置的投递不可推进 fence",
    )
    .await;
    // F-N3：另一条恢复记录的 cod_returned 处置插不进这条投递（000130）。
    let other = exhausted_sale(pool, "main", 7_920_042).await;
    assert_rejected(
        sqlx::query(
            "INSERT INTO public.delivery_dispositions
                (delivery_id, fencing_version, kind, settlement_recovery_id, actor_source,
                 actor_id, reason_code, resolves_alert)
             SELECT id, fencing_version, 'cod_returned', $2, 'admin', 'admin',
                    'recovery_reclaimed', true
             FROM public.deliveries WHERE id = $1",
        )
        .bind(sale.payment_delivery)
        .bind(other.recovery_id),
        pool,
        "23514",
        "cod_returned 处置必须来自该投递付款义务的恢复记录",
    )
    .await;

    // F-N5：履约的失败不是人工判定写下的那一个。
    set_payment_error(pool, sale.payment, "send_rejected").await;
    let mismatched = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&mismatched.blockers, &ids), expected, "履约失败码与投递失败码不同");
    assert_eq!(reserved(&mismatched, sale.lot_id), 100);
    set_payment_error(pool, sale.payment, "verified_not_sent").await;
    assert_eq!(
        mentioning(&preview(&store, OPENING_UID).await.blockers, &ids),
        Vec::<String>::new()
    );

    // 投递状态条件：`succeeded` 又保留失败码的形态建不出来（deliveries_check4）。
    assert_rejected(
        sqlx::query("UPDATE public.deliveries SET status = 'succeeded' WHERE id = $1")
            .bind(sale.payment_delivery),
        pool,
        "23514",
        "succeeded 的投递不能保留失败码",
    )
    .await;
    // 防御性反例：`manual_reconcile` 可以保留失败码（000002 的约束允许），其余收口事实原样，只有
    // 投递状态不成立。生产没有把已收口投递改回结果未知的路径；这里钉住状态条件本身：投递停在结果
    // 未知时不得只凭履约 failed 认付款收口。`failed_assets_unproven` 只对 failed 的投递报。
    sqlx::query("UPDATE public.deliveries SET status = 'manual_reconcile' WHERE id = $1")
        .bind(sale.payment_delivery)
        .run(pool, "投递改成 manual_reconcile，保留失败码")
        .await;
    let unknown = preview(&store, OPENING_UID).await;
    assert_eq!(
        mentioning(&unknown.blockers, &ids),
        vec![expected[1].clone(), expected[2].clone(), expected[3].clone()],
        "投递停在结果未知"
    );
    assert_eq!(reserved(&unknown, sale.lot_id), 100);
    assert_eq!(
        delivery_fact(&unknown, sale.payment_delivery, "admin_failed_recovery_closed"),
        false
    );
    sqlx::query("UPDATE public.deliveries SET status = 'failed' WHERE id = $1")
        .bind(sale.payment_delivery)
        .run(pool, "还原投递状态")
        .await;
    let restored = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&restored.blockers, &ids), Vec::<String>::new());
    assert_eq!(reserved(&restored, sale.lot_id), 0);
    assert_eq!(
        delivery_fact(&restored, sale.payment_delivery, "admin_failed_recovery_closed"),
        true
    );
    // F-N6（防御性）：投递不再是 failed 时判据失效，付款重新按未收口的在途收款处理。
    sqlx::query(
        "UPDATE public.deliveries SET status = 'succeeded', failure_code = NULL WHERE id = $1",
    )
    .bind(sale.payment_delivery)
    .run(pool, "投递改成 succeeded")
    .await;
    let corrected = preview(&store, OPENING_UID).await;
    assert_eq!(
        mentioning(&corrected.blockers, &ids),
        vec![expected[2].clone(), expected[3].clone()],
        "投递已不是 failed"
    );
    assert_eq!(reserved(&corrected, sale.lot_id), 100);
    sqlx::query(
        "UPDATE public.deliveries SET status = 'failed', failure_code = 'verified_not_sent'
         WHERE id = $1",
    )
    .bind(sale.payment_delivery)
    .run(pool, "还原投递状态")
    .await;

    // 之后的重挂推进（这里没有草稿目标，只推迟）不改变预览。
    let relist = store
        .advance_due_relist(Timestamp::now() + Duration::minutes(2), Duration::minutes(5))
        .await
        .expect("到期重挂")
        .expect("应领取到待重挂的记录");
    assert_eq!(relist.recovery_id.as_uuid(), sale.recovery_id);
    let later = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&later.blockers, &ids), Vec::<String>::new());
    assert_eq!(reserved(&later, sale.lot_id), 0);

    store.postgres_pool().close().await;
}

/// X-FD-1 的 isekai 支：载体付款被 Admin 判失败后确认 `cancelled`，成交自身的四条阻断同样收口
/// （原因码 `recovery_cancelled`）。仅限预览 UID 没有资金账户：账户存在时载体的 1C 占用停在
/// `unknown`，账户级阻断仍在，见下一条用例。
#[tokio::test]
async fn postgres_funding_preview_closes_admin_failed_carrier_after_cancellation() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "isekai",
            sequence: 7_920_051,
            cod_return_count: 1,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    judge_payment_failed(pool, &sale).await;
    let ids = [sale.lot_id, sale.payment_delivery];
    // 载体 COD 面额（100）与付款义务（100 + 载体 1）不符，在途收款归证明类；四条阻断同名。
    let before = preview(&store, OPENING_UID).await;
    for blocker in admin_failed_blockers(sale.lot_id, sale.payment_delivery) {
        assert!(before.blocks.add_funds.contains(&blocker), "{blocker}：{:?}", before.blockers);
    }

    let confirmed = store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Cancelled))
        .await
        .expect("Admin 确认 cancelled");
    assert_eq!(confirmed.resolution, "cancelled");
    assert_eq!(
        fulfillment(pool, sale.payment).await,
        ("failed".to_owned(), Some("verified_not_sent".to_owned())),
        "已判失败的付款履约不被改写"
    );
    assert_eq!(closure_reasons(pool, &sale).await, vec![Some("recovery_cancelled".to_owned())]);

    let after = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&after.blockers, &ids), Vec::<String>::new());
    assert_eq!(after.collection_reserve, 0);

    store.postgres_pool().close().await;
}

/// 有资金账户的预览 UID（载体的 1C 只在账户存在时占用分配）。
const CARRIER_UID: &str = "7654399";

/// 现状（既有缺口，本修复不处理）：本 UID 已有账户时，isekai 付款载体的 1C 在发送前占用 `carrier`
/// 用途的分配，发送结果未知后分配停在 `unknown`。Admin 判失败与确认 `cancelled` 都不改这笔占用，
/// 也没有命令能释放它（释放未寄出占用与退件返还只接受 `seller` / `refund` 用途）：成交自身的四条
/// 阻断收口后，预览仍报结构类 `funding_outcome_unknown`，开户、追加额度与零额复核都被挡。
///
/// 账户与 `unknown` 占用用直接 SQL 写入：夹具成交不经发送调度。生产经资金门与发送失败回调写出同一
/// 行形态，由 `postgres_funds_reconcile_zero_reverify_stays_blocked_by_unknown_allocation` 断言。
#[tokio::test]
async fn postgres_funding_preview_keeps_unknown_carrier_allocation_blocking_after_cancellation() {
    const STRUCTURAL: &str = "funding_outcome_unknown";
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "isekai",
            sequence: 7_920_057,
            cod_return_count: 1,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, state_version)
         VALUES ($1, 'ready', 1)",
    )
    .bind(CARRIER_UID)
    .run(pool, "写入资金账户")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_funding_allocations
            (id, uid, purpose, lot_id, obligation_id, amount, state, delivery_id)
         VALUES (gen_random_uuid(), $1, 'carrier', $2, $3, 1, 'unknown', $4)",
    )
    .bind(CARRIER_UID)
    .bind(sale.lot_id)
    .bind(sale.payment)
    .bind(sale.payment_delivery)
    .run(pool, "写入结果未知的载体占用")
    .await;
    judge_payment_failed(pool, &sale).await;
    let ids = [sale.lot_id, sale.payment_delivery];
    // 确认前成交自身的阻断在（账户存在时载体现金按账户内处理，条目与无账户视角不尽相同）。
    let before = preview(&store, CARRIER_UID).await;
    for suffix in ["payment_state:unproven", "outcome_unknown"] {
        assert!(
            mentioning(&before.blocks.add_funds, &ids).iter().any(|item| item.ends_with(suffix)),
            "{suffix}：{:?}",
            before.blockers
        );
    }
    assert!(before.blocks.reverify.contains(&STRUCTURAL.to_owned()));

    store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Cancelled))
        .await
        .expect("Admin 确认 cancelled");
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM public.settlement_funding_allocations
         WHERE uid = $1 AND purpose = 'carrier' AND delivery_id = $2",
    )
    .bind(CARRIER_UID)
    .bind(sale.payment_delivery)
    .all(pool, "读取载体占用")
    .await;
    assert_eq!(states, ["unknown"], "确认不改载体占用");

    let after = preview(&store, CARRIER_UID).await;
    assert_eq!(mentioning(&after.blockers, &ids), Vec::<String>::new(), "成交自身的阻断已收口");
    for (intent, blocked) in [
        ("开户", &after.blockers),
        ("追加额度", &after.blocks.add_funds),
        ("零额复核", &after.blocks.reverify),
    ] {
        assert!(blocked.contains(&STRUCTURAL.to_owned()), "{intent}：{blocked:?}");
    }

    store.postgres_pool().close().await;
}

/// 反例（F-N5）：投递与履约被写成判失败的样子，但当前 fence 上没有 `admin_failed` 处置（没有人工
/// 判定的只追加事实）。Admin 确认 `reclaimed` 照常成功，预览不认收口，四条阻断与预留都在。
#[tokio::test]
async fn postgres_funding_preview_keeps_failed_cod_without_admin_judgement_blocked() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_920_061).await;
    mark_payment_admin_failed(pool, &sale).await;
    assert!(admin_judgement(pool, sale.payment_delivery).await.is_empty());
    store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Reclaimed))
        .await
        .expect("Admin 确认 reclaimed");
    assert_eq!(closure_reasons(pool, &sale).await, vec![Some("recovery_reclaimed".to_owned())]);

    let after = preview(&store, OPENING_UID).await;
    assert_eq!(
        mentioning(&after.blockers, &[sale.lot_id, sale.payment_delivery]),
        admin_failed_blockers(sale.lot_id, sale.payment_delivery)
    );
    assert_eq!(after.collection_reserve, 100);

    store.postgres_pool().close().await;
}

/// 反例：Admin 判失败写在旧 fence 上。判失败之后投递被重新排队（fence 推进）、在新 fence 上再次
/// 失败，之后才由 Admin 确认 `reclaimed`：收口处置落在新 fence，人工判定的只追加事实留在旧 fence。
/// 当前 fence 上的失败不是人工判定的那一次，预览不认收口，四条阻断与预留都在。
///
/// fence 推进用 SQL 模拟（生产是 Admin 重试后发送再次失败，投递与履约仍同码），必须在确认之前：
/// 收口之后 000130 冻结 fence。
#[tokio::test]
async fn postgres_funding_preview_keeps_admin_judgement_on_superseded_fence_blocked() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_920_111).await;
    judge_payment_failed(pool, &sale).await;
    sqlx::query("UPDATE public.deliveries SET fencing_version = fencing_version + 1 WHERE id = $1")
        .bind(sale.payment_delivery)
        .run(pool, "判失败之后投递 fence 推进")
        .await;
    assert!(
        admin_judgement(pool, sale.payment_delivery).await.is_empty(),
        "admin_failed 处置留在旧 fence"
    );
    let judged_fences: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.delivery_dispositions
         WHERE delivery_id = $1 AND kind = 'admin_failed'",
    )
    .bind(sale.payment_delivery)
    .one(pool, "读取 admin_failed 处置")
    .await;
    assert_eq!(judged_fences, 1);

    store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Reclaimed))
        .await
        .expect("Admin 确认 reclaimed");
    assert_eq!(closure_reasons(pool, &sale).await, vec![Some("recovery_reclaimed".to_owned())]);
    assert_eq!(
        payment_dispatch(pool, sale.payment_delivery, sale.payment).await,
        (
            "failed".to_owned(),
            Some("verified_not_sent".to_owned()),
            true,
            100,
            "failed".to_owned(),
            Some("verified_not_sent".to_owned())
        ),
        "投递与履约仍同码，只有判定所在 fence 不同"
    );

    let after = preview(&store, OPENING_UID).await;
    assert_eq!(
        mentioning(&after.blockers, &[sale.lot_id, sale.payment_delivery]),
        admin_failed_blockers(sale.lot_id, sale.payment_delivery)
    );
    assert_eq!(delivery_fact(&after, sale.payment_delivery, "admin_failed_recovery_closed"), false);
    assert_eq!(reserved(&after, sale.lot_id), 100);

    store.postgres_pool().close().await;
}

/// 反例（F-N7）：未达退回上限的成交，原 COD 被 Admin 判失败之后才收到退件，推进写下
/// `cod_delivery_admin_failed`。这一支没有出口也没有收口处置：`recovery_blocked`（证明类）与四条
/// 阻断、收款预留都在。全程生产端口；SQL 只用于成交夹具与尚未开始的卖方货款、买方退款履约行。
#[tokio::test]
async fn postgres_funding_preview_keeps_admin_failed_cod_below_return_limit_blocked() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let case = send_cod_with_unknown_outcome(&store, 7_920_071).await;
    reconcile_failed(&store, case.delivery_id, "verified_not_sent").await;
    record_return(&store, &case).await;
    reclaim_in_order(&store, &[&case]).await;
    for obligation in [case.sale.seller_obligation, case.sale.refund_obligation] {
        sqlx::query(
            "INSERT INTO public.settlement_obligation_fulfillments
                (obligation_id, execution_state, dispatch_world, delivery_operation, dormant)
             VALUES ($1, 'pending', 'main', 'send', $2)",
        )
        .bind(obligation)
        .bind(obligation == case.sale.refund_obligation)
        .run(pool, "写入尚未开始的履约")
        .await;
    }
    let blocked = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("推进 COD 退回")
        .expect("应领取到被判失败的记录");
    assert_eq!(blocked.recovery_id.as_uuid(), case.recovery_id);
    let code: Option<String> =
        sqlx::query_scalar("SELECT blocking_code FROM public.settlement_recoveries WHERE id = $1")
            .bind(case.recovery_id)
            .one(pool, "读取阻断码")
            .await;
    assert_eq!(code.as_deref(), Some("cod_delivery_admin_failed"));

    let after = preview(&store, OPENING_UID).await;
    let mut expected = admin_failed_blockers(case.sale.lot_id, case.delivery_id);
    expected.push(recovery_blocked(case.sale.lot_id));
    expected.sort();
    assert_eq!(mentioning(&after.blockers, &[case.sale.lot_id, case.delivery_id]), expected);
    let mut proof = expected.clone();
    proof.retain(|item| !item.ends_with(":payment_collection_unclosed"));
    assert_eq!(mentioning(&after.blocks.add_funds, &[case.sale.lot_id, case.delivery_id]), proof);
    assert_eq!(after.collection_reserve, 100);

    store.postgres_pool().close().await;
}

/// 把夹具的原付款投递与履约写成“结果未知、没有人判失败”：投递与履约都停在 `manual_reconcile`
/// （外部结果，SQL 模拟；与 recovery_returns 的既有写法同形）。
async fn mark_payment_outcome_unknown(pool: &PgPool, sale: &Sale) {
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'manual_reconcile', last_error_code = 'send_outcome_unknown',
             completed_at = clock_timestamp()
         WHERE obligation_id = $1",
    )
    .bind(sale.payment)
    .run(pool, "履约置为 manual_reconcile")
    .await;
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'manual_reconcile', failure_code = 'send_outcome_unknown',
             external_reference = NULL, completed_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(sale.payment_delivery)
    .run(pool, "投递置为 manual_reconcile")
    .await;
}

/// 结果未知的原付款在收口前的三条阻断（前两条证明类，最后一条在途收款类）。
fn unknown_outcome_blockers(lot: Uuid, delivery: Uuid) -> Vec<String> {
    vec![
        format!("delivery:\"{delivery}\":outcome_unknown"),
        format!("lot:\"{lot}\":payment_collection_unclosed"),
        format!("lot:\"{lot}\":payment_state:unproven"),
    ]
}

/// 原 COD 停在 `manual_reconcile`、没有人判失败，退件被消费并取回后由 Admin 确认 `reclaimed`：履约
/// 改为 `failed/recovery_reclaimed`，投递状态不变。收口前只有 `manual_reconcile`、没有处置，照常
/// 报结果未知（反例）；收口后原投递当前 fence 上有来源为本恢复记录、原因码与履约失败码相同的处置，
/// 不再报；履约失败码与处置原因码不同、resolution 与原因码不对应时各自回到阻断。`sending` 从不放行
/// 由预览的单元测试覆盖。
#[tokio::test]
async fn postgres_funding_preview_closes_unknown_outcome_cod_after_reclaim_confirmation() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_920_081).await;
    mark_payment_outcome_unknown(pool, &sale).await;
    let ids = [sale.lot_id, sale.payment_delivery];
    let expected = unknown_outcome_blockers(sale.lot_id, sale.payment_delivery);
    let before = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&before.blockers, &ids), expected);

    store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Reclaimed))
        .await
        .expect("Admin 确认 reclaimed");
    assert_eq!(
        payment_dispatch(pool, sale.payment_delivery, sale.payment).await,
        (
            "manual_reconcile".to_owned(),
            Some("send_outcome_unknown".to_owned()),
            true,
            100,
            "failed".to_owned(),
            Some("recovery_reclaimed".to_owned())
        ),
        "收口只改履约，不改投递"
    );
    assert_eq!(closure_reasons(pool, &sale).await, vec![Some("recovery_reclaimed".to_owned())]);

    let after = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&after.blockers, &ids), Vec::<String>::new());
    assert_eq!(after.collection_reserve, 0);
    assert_eq!(
        delivery_fact(&after, sale.payment_delivery, "manual_reconcile_recovery_closed"),
        true
    );

    // 履约失败码与处置原因码不同：不是这次收口写下的失败。
    set_payment_error(pool, sale.payment, "send_rejected").await;
    let mismatched = preview(&store, OPENING_UID).await;
    assert_eq!(mentioning(&mismatched.blockers, &ids), expected);
    set_payment_error(pool, sale.payment, "recovery_reclaimed").await;

    // resolution 与处置原因码不对应（防御性：生产由同一事务写入两者，这里只用 SQL 改 resolution，
    // 数据库不拒绝）：付款义务仍由精确收口事实认定，原投递的结果未知不再算已由这次收口给出。
    set_recovery(pool, sale.recovery_id, "resolution = 'cancelled'").await;
    let unmatched = preview(&store, OPENING_UID).await;
    assert_eq!(
        mentioning(&unmatched.blockers, &ids),
        vec![expected[0].clone()],
        "resolution 与原因码不对应"
    );
    assert_eq!(
        delivery_fact(&unmatched, sale.payment_delivery, "manual_reconcile_recovery_closed"),
        false
    );
    set_recovery(pool, sale.recovery_id, "resolution = 'reclaimed'").await;

    assert_eq!(
        mentioning(&preview(&store, OPENING_UID).await.blockers, &ids),
        Vec::<String>::new()
    );

    store.postgres_pool().close().await;
}

/// 原 COD 停在 `manual_reconcile`、达到退回上限后由 Worker 自动退回卖家：履约
/// `failed/cod_returned_three_times`，处置原因码相同，resolution 为
/// `returned_after_three_cod_returns`，投递状态不变，预览不再报结果未知。
///
/// 反例：另一笔成交的投递同样停在 `manual_reconcile`、履约失败码相符，但没有任何处置，照常阻断。
#[tokio::test]
async fn postgres_funding_preview_closes_unknown_outcome_cod_after_return_limit() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_920_091).await;
    mark_payment_outcome_unknown(pool, &sale).await;
    let advance = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("推进 COD 退回")
        .expect("达到上限的退回必须推进");
    assert_eq!(advance.recovery_id.as_uuid(), sale.recovery_id);
    assert_eq!(advance.resolution.as_deref(), Some("returned_after_three_cod_returns"));
    assert_eq!(
        payment_dispatch(pool, sale.payment_delivery, sale.payment).await,
        (
            "manual_reconcile".to_owned(),
            Some("send_outcome_unknown".to_owned()),
            true,
            100,
            "failed".to_owned(),
            Some("cod_returned_three_times".to_owned())
        )
    );
    assert_eq!(
        closure_reasons(pool, &sale).await,
        vec![Some("cod_returned_three_times".to_owned())]
    );

    let forged = exhausted_sale(pool, "main", 7_920_092).await;
    mark_payment_outcome_unknown(pool, &forged).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'failed', last_error_code = 'cod_returned_three_times'
         WHERE obligation_id = $1",
    )
    .bind(forged.payment)
    .run(pool, "只改履约失败码")
    .await;

    let after = preview(&store, OPENING_UID).await;
    let closed = mentioning(&after.blockers, &[sale.payment_delivery]);
    assert_eq!(closed, Vec::<String>::new());
    for suffix in [":payment_state:unproven", ":payment_collection_unclosed"] {
        assert!(
            !after.blockers.contains(&format!("lot:\"{}\"{suffix}", sale.lot_id)),
            "{suffix}：{:?}",
            after.blockers
        );
    }
    assert_eq!(
        mentioning(&after.blockers, &[forged.lot_id, forged.payment_delivery]),
        unknown_outcome_blockers(forged.lot_id, forged.payment_delivery),
        "没有处置的同码失败不是收口"
    );

    store.postgres_pool().close().await;
}

/// 反例（F-N4）：投递带着 `admin_failed` 处置，但成交是按退回上限自动退回卖家收口的（处置原因码
/// `cod_returned_three_times`，不在 Admin 确认的两种之内）。Admin 判失败的收口判据不成立，原投递
/// 的结果未知与资产不明照常阻断。付款履约的失败码用 SQL 写成恢复流程自己的终态码，否则推进不会
/// 把被判失败的记录退回卖家。
#[tokio::test]
async fn postgres_funding_preview_keeps_admin_failed_delivery_closed_by_return_limit_blocked() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_920_101).await;
    mark_payment_admin_failed(pool, &sale).await;
    sqlx::query(
        "UPDATE public.deliveries SET failure_code = 'cod_returned_three_times' WHERE id = $1",
    )
    .bind(sale.payment_delivery)
    .run(pool, "投递失败码写成终态码")
    .await;
    set_payment_error(pool, sale.payment, "cod_returned_three_times").await;
    record_admin_judgement(pool, sale.payment_delivery).await;
    let advance = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("推进 COD 退回")
        .expect("达到上限的退回必须推进");
    assert_eq!(advance.resolution.as_deref(), Some("returned_after_three_cod_returns"));
    assert_eq!(
        closure_reasons(pool, &sale).await,
        vec![Some("cod_returned_three_times".to_owned())]
    );

    let after = preview(&store, OPENING_UID).await;
    assert_eq!(delivery_fact(&after, sale.payment_delivery, "admin_failed_recovery_closed"), false);
    assert_eq!(
        mentioning(&after.blockers, &[sale.payment_delivery]),
        vec![
            format!("delivery:\"{}\":failed_assets_unproven", sale.payment_delivery),
            format!("delivery:\"{}\":outcome_unknown", sale.payment_delivery),
        ]
    );

    store.postgres_pool().close().await;
}
