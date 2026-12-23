//! 冻结账户的零额复核：在途拍卖 COD 不再与解冻互锁。
//!
//! 零额复核不发行、不划拨，只把状态写回 `ready`；前提与现金门相同（观察现金不低于未支出占用、
//! 没有结果未知的占用）。解冻后原实收命令照常为该 lot 发行来源并入账。

use std::assert_matches;

use auction_application::delivery::{DeliveryTransportError, DeliveryWorkStore};
use auction_application::mail::{
    MailDeliveryOrigin, MailNotificationField, MailNotificationTemplate,
};
use auction_application::recovery::RecoveryWorkStore;
use auction_application::settlement::{
    FundingCommitOutcome, FundingError, SettlementInternalCommand,
};
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use serde_json::json;

use super::{
    BUYER, CASH, COMPENSATION, Env, PROPRIETARY, Payment, SELLER_AMOUNT, Sale, UID, account_status,
    booking, collect, collect_command, committed, default_with_unavailable_recall, ledger,
    long_settled, pool_allocation, preview, reconcile, reconcile_command, reconciled_audit,
    reserves, seed_env, seed_sale, seed_sale_at, send_payment, start_payment, submit, unclosed,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 低于开户后的未支出占用（自有 100 加补偿 4），用来触发现金缺口冻结。
const SHORT_CASH: i64 = 50;

/// 开户（自有与该 lot 的补偿都已注资）并寄出一笔 main COD。
async fn opened_with_sent_cod(store: &DatabaseStore, env: &Env, sale: &Sale) {
    let opened = committed(reconcile(store, env, PROPRIETARY, COMPENSATION, CASH).await);
    assert_eq!(opened.account_status, "ready");
    send_payment(store, env, Payment::Equipment, sale).await;
}

/// 账户已冻结、COD 在途：零额复核提交且不写来源，重放返回原结果，同一实收命令随后入账。
async fn thaw_then_book(
    store: &DatabaseStore,
    env: &Env,
    sale: &Sale,
    collecting: &SettlementInternalCommand,
) {
    let pool = store.postgres_pool();
    assert_eq!(account_status(pool).await, "frozen");
    let refused = collect(store, env, Payment::Equipment, sale, collecting, CASH).await;
    assert_eq!(refused, "rolled_back(Unavailable)", "冻结期间不入账：入账侧仍要求 ready");

    // 反例：现金仍低于未支出占用时照旧冻结，不解冻。
    let still_short = committed(reconcile(store, env, 0, 0, SHORT_CASH).await);
    assert_eq!(still_short.account_status, "frozen");

    let before = ledger(pool).await;
    let (preview, command) = reconcile_command(store, 0, 0).await;
    assert!(preview.blockers.contains(&unclosed(sale)), "{:?}", preview.blockers);
    assert_eq!(preview.blocks.reverify, Vec::<String>::new());
    assert_eq!(preview.collection_reserve, BUYER);
    // 现金恰好覆盖未支出占用即可解冻：买家付的钱不要求先被证明。
    let thawed = committed(submit(store, env, &command, preview.cash_floor.reverify).await);
    assert_eq!(
        (thawed.account_status.as_str(), thawed.source_id, thawed.allocated_credits),
        ("ready", None, 0),
        "零额复核不写来源"
    );
    let after = ledger(pool).await;
    assert_eq!(after, (before.0, before.1, before.2 + 1), "只多一条命令，没有来源与分录");
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!(audit["mode"], "reverify");
    assert_eq!(audit["deferred_isolation"], 0);
    assert_eq!(audit["collection_reserve"], BUYER);
    let suppressed = audit["suppressed_blockers"].as_array().expect("被压下的阻断项");
    assert!(suppressed.contains(&json!(unclosed(sale))), "{suppressed:?}");

    // 幂等（不变量 1）：同 ID 同参返回原结果、不再递增账户；同 ID 不同参冲突。
    let replayed = committed(submit(store, env, &command, CASH).await);
    assert_eq!(
        (replayed.account_version, replayed.account_status.as_str(), replayed.source_id),
        (thawed.account_version, "ready", None)
    );
    assert_eq!(ledger(pool).await, after);
    let mut altered = command.clone();
    altered.proprietary_credits = 1;
    altered.confirm = altered.confirmation();
    assert_matches!(
        submit(store, env, &altered, CASH).await,
        FundingCommitOutcome::RolledBack(FundingError::Conflict)
    );

    let booked = collect(store, env, Payment::Equipment, sale, collecting, CASH).await;
    assert_eq!(booked, "committed", "解冻后同一实收命令入账");
    assert_eq!(booking(pool, sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    assert_eq!(account_status(pool).await, "ready");
    let settled = super::preview(store).await;
    assert_eq!(settled.blockers, Vec::<String>::new(), "入账后不再有在途收款");
    assert_eq!(settled.collection_reserve, 0);
}

/// 实收现金门发现缺口而冻结（买家已付款）：补足后零额复核解冻，同一实收命令入账。
#[tokio::test]
async fn postgres_funds_reconcile_zero_reverify_thaws_account_frozen_at_collection() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = seed_sale(pool, Payment::Equipment).await;
    opened_with_sent_cod(&store, &env, &sale).await;

    let collecting = collect_command(&store, &sale).await;
    let first = collect(&store, &env, Payment::Equipment, &sale, &collecting, SHORT_CASH).await;
    assert_eq!(first, "funding_deferred", "现金缺口提交冻结");
    thaw_then_book(&store, &env, &sale, &collecting).await;
}

/// 冻结来自别处（对账时现金不足），买家之后才付款：同样可解冻并入账。
#[tokio::test]
async fn postgres_funds_reconcile_zero_reverify_thaws_account_frozen_by_reconcile_shortfall() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = seed_sale(pool, Payment::Equipment).await;
    opened_with_sent_cod(&store, &env, &sale).await;

    let frozen = committed(reconcile(&store, &env, 0, 0, SHORT_CASH).await);
    assert_eq!(frozen.account_status, "frozen");
    let collecting = collect_command(&store, &sale).await;
    thaw_then_book(&store, &env, &sale, &collecting).await;
}

/// 恢复记录与违约召回的收口状态：(阶段, 阻断码, 人工核对指针, 召回动作状态, 召回证明种类)。
async fn recall_closure(
    pool: &sqlx::PgPool,
    sale: &Sale,
) -> (String, Option<String>, Option<uuid::Uuid>, String, Option<String>) {
    sqlx::query_as(
        "SELECT r.stage, r.blocking_code, r.manual_reconcile_delivery_id,
                a.execution_state, a.proof_kind
         FROM public.settlement_recoveries r
         JOIN public.settlement_recovery_actions a
           ON a.recovery_id = r.id AND a.kind = 'payment_recall'
         WHERE r.id = $1",
    )
    .bind(sale.recovery)
    .one(pool, "读取召回收口状态")
    .await
}

/// 已判付款违约、召回因买家已付款在写入前确定失败：召回动作、恢复阻断与召回投递都不挡零额复核，
/// 也不另加预留；账户照常解冻且不写来源。解冻后同一实收命令入账——依赖校验只对这种确定未外写的
/// 召回留下的阻断放行——随后恢复推进以“付款已成立”收口召回并清空阻断码。
#[tokio::test]
async fn postgres_funds_reconcile_zero_reverify_thaws_after_default_with_unavailable_recall() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let settled_at = long_settled();
    let sale = seed_sale_at(pool, Payment::Equipment, settled_at, 1).await;
    opened_with_sent_cod(&store, &env, &sale).await;
    let frozen = committed(reconcile(&store, &env, 0, 0, SHORT_CASH).await);
    assert_eq!(frozen.account_status, "frozen");
    let recall_delivery = default_with_unavailable_recall(&store, &sale, settled_at).await;
    let collecting = collect_command(&store, &sale).await;
    let refused = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(refused, "rolled_back(Unavailable)", "冻结期间不入账：入账侧仍要求 ready");

    let before = ledger(pool).await;
    let (blocked, command) = reconcile_command(&store, 0, 0).await;
    assert_eq!(blocked.blockers.len(), 3, "在途收款、恢复阻断、召回动作：{:?}", blocked.blockers);
    assert!(blocked.blockers.contains(&unclosed(&sale)));
    assert!(blocked.blockers.contains(&format!("lot:\"{}\":recovery_blocked", sale.lot)));
    assert_eq!(blocked.blocks.add_funds, Vec::<String>::new(), "在途收款及其派生项不挡追加额度");
    assert_eq!(blocked.blocks.reverify, Vec::<String>::new());
    assert_eq!(blocked.collection_reserve, BUYER, "派生项不另加预留");
    assert_eq!(blocked.facts["verified_unwritten_recalls"], json!([recall_delivery]));

    let thawed = committed(submit(&store, &env, &command, CASH).await);
    assert_eq!(
        (thawed.account_status.as_str(), thawed.source_id, thawed.allocated_credits),
        ("ready", None, 0)
    );
    assert_eq!(ledger(pool).await, (before.0, before.1, before.2 + 1));
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!(audit["suppressed_blockers"], json!(blocked.blockers));
    assert_eq!(account_status(pool).await, "ready");

    let booked = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "解冻后同一实收命令入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    let advanced = store
        .advance_due_case(Timestamp::now())
        .await
        .expect("付款成立后的推进")
        .expect("应推进已付款的恢复记录");
    assert!(advanced.completed);
    assert_eq!(
        recall_closure(pool, &sale).await,
        (
            "completed".to_owned(),
            None,
            None,
            "satisfied".to_owned(),
            Some("recovery_recall_payment_observed".to_owned())
        ),
        "召回按付款已成立收口，阻断码清空"
    );
    let settled = preview(&store).await;
    assert_eq!(settled.blockers, Vec::<String>::new(), "入账并收口后不再有在途收款与派生项");
    assert_eq!(settled.collection_reserve, 0);
}

/// 已判付款违约、召回因买家已付款在写入前确定失败，且该 lot 的补偿额度尚未注资：在途收款、恢复
/// 阻断与召回动作三项都不挡追加额度，追加提交并登记预留，同一实收命令入账，召回随后收口。
/// 反例：召回转人工核对（结果未知）时派生项回到证明类，追加被拒且无写入。
#[tokio::test]
async fn postgres_funds_reconcile_top_up_after_default_with_unavailable_recall_books() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let opened = committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    assert_eq!(opened.account_status, "ready");
    let settled_at = long_settled();
    let sale = seed_sale_at(pool, Payment::Equipment, settled_at, 1).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;
    default_with_unavailable_recall(&store, &sale, settled_at).await;
    let collecting = collect_command(&store, &sale).await;
    let stuck = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(stuck, "rolled_back(Unavailable)", "补偿额度不足，实收回滚");

    let set_recall = async |state: &str| {
        sqlx::query(
            "UPDATE public.settlement_recovery_actions SET execution_state = $2
             WHERE recovery_id = $1 AND kind = 'payment_recall'",
        )
        .bind(sale.recovery)
        .bind(state)
        .run(pool, "改写召回动作状态")
        .await;
    };
    set_recall("manual_reconcile").await;
    let before = ledger(pool).await;
    let (unknown, command) = reconcile_command(&store, 0, COMPENSATION).await;
    assert!(!unknown.blocks.add_funds.is_empty(), "召回结果未知归证明类");
    assert!(!unknown.blocks.add_funds.contains(&unclosed(&sale)), "{:?}", unknown.blocks);
    assert_matches!(
        submit(&store, &env, &command, CASH).await,
        FundingCommitOutcome::RolledBack(FundingError::Unproven)
    );
    assert_eq!((ledger(pool).await, reserves(pool).await.len()), (before, 0));

    set_recall("failed").await;
    let (blocked, command) = reconcile_command(&store, 0, COMPENSATION).await;
    assert_eq!(blocked.blockers.len(), 3, "在途收款、恢复阻断、召回动作：{:?}", blocked.blockers);
    assert_eq!(blocked.blocks.add_funds, Vec::<String>::new());
    assert_eq!(blocked.collection_reserve, BUYER, "派生项不另加预留");
    let floor = blocked.cash_floor.add_funds_base + COMPENSATION;
    let funded = committed(submit(&store, &env, &command, floor).await);
    let rows = reserves(pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((Some(rows[0].0), rows[0].1, rows[0].4), (funded.source_id, sale.payment, BUYER));
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!(audit["suppressed_blockers"], json!(blocked.blockers));

    let booked = collect(&store, &env, Payment::Equipment, &sale, &collecting, floor).await;
    assert_eq!(booked, "committed", "追加后同一实收命令入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    assert_eq!(pool_allocation(pool, "compensation").await, 0);
    let advanced = store
        .advance_due_case(Timestamp::now())
        .await
        .expect("付款成立后的推进")
        .expect("应推进已付款的恢复记录");
    assert!(advanced.completed);
    assert_eq!(
        recall_closure(pool, &sale).await,
        (
            "completed".to_owned(),
            None,
            None,
            "satisfied".to_owned(),
            Some("recovery_recall_payment_observed".to_owned())
        ),
        "召回按付款已成立收口，阻断码清空"
    );
    assert_eq!(preview(&store).await.blockers, Vec::<String>::new());
}

/// 零资产付款提醒终态失败留下 `recovery_delivery_failed`，且该 lot 的补偿额度尚未注资：预览把它归为
/// 在途收款派生项，追加照常提交并登记预留；实收的依赖校验对本记录的零资产提醒留下的阻断同样放行，
/// 追加之前实收只因补偿不足回滚（资金门照旧），追加之后同一实收命令入账，恢复推进按付款成立收口
/// 提醒并清空阻断码。提醒投递与动作的终态用 SQL 写出（生产形状，来源是 `recovery:<恢复记录 ID>`）；
/// 经生产端口写出提醒的用例见 `reminder_receipt`。
#[tokio::test]
async fn postgres_funds_reconcile_top_up_books_a_failed_reminder_recovery() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let settled_at = long_settled();
    let sale = seed_sale_at(pool, Payment::Equipment, settled_at, 1).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;
    store
        .advance_due_case(
            settled_at + auction_time::Duration::days(7) + auction_time::Duration::minutes(1),
        )
        .await
        .expect("推进逾期")
        .expect("应推进逾期的恢复记录");
    let reminder: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(sale.recovery)
    .one(pool, "读取提醒动作")
    .await;
    // 生产由零资产通知的入队与终态失败写出的投递形状：收件人不存在，确定失败、没有资产。
    let template = MailNotificationTemplate::ALL
        .into_iter()
        .find(|template| template.binding().origin == MailDeliveryOrigin::SettlementRecoveryAction)
        .expect("恢复动作有通知模板");
    let binding = template.binding();
    let reminder_delivery = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at, failure_code,
             result_metadata)
         VALUES ($1, $2, decode(repeat('77', 32), 'hex'), 'settlement_recovery_action', $3,
                 'Gone Player', $4, 'failed', 1, 1, clock_timestamp(), clock_timestamp(),
                 clock_timestamp(), 'recipient_not_found', $5)",
    )
    .bind(reminder_delivery)
    .bind(uuid::Uuid::new_v4())
    .bind(format!("recovery:{}", sale.recovery))
    .bind(json!({
        "schema_version": 1,
        "operation": "send",
        "world": binding.world.unwrap_or("main"),
        "external_mail_id": "4243",
        "template": template.as_str(),
        "result_code": binding.result_codes[0],
        "body": (binding.body == MailNotificationField::Required).then_some("Frozen notice body"),
        "user_key_user_id": (binding.user_key == MailNotificationField::Required)
            .then(uuid::Uuid::new_v4),
        "credits": 0,
        "cod": 0,
        "attachment_ids": [],
    }))
    .bind(json!({"outcome_unknown": false, "zero_asset_notification": true}))
    .run(pool, "写入终态失败的提醒投递")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'failed', last_error_code = 'recovery_delivery_failed',
             delivery_id = $2, completed_at = clock_timestamp(), updated_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(reminder)
    .bind(reminder_delivery)
    .run(pool, "提醒动作终态失败")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries SET blocking_code = 'recovery_delivery_failed'
         WHERE id = $1",
    )
    .bind(sale.recovery)
    .run(pool, "写入提醒失败阻断")
    .await;

    let collecting = collect_command(&store, &sale).await;
    let stuck = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(stuck, "rolled_back(Unavailable)", "恢复图已放行，补偿额度不足，实收回滚");
    assert_eq!(booking(pool, &sale).await, ("enqueued".to_owned(), 0, 0));

    let (blocked, command) = reconcile_command(&store, 0, COMPENSATION).await;
    assert!(blocked.blockers.contains(&unclosed(&sale)), "{:?}", blocked.blockers);
    assert!(blocked.blockers.contains(&format!("lot:\"{}\":recovery_blocked", sale.lot)));
    assert_eq!(blocked.blocks.add_funds, Vec::<String>::new(), "{:?}", blocked.blockers);
    let funded = committed(submit(&store, &env, &command, CASH).await);
    let rows = reserves(pool).await;
    assert_eq!(rows.len(), 1, "追加照常登记预留");
    assert_eq!((Some(rows[0].0), rows[0].1), (funded.source_id, sale.payment));

    let booked = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "追加后同一实收命令入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    assert_eq!(pool_allocation(pool, "compensation").await, 0);
    let advanced = store
        .advance_due_case(Timestamp::now())
        .await
        .expect("付款成立后的推进")
        .expect("应推进已付款的恢复记录");
    assert!(advanced.completed);
    let closed: (String, Option<String>, Option<uuid::Uuid>, String, Option<String>) =
        sqlx::query_as(
            "SELECT r.stage, r.blocking_code, r.manual_reconcile_delivery_id,
                    a.execution_state, a.proof_kind
             FROM public.settlement_recoveries r
             JOIN public.settlement_recovery_actions a
               ON a.recovery_id = r.id AND a.kind = 'payment_reminder'
             WHERE r.id = $1",
        )
        .bind(sale.recovery)
        .one(pool, "读取提醒收口状态")
        .await;
    assert_eq!(
        closed,
        (
            "completed".to_owned(),
            None,
            None,
            "satisfied".to_owned(),
            Some("recovery_reminder_payment_observed".to_owned())
        ),
        "提醒按付款已成立收口，阻断码清空"
    );
    assert_eq!(preview(&store).await.blockers, Vec::<String>::new());
}

/// 反例：实收的依赖校验只放行“确定未外写的违约召回”留下的阻断。账户一直 `ready`，买家已付款；
/// 恢复记录上是证据不符、召回结果未知（转人工）、或召回投递缺少明确的未外写标记时，同一实收命令
/// 一律 Conflict、不入账（不变量 4、6）；恢复成确定未外写的形态后才入账。
#[tokio::test]
async fn postgres_funds_reconcile_collection_stays_blocked_by_other_recovery_blocks() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let settled_at = long_settled();
    let sale = seed_sale_at(pool, Payment::Equipment, settled_at, 1).await;
    opened_with_sent_cod(&store, &env, &sale).await;
    let recall_delivery = default_with_unavailable_recall(&store, &sale, settled_at).await;
    let collecting = collect_command(&store, &sale).await;
    let block = async |code: &str, pointer: Option<uuid::Uuid>, recall_state: &str| {
        sqlx::query(
            "UPDATE public.settlement_recoveries
             SET blocking_code = $2, manual_reconcile_delivery_id = $3 WHERE id = $1",
        )
        .bind(sale.recovery)
        .bind(code)
        .bind(pointer)
        .run(pool, "改写恢复阻断")
        .await;
        sqlx::query(
            "UPDATE public.settlement_recovery_actions SET execution_state = $2
             WHERE recovery_id = $1 AND kind = 'payment_recall'",
        )
        .bind(sale.recovery)
        .bind(recall_state)
        .run(pool, "改写召回动作状态")
        .await;
    };
    let refused = async |reason: &str| {
        let outcome = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
        assert_eq!(outcome, "rolled_back(Conflict)", "{reason}");
        assert_eq!(booking(pool, &sale).await.0, "enqueued", "{reason}");
    };

    block("evidence_mismatch", None, "failed").await;
    refused("证据不符").await;
    block("recovery_outcome_unknown", Some(recall_delivery), "manual_reconcile").await;
    refused("召回结果未知，带人工核对指针").await;
    block("recovery_delivery_failed", None, "manual_reconcile").await;
    refused("召回动作转人工").await;

    block("recovery_delivery_failed", None, "failed").await;
    sqlx::query(
        "UPDATE public.deliveries SET result_metadata = result_metadata - 'outcome_unknown'
         WHERE id = $1",
    )
    .bind(recall_delivery)
    .run(pool, "去掉结果已知标记")
    .await;
    refused("召回投递缺少明确的未外写标记").await;

    sqlx::query(
        "UPDATE public.deliveries
         SET result_metadata = result_metadata || '{\"outcome_unknown\": false}'::jsonb
         WHERE id = $1",
    )
    .bind(recall_delivery)
    .run(pool, "补回结果已知标记")
    .await;
    let booked = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "确定未外写的召回不挡实收");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
}

/// 反例：结果未知的资金占用是结构类阻断，零额复核仍被拒绝，账户保持冻结——解冻后现金门同样
/// 不放行，必须先把这笔外发对账收口（不变量 4：结果未知不自动处理）。
#[tokio::test]
async fn postgres_funds_reconcile_zero_reverify_stays_blocked_by_unknown_allocation() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = seed_sale(pool, Payment::Carrier).await;
    let opened = committed(reconcile(&store, &env, PROPRIETARY, COMPENSATION, CASH).await);
    assert_eq!(opened.account_status, "ready");

    // 载体的 1C 过现金门后在途，随后发送结果未知。
    let sending = start_payment(&store, &env, Payment::Carrier, &sale).await;
    DeliveryWorkStore::fail(
        &store,
        sending.claim,
        DeliveryTransportError {
            failure_code: "transport_timeout".to_owned(),
            safe_detail: "response lost after write".to_owned(),
            outcome_unknown: true,
            external_reference: None,
            result_metadata: json!({"operation": "send", "write_started": true}),
        },
        Timestamp::now(),
    )
    .await
    .expect("结果未知写入");
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM public.settlement_funding_allocations
         WHERE uid = $1 AND purpose = 'carrier'",
    )
    .bind(UID)
    .all(pool, "读取载体占用")
    .await;
    assert_eq!(states, ["unknown"]);

    let frozen = committed(reconcile(&store, &env, 0, 0, SHORT_CASH).await);
    assert_eq!(frozen.account_status, "frozen");
    let preview = preview(&store).await;
    assert_eq!(preview.blocks.reverify, ["funding_outcome_unknown"]);
    let before = ledger(pool).await;
    assert_matches!(
        reconcile(&store, &env, 0, 0, CASH).await,
        FundingCommitOutcome::RolledBack(FundingError::Unproven)
    );
    assert_eq!(account_status(pool).await, "frozen");
    assert_eq!(ledger(pool).await, before, "被拒的复核不留任何写入");
}
