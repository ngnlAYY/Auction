//! 逾期付款提醒先落入失败或结果未知、买家随后才取走 COD 付款时的实收（终审 X-RC-1）。
//!
//! 提醒留下的恢复阻断不再挡付款实收：恢复图的后继校验对“阻断只来自本记录的零资产付款提醒（可与
//! 确定未外写的召回并存）”的形态放行，实收提交后由到期推进按付款成立收口提醒并清阻断。相邻形态
//! （保留码、投影不符、投递带资产或不属于本记录、另有带资产动作失败、召回结果未知或在途、阶段
//! 不是逾期、没有投递的转人工提醒、交付义务）照常被拒。
//!
//! 走生产端口的步骤：开户对账、付款投递的准备 / 激活 / 发送围栏 / Sent 证明、逾期推进、提醒动作的
//! 领取、提醒投递的准备（`prepare_recovery`，统一投递判定）与激活、动作的关联与入队、投递 Worker 的
//! 领取 / 发送围栏 / 失败回写、动作的观察与父记录投影、实收 `satisfy_collected`、到期推进、Admin
//! 投递重试。成交前置状态沿用本目录夹具；各反例把生产写出的行改成相邻形态的 SQL 在用例里逐条注明。

use std::assert_matches;
use std::sync::Arc;

use auction_application::core::{ApplicationError, RequestHash};
use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminPort, DeliveryAdminResult,
    DeliveryFenceOutcome, DeliveryPreparedExpectation, DeliverySendExpectation,
    DeliveryTransportError, DeliveryWorkStore,
};
use auction_application::mail::{
    MailDeliveryActivation, MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryOperation,
    MailDeliveryOrigin, MailNotificationTemplate,
};
use auction_application::recovery::{
    RecoveryActionOutcome, RecoveryResolutionStore, RecoveryWorkStore,
};
use auction_application::settlement::{
    FundingError, InternalEvidencePurpose, SettlementInternalCommand,
    SettlementInternalCommitOutcome, SettlementInternalEvidenceSnapshot,
    SettlementInternalFulfillmentStore, VerifiedMailEquipmentPresence,
};
use auction_domain::{CommandId, DeliveryStatus, RecoveryStage, deterministic_uuid};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    BUYER, CASH, COMPENSATION, Env, GENERATION, PROPRIETARY, Payment, SELLER_AMOUNT, Sale, binding,
    booking, claim_delivery, claim_obligation, collect, collect_command, committed, evidence,
    fence_payment, finish_payment, ledger, long_settled, payment_delivery, preview,
    reclaim_payment, reconcile, seed_env, seed_sale_at, send_payment,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 提醒投递的远端结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reminder {
    /// 收件人不存在：零资产通知确定失败（`recipient_not_found`，结果已知）。
    Failed,
    /// POST 已发出而响应丢失：结果未知，转人工核对。
    Unknown,
}

impl Reminder {
    /// 观察后动作的状态、父记录的阻断码。
    fn projection(self) -> (&'static str, &'static str) {
        match self {
            Self::Failed => ("failed", "recovery_delivery_failed"),
            Self::Unknown => ("manual_reconcile", "recovery_outcome_unknown"),
        }
    }
}

/// 恢复记录的 (阶段, 阻断码, 人工核对指针)。
async fn recovery_state(pool: &PgPool, sale: &Sale) -> (String, Option<String>, Option<Uuid>) {
    sqlx::query_as(
        "SELECT stage, blocking_code, manual_reconcile_delivery_id
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(sale.recovery)
    .one(pool, "读取恢复记录")
    .await
}

/// 提醒动作的 (状态, 错误码, 证明种类)。
async fn reminder_state(pool: &PgPool, sale: &Sale) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT execution_state, last_error_code, proof_kind
         FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(sale.recovery)
    .one(pool, "读取提醒动作")
    .await
}

/// 逾期推进建立提醒动作后，按 Worker 的调用顺序把它走到终态：领取 → 准备投递 → 关联 → 激活 →
/// 入队 → 投递 Worker 领取、过发送围栏并回写远端结果 → 观察。全部是生产端口；投递命令的形状与
/// `auction-jobs` 的 `recovery_delivery_command` 一致（来源 `recovery:<恢复记录 ID>`、世界 main、
/// 模板 `recovery_payment_reminder`、零资产），只有请求摘要是合成值（失败与结果未知的观察不核对它）。
/// 返回提醒投递 ID。
async fn settle_reminder(store: &DatabaseStore, env: &Env, sale: &Sale, result: Reminder) -> Uuid {
    let now = Timestamp::now();
    let claim = RecoveryWorkStore::claim_due_action(
        store,
        "reminder-receipt".to_owned(),
        now,
        now + Duration::minutes(2),
    )
    .await
    .expect("领取恢复动作")
    .expect("逾期后应领取到提醒动作");
    assert_eq!(claim.kind, "payment_reminder");
    assert_eq!(claim.recovery_id.as_uuid(), sale.recovery);
    let recipient = claim.recipient.clone().expect("买家用户名");
    let prepare_command_id = CommandId::from_uuid(deterministic_uuid(
        CommandId::from_uuid(claim.action_id.as_uuid()),
        "recovery-payment-reminder-prepare",
        1,
    ));
    let prepare_hash = RequestHash::new([0x64; 32]);
    let delivery_id = store
        .prepare_recovery(MailDeliveryCommand {
            command_id: prepare_command_id,
            request_hash: prepare_hash,
            origin: MailDeliveryOrigin::SettlementRecoveryAction,
            origin_id: format!("recovery:{}", claim.recovery_id),
            operation: MailDeliveryOperation::Send,
            world_id: "main".to_owned(),
            external_mail_id: claim.payment_reference.clone(),
            recipient: recipient.clone(),
            template: Some(MailNotificationTemplate::RecoveryPaymentReminder),
            result_code: Some("payment_overdue".to_owned()),
            user_key_user_id: None,
            credits: 0,
            cod: 0,
            attachment_ids: Vec::new(),
            notification_body: None,
        })
        .await
        .expect("准备提醒投递")
        .delivery_id;
    let prepared = RecoveryWorkStore::link_action_preparation(
        store,
        claim,
        delivery_id,
        prepare_command_id,
        prepare_hash,
    )
    .await
    .expect("关联提醒投递");
    let activate_command_id = CommandId::from_uuid(Uuid::new_v4());
    let activate_hash = RequestHash::new([0x65; 32]);
    store
        .activate_recovery(MailDeliveryActivation {
            delivery_id,
            prepare_command_id,
            prepare_request_hash: prepare_hash,
            activate_command_id,
            activate_request_hash: activate_hash,
            activated_at: Timestamp::now(),
        })
        .await
        .expect("激活提醒投递");
    let enqueued = RecoveryWorkStore::mark_action_enqueued(
        store,
        prepared,
        activate_command_id,
        activate_hash,
    )
    .await
    .expect("提醒动作入队");

    let work = claim_delivery(store, delivery_id).await;
    let expectation = DeliveryPreparedExpectation::Send(Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient,
        subject: "Payment reminder".to_owned(),
        body_digest: [0x5b; 32],
        credits: 0,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: Some(binding(env)),
    }));
    let fence =
        store.start_sending_authorized(work.clone(), Timestamp::now(), Some(&expectation)).await;
    assert_matches!(fence, Ok(DeliveryFenceOutcome::Sending), "提醒投递进入 sending");
    // 远端结果的形状取自 MoogleMail 适配器：零资产通知的收件人不存在是结果已知的终态失败；
    // 响应丢失是结果未知。
    let error = match result {
        Reminder::Failed => DeliveryTransportError {
            failure_code: "recipient_not_found".to_owned(),
            safe_detail: "MoogleMail 收件人不存在；零资产通知直接失败关闭".to_owned(),
            outcome_unknown: false,
            external_reference: None,
            result_metadata: json!({
                "stage": "send", "operation": "send", "category": "recipient_not_found",
                "reason_code": "recipient_not_found", "recipient_skipped_for_cycle": true,
                "zero_asset_notification": true, "retryable": false, "take_required": false,
            }),
        },
        Reminder::Unknown => DeliveryTransportError {
            failure_code: "transport_timeout".to_owned(),
            safe_detail: "response lost after write".to_owned(),
            outcome_unknown: true,
            external_reference: None,
            result_metadata: json!({"operation": "send", "write_started": true}),
        },
    };
    DeliveryWorkStore::fail(store, work, error, Timestamp::now()).await.expect("回写提醒投递结果");

    let outcome = RecoveryWorkStore::observe_action(store, enqueued, Timestamp::now())
        .await
        .expect("观察提醒投递");
    let (_, code) = result.projection();
    let expected = match result {
        Reminder::Failed => RecoveryActionOutcome::Failed { failure_code: code.to_owned() },
        Reminder::Unknown => {
            RecoveryActionOutcome::ManualReconcile { failure_code: code.to_owned() }
        }
    };
    assert_eq!(outcome, expected);
    delivery_id
}

/// 执行一条夹具 SQL（维护账号连接）；`context` 说明它构造的形态。
async fn fixture(owner: &PgPool, sql: &str, context: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(owner)
        .await
        .unwrap_or_else(|error| panic!("{context}：夹具 SQL 失败：{error}"));
}

/// 投递行的逐列快照。
async fn delivery_row(pool: &PgPool, delivery_id: Uuid) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(d) FROM public.deliveries AS d WHERE d.id = $1")
        .bind(delivery_id)
        .one(pool, "读取投递行")
        .await
}

/// 恢复记录上某种审计的条数。
async fn audit_count(pool: &PgPool, sale: &Sale, action: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE entity_type = 'settlement_recovery' AND entity_id = $1 AND action = $2",
    )
    .bind(sale.recovery.to_string())
    .bind(action)
    .one(pool, "统计恢复审计")
    .await
}

/// 寄出付款邮件、推进到逾期并让提醒落到给定结果：恢复记录停在 `payment_overdue` 并带提醒留下的
/// 阻断。`account` 为假时全库没有资金账户。返回成交与提醒投递 ID。
async fn blocked_sale(
    store: &DatabaseStore,
    env: &Env,
    payment: Payment,
    account: bool,
    result: Reminder,
) -> (Sale, Uuid) {
    let pool = store.postgres_pool();
    let settled_at = long_settled();
    let sale = seed_sale_at(pool, payment, settled_at, 1).await;
    if account {
        // 该 lot 的补偿需求在结算后才存在，开户时一并注资。
        let opened = committed(reconcile(store, env, PROPRIETARY, COMPENSATION, CASH).await);
        assert_eq!(opened.account_status, "ready");
    }
    send_payment(store, env, payment, &sale).await;
    let overdue_at = settled_at + Duration::days(7) + Duration::minutes(1);
    store.advance_due_case(overdue_at).await.expect("推进逾期").expect("应推进逾期的恢复记录");
    let reminder_delivery = settle_reminder(store, env, &sale, result).await;
    let (state, code) = result.projection();
    let pointer = (result == Reminder::Unknown).then_some(reminder_delivery);
    assert_eq!(
        recovery_state(pool, &sale).await,
        ("payment_overdue".to_owned(), Some(code.to_owned()), pointer)
    );
    assert_eq!(reminder_state(pool, &sale).await, (state.to_owned(), Some(code.to_owned()), None));
    (sale, reminder_delivery)
}

/// 实收被恢复图的后继校验拒绝：Conflict、付款履约仍在 enqueued、入账事实与账本不变。
async fn refuse(
    store: &DatabaseStore,
    env: &Env,
    payment: Payment,
    sale: &Sale,
    command: &SettlementInternalCommand,
    reason: &str,
) {
    let pool = store.postgres_pool();
    let before = (booking(pool, sale).await, ledger(pool).await);
    assert_eq!(before.0.0, "enqueued", "{reason}");
    let outcome = collect(store, env, payment, sale, command, CASH).await;
    assert_eq!(outcome, "rolled_back(Conflict)", "{reason}");
    assert_eq!((booking(pool, sale).await, ledger(pool).await), before, "{reason}：账本不变");
}

/// 付款成立后的到期推进：main 完成、isekai 进入交付；提醒按付款成立收口，阻断与指针清空。
async fn advance_and_close(store: &DatabaseStore, payment: Payment, sale: &Sale, now: Timestamp) {
    let pool = store.postgres_pool();
    let advanced = store
        .advance_due_case(now)
        .await
        .expect("付款成立后的推进")
        .expect("应推进已付款的恢复记录");
    assert_eq!(advanced.completed, payment == Payment::Equipment);
    let next_stage =
        if payment == Payment::Equipment { "completed" } else { "delivering_equipment" };
    assert_eq!(recovery_state(pool, sale).await, (next_stage.to_owned(), None, None));
    assert_eq!(
        reminder_state(pool, sale).await,
        ("satisfied".to_owned(), None, Some("recovery_reminder_payment_observed".to_owned())),
        "提醒按付款成立收口"
    );
    assert_eq!(audit_count(pool, sale, "recovery.payment_reminder_closed").await, 1);
}

/// 逾期提醒失败或结果未知留下阻断之后买家才付款：第一次实收即提交，阻断在实收事务里原样不动
/// （分支只读，不变量 4），随后到期推进按付款成立收口提醒并清阻断；提醒投递行逐列不变，同一命令
/// 重放仍是 committed 且账本没有第二次写入（不变量 1）。有无资金账户、main 装备 COD 与 isekai
/// 载体 COD 结果相同。
///
/// 实收提交后、推进之前，后继义务已可领取（main 的卖方货款、isekai 的装备交付）：付款已由 Sent
/// 收款证据证明，外部寄送路径不等阻断清空。
#[tokio::test]
async fn postgres_payment_receipt_passes_an_overdue_reminder_block() {
    for (case, payment, account, result) in [
        ("提醒失败，账户 ready", Payment::Equipment, true, Reminder::Failed),
        ("提醒结果未知，账户 ready", Payment::Equipment, true, Reminder::Unknown),
        ("提醒失败，没有资金账户", Payment::Equipment, false, Reminder::Failed),
        ("提醒失败，isekai 载体 COD", Payment::Carrier, true, Reminder::Failed),
    ] {
        let (_database, store) = TestDatabase::runtime().await;
        let pool = store.postgres_pool();
        let env = seed_env(pool).await;
        let (sale, reminder_delivery) = blocked_sale(&store, &env, payment, account, result).await;
        let blocked = recovery_state(pool, &sale).await;
        let failed_reminder = reminder_state(pool, &sale).await;
        let delivery_before = delivery_row(pool, reminder_delivery).await;

        // 资金预览：失败的零资产提醒是在途收款派生项（不挡追加额度）；结果未知的仍归证明类。
        let funding = preview(&store).await;
        let recovery_blocked = format!("lot:\"{}\":recovery_blocked", sale.lot);
        assert!(funding.blockers.contains(&recovery_blocked), "{case}：{:?}", funding.blockers);
        assert_eq!(
            funding.blocks.add_funds.is_empty(),
            result == Reminder::Failed,
            "{case}：{:?}",
            funding.blocks.add_funds
        );

        // 带阻断的记录不判违约（提醒寄出前不判违约）。
        assert!(
            store.declare_due_payment_default(Timestamp::now()).await.expect("违约判定").is_none(),
            "{case}：带阻断的记录不判违约"
        );

        let collecting = collect_command(&store, &sale).await;
        let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
        assert_eq!(booked, "committed", "{case}：提醒留下的阻断不挡付款实收");
        let booking_after = if account {
            ("satisfied".to_owned(), 1, SELLER_AMOUNT)
        } else {
            ("satisfied".to_owned(), 0, 0)
        };
        assert_eq!(booking(pool, &sale).await, booking_after, "{case}");
        assert_eq!(recovery_state(pool, &sale).await, blocked, "{case}：实收不清阻断");
        assert_eq!(reminder_state(pool, &sale).await, failed_reminder, "{case}：实收不动提醒动作");

        // 重放：同一命令返回原结果，没有第二次入账。
        let entries = ledger(pool).await;
        let replayed = collect(&store, &env, payment, &sale, &collecting, CASH).await;
        assert_eq!(replayed, "committed", "{case}：同命令重放");
        assert_eq!(
            (booking(pool, &sale).await, ledger(pool).await),
            (booking_after.clone(), entries)
        );

        // 后继义务在阻断清空之前已可领取。
        let successor = sale.handoff.unwrap_or(sale.payout);
        let successor_claim = claim_obligation(&store, successor).await;
        assert_eq!(successor_claim.obligation_id.as_uuid(), successor, "{case}");
        assert_eq!(recovery_state(pool, &sale).await, blocked, "{case}：此时阻断仍在");

        advance_and_close(&store, payment, &sale, Timestamp::now()).await;
        assert_eq!(
            delivery_row(pool, reminder_delivery).await,
            delivery_before,
            "{case}：提醒投递行逐列不变"
        );
        // 之后的空闲轮次不再写第二条收口审计。
        assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
        assert_eq!(audit_count(pool, &sale, "recovery.payment_reminder_closed").await, 1, "{case}");
        assert_eq!((booking(pool, &sale).await, ledger(pool).await), (booking_after, entries));
    }
}

/// 一种相邻形态：把生产写出的行改成该形态的 SQL，以及改回原形态的 SQL。
struct Shape {
    name: &'static str,
    apply: Vec<String>,
    undo: Vec<String>,
}

/// 反例组：在生产端口写出的阻断行上每次只改坏一个条件（维护账号 SQL，不是生产形态），同一实收命令
/// 被拒且账本不变，改回后再试下一种；组末恢复原形态，同一命令提交——被拒的不是夹具本身，而是
/// 被改坏的那一个条件（不变量 6）。失败与结果未知两种基准各跑一组。
async fn refuses_adjacent_shapes(result: Reminder) {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let owner = owner.postgres_pool();
    let env = seed_env(pool).await;
    let payment = Payment::Equipment;
    let (sale, reminder_delivery) = blocked_sale(&store, &env, payment, true, result).await;
    let (_, code) = result.projection();
    let pointer = match result {
        Reminder::Failed => "NULL".to_owned(),
        Reminder::Unknown => format!("'{reminder_delivery}'"),
    };
    let original_payload: Value =
        sqlx::query_scalar("SELECT payload FROM public.deliveries WHERE id = $1")
            .bind(reminder_delivery)
            .one(pool, "读取提醒投递载荷")
            .await;
    let reminder_action: Uuid = sqlx::query_scalar(
        "SELECT id FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(sale.recovery)
    .one(pool, "读取提醒动作")
    .await;
    let (payment_mail, _) = payment_delivery(pool, sale.payment).await;

    let recovery = |assignment: &str| {
        format!(
            "UPDATE public.settlement_recoveries SET {assignment} WHERE id = '{}'",
            sale.recovery
        )
    };
    let restore_recovery = recovery(&format!(
        "stage = 'payment_overdue', blocking_code = '{code}', \
         manual_reconcile_delivery_id = {pointer}"
    ));
    let delivery = |assignment: &str| {
        format!("UPDATE public.deliveries SET {assignment} WHERE id = '{reminder_delivery}'")
    };
    let restore_delivery = delivery(&format!(
        "payload = $fixture${original_payload}$fixture$::jsonb, \
         origin_kind = 'settlement_recovery_action', origin_id = 'recovery:{}'",
        sale.recovery
    ));
    let payload = |path: &str, value: &str| {
        delivery(&format!("payload = jsonb_set(payload, '{{{path}}}', '{value}'::jsonb)"))
    };
    // 同一记录另有失败的非提醒动作；改回时把它删掉（已完成的召回同样不放行，不能只标成已满足）。
    let other_failed = |kind: &str, ordinal: i32| {
        format!(
            "INSERT INTO public.settlement_recovery_actions
                 (id, recovery_id, kind, ordinal, execution_state, state_version,
                  last_error_code, reason, completed_at, created_at, updated_at)
             VALUES (gen_random_uuid(), '{}', '{kind}', {ordinal}, 'failed', 1,
                     'recovery_delivery_failed',
                     CASE WHEN '{kind}' = 'buyer_blacklist' THEN 'fixture' END,
                     now(), now(), now())",
            sale.recovery
        )
    };
    let remove_other = |kind: &str| {
        format!(
            "DELETE FROM public.settlement_recovery_actions
             WHERE recovery_id = '{}' AND kind = '{kind}'",
            sale.recovery
        )
    };
    let on_recovery = |name, assignment: &str| Shape {
        name,
        apply: vec![recovery(assignment)],
        undo: vec![restore_recovery.clone()],
    };
    let on_delivery = |name, apply: String| Shape {
        name,
        apply: vec![apply],
        undo: vec![restore_delivery.clone()],
    };

    let mut shapes = vec![
        on_recovery(
            "阻断码是保留码（证据不符），提醒同时失败",
            "blocking_code = 'evidence_mismatch'",
        ),
        on_recovery(
            "阻断码不是提醒动作的错误码",
            match result {
                Reminder::Failed => "blocking_code = 'recovery_outcome_unknown'",
                Reminder::Unknown => "blocking_code = 'recovery_delivery_failed'",
            },
        ),
        on_recovery(
            "人工核对指针与提醒动作的投影不符",
            &match result {
                Reminder::Failed => format!("manual_reconcile_delivery_id = '{reminder_delivery}'"),
                Reminder::Unknown => "manual_reconcile_delivery_id = NULL".to_owned(),
            },
        ),
        on_recovery(
            "人工核对指针指向别的投递（原付款投递）",
            &format!("manual_reconcile_delivery_id = '{payment_mail}'"),
        ),
        on_recovery("阶段不是付款逾期（等待付款且带阻断码）", "stage = 'awaiting_payment'"),
        on_delivery("提醒投递带 COD", payload("cod", "5")),
        on_delivery("提醒投递带 Credits", payload("credits", "1")),
        on_delivery("提醒投递带附件", payload("attachment_ids", "[\"6600001\"]")),
        on_delivery("提醒投递载荷缺 cod 键", delivery("payload = payload - 'cod'")),
        on_delivery(
            "提醒投递载荷缺 attachment_ids 键",
            delivery("payload = payload - 'attachment_ids'"),
        ),
        on_delivery("提醒投递载荷的 cod 是字符串", payload("cod", "\"0\"")),
        on_delivery("投递不是付款提醒模板", payload("template", "\"lot_watch_outbid\"")),
        on_delivery("投递不是寄出操作", payload("operation", "\"take\"")),
        on_delivery("投递来源种类不是恢复动作", delivery("origin_kind = 'settlement'")),
        on_delivery(
            "投递属于别的恢复记录",
            delivery(&format!("origin_id = 'recovery:{}'", Uuid::new_v4())),
        ),
        on_delivery(
            "投递来源是动作 ID 而不是恢复记录",
            delivery(&format!("origin_id = 'recovery:{reminder_action}'")),
        ),
        Shape {
            name: "提醒动作没有投递",
            apply: vec![
                format!(
                    "UPDATE public.settlement_recovery_actions SET delivery_id = NULL
                     WHERE id = '{reminder_action}'"
                ),
                recovery("manual_reconcile_delivery_id = NULL"),
            ],
            undo: vec![
                format!(
                    "UPDATE public.settlement_recovery_actions
                     SET delivery_id = '{reminder_delivery}' WHERE id = '{reminder_action}'"
                ),
                restore_recovery.clone(),
            ],
        },
    ];
    for (name, kind, ordinal) in [
        ("同一记录的拉黑动作失败", "buyer_blacklist", 2),
        ("同一记录的召回失败且没有确定未外写的投递", "payment_recall", 3),
        ("同一记录的收回 Take 失败", "recover_equipment_take", 1),
    ] {
        shapes.push(Shape {
            name,
            apply: vec![other_failed(kind, ordinal)],
            undo: vec![remove_other(kind)],
        });
    }

    let collecting = collect_command(&store, &sale).await;
    for shape in shapes {
        for sql in &shape.apply {
            fixture(owner, sql, shape.name).await;
        }
        refuse(&store, &env, payment, &sale, &collecting, shape.name).await;
        for sql in &shape.undo {
            fixture(owner, sql, shape.name).await;
        }
    }
    let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "恢复原形态后同一实收命令提交");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    advance_and_close(&store, payment, &sale, Timestamp::now()).await;
}

#[tokio::test]
async fn postgres_payment_receipt_refuses_shapes_adjacent_to_a_failed_reminder_block() {
    refuses_adjacent_shapes(Reminder::Failed).await;
}

#[tokio::test]
async fn postgres_payment_receipt_refuses_shapes_adjacent_to_an_unknown_reminder_block() {
    refuses_adjacent_shapes(Reminder::Unknown).await;
}

/// 反例：阶段是回收中而记录仍带提醒的阻断码。生产里退件接管会按共用口径重算阻断（离开逾期的提醒
/// 不再阻断），这里用 SQL 把回收阶段与阻断码并存的行写出来（不是生产形态），只为固定“例外仅限
/// 付款逾期阶段”。
#[tokio::test]
async fn postgres_payment_receipt_refuses_a_reminder_block_outside_payment_overdue() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let payment = Payment::Equipment;
    let (sale, _) = blocked_sale(&store, &env, payment, true, Reminder::Failed).await;
    let collecting = collect_command(&store, &sale).await;
    let mail = returned_mail(owner.postgres_pool(), &sale).await;
    fixture(
        owner.postgres_pool(),
        &format!(
            "UPDATE public.settlement_recoveries
             SET stage = 'reclaiming', return_mail_id = '{mail}',
                 return_external_mail_id = '{RETURNED_MID}'
             WHERE id = '{}'",
            sale.recovery
        ),
        "回收阶段带提醒阻断码",
    )
    .await;
    refuse(&store, &env, payment, &sale, &collecting, "阶段是回收中").await;
    fixture(
        owner.postgres_pool(),
        &format!(
            "UPDATE public.settlement_recoveries
             SET stage = 'payment_overdue', return_mail_id = NULL, return_external_mail_id = NULL
             WHERE id = '{}'",
            sale.recovery
        ),
        "改回付款逾期",
    )
    .await;
    // 夹具退件没有消费事实，留着会被“付款邮件已有未消费退件”拒绝；一并删掉。
    remove_returned_mail(owner.postgres_pool(), mail).await;
    let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "改回付款逾期后同一实收命令提交");
}

/// 反例：提醒结果未知（人工核对指针属于提醒），付款邮件的系统退件已入站。指针不属于召回时退件
/// 记账不消费它，记录带着未消费的退件停在逾期阶段；本地已有“付款邮件已退回”的事实，实收被拒且
/// 账本不变（不变量 6）。删掉这封退件（维护账号 SQL）后同一实收命令提交——被拒的原因是退件。
#[tokio::test]
async fn postgres_payment_receipt_refuses_a_reminder_block_with_an_unconsumed_payment_return() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let payment = Payment::Equipment;
    let (sale, _) = blocked_sale(&store, &env, payment, true, Reminder::Unknown).await;
    let blocked = recovery_state(pool, &sale).await;
    let collecting = collect_command(&store, &sale).await;

    let mail = returned_mail(owner.postgres_pool(), &sale).await;
    let recorded =
        RecoveryWorkStore::record_due_return(&store, Timestamp::now()).await.expect("退件记账");
    assert!(recorded.is_none(), "指针属于提醒时退件不被消费");
    assert_eq!(recovery_state(pool, &sale).await, blocked, "记录仍停在逾期阶段");
    refuse(&store, &env, payment, &sale, &collecting, "付款邮件已有未消费的系统退件").await;

    remove_returned_mail(owner.postgres_pool(), mail).await;
    let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "去掉退件后同一实收命令提交");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    advance_and_close(&store, payment, &sale, Timestamp::now()).await;
}

/// 反例：没有投递的转人工提醒不放行。动作经生产端口在领取后直接转人工（没有准备过投递），父记录
/// 带它的错误码、指针为空；没有可证明的零资产提醒投递，实收照常被拒（不变量 6）。对照：只清空
/// 阻断投影（维护账号 SQL，不改动作），同一实收命令提交——被拒的原因是这条阻断。
#[tokio::test]
async fn postgres_payment_receipt_refuses_a_manual_reminder_without_a_delivery() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let payment = Payment::Equipment;
    let settled_at = long_settled();
    let sale = seed_sale_at(pool, payment, settled_at, 1).await;
    committed(reconcile(&store, &env, PROPRIETARY, COMPENSATION, CASH).await);
    send_payment(&store, &env, payment, &sale).await;
    let overdue_at = settled_at + Duration::days(7) + Duration::minutes(1);
    store.advance_due_case(overdue_at).await.expect("推进逾期").expect("应推进逾期的恢复记录");
    let now = Timestamp::now();
    let claim = RecoveryWorkStore::claim_due_action(
        &store,
        "reminder-receipt".to_owned(),
        now,
        now + Duration::minutes(2),
    )
    .await
    .expect("领取恢复动作")
    .expect("逾期后应领取到提醒动作");
    RecoveryWorkStore::mark_action_manual_reconcile(
        &store,
        claim,
        "recovery_recipient_missing".to_owned(),
    )
    .await
    .expect("提醒动作转人工");
    let code = Some("recovery_recipient_missing".to_owned());
    assert_eq!(
        recovery_state(pool, &sale).await,
        ("payment_overdue".to_owned(), code.clone(), None)
    );
    assert_eq!(reminder_state(pool, &sale).await, ("manual_reconcile".to_owned(), code, None));

    let collecting = collect_command(&store, &sale).await;
    refuse(&store, &env, payment, &sale, &collecting, "没有投递的转人工提醒").await;
    fixture(
        owner.postgres_pool(),
        &format!(
            "UPDATE public.settlement_recoveries
             SET blocking_code = NULL, manual_reconcile_delivery_id = NULL WHERE id = '{}'",
            sale.recovery
        ),
        "清空阻断投影",
    )
    .await;
    let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "阻断是唯一障碍");
}

/// 夹具退件的 MID。
const RETURNED_MID: &str = "7700456";

/// 写入一封原付款邮件的系统退件（生产由收件扫描写出的形状）；返回入站邮件 ID。
async fn returned_mail(owner: &PgPool, sale: &Sale) -> Uuid {
    let mail_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest,
             received_at, status, decision_code, decision_metadata, processed_at,
             sender, subject)
         VALUES ($1, 'reminder-receipt-returns', $2, 'main', 'delivery', $3,
                 clock_timestamp(), 'accepted',
                 'settlement_recovery_returned', $4, clock_timestamp(),
                 'MoogleMail', $5)",
    )
    .bind(mail_id)
    .bind(RETURNED_MID)
    .bind([4_u8; 32].as_slice())
    .bind(json!({
        "obligation_id": sale.payment.to_string(),
        "credits": 0,
        "cod": 0,
        "attachment_ids": [sale.external_equipment],
    }))
    .bind(format!("[RTS] Auction equipment delivery [{}]", sale.payment))
    .run(owner, "写入退件")
    .await;
    mail_id
}

/// 删除夹具退件（维护账号 SQL；生产里入站事实不删除）。
async fn remove_returned_mail(owner: &PgPool, mail_id: Uuid) {
    sqlx::query("DELETE FROM public.inbound_mail WHERE id = $1")
        .bind(mail_id)
        .run(owner, "删除夹具退件")
        .await;
}

/// 与失败提醒并存的违约召回的形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recall {
    /// 召回失败，投递确定未外写（`recall_unavailable`）。
    Unwritten,
    /// 召回尚未派发，没有投递。
    Undispatched,
    /// 召回已入队，投递还没过发送围栏。
    Queued,
    /// 召回转人工，投递结果未知。
    Unknown,
    /// 召回停在已入队（带阻断的记录不再观察动作），投递结果已未知。
    UnobservedUnknown,
    /// 召回已入队，投递已过发送围栏在途。
    Sending,
    /// 召回已入队，投递已成功。
    Succeeded,
    /// 召回已被观察为真实成功（动作 satisfied，之后提醒才落入失败并投影阻断）。
    ObservedSucceeded,
    /// 召回失败，投递缺少明确的未外写标记。
    FailedUnmarked,
    /// 召回失败，投递的未外写标记齐全，但失败码不是 `recall_unavailable`。
    FailedOtherCode,
    /// 召回停在已入队，投递没过发送围栏就已失败，失败码不是 `recall_unavailable`。
    QueuedFailedOtherCode,
}

impl Recall {
    fn admitted(self) -> bool {
        matches!(self, Self::Unwritten | Self::Undispatched | Self::Queued)
    }

    /// 动作的 (状态, 错误码)。
    fn action(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Unwritten | Self::FailedUnmarked | Self::FailedOtherCode => {
                ("failed", Some("recovery_delivery_failed"))
            }
            Self::Undispatched => ("pending", None),
            Self::Unknown => ("manual_reconcile", Some("recovery_outcome_unknown")),
            Self::Queued
            | Self::UnobservedUnknown
            | Self::Sending
            | Self::Succeeded
            | Self::QueuedFailedOtherCode => ("enqueued", None),
            Self::ObservedSucceeded => ("satisfied", None),
        }
    }

    /// 投递的 (状态, 失败码, 结果元数据)；没有投递时为 None。
    fn delivery(self) -> Option<(&'static str, Option<&'static str>, Value)> {
        let unwritten = json!({
            "stage": "action_preflight", "operation": "return", "category": "recall_unavailable",
            "write_started": false, "outcome_unknown": false,
        });
        let unknown =
            json!({"operation": "return", "write_started": true, "outcome_unknown": true});
        Some(match self {
            Self::Undispatched => return None,
            Self::Unwritten => ("failed", Some("recall_unavailable"), unwritten),
            Self::FailedUnmarked => (
                "failed",
                Some("recall_unavailable"),
                json!({"stage": "action_preflight", "operation": "return", "write_started": false}),
            ),
            Self::FailedOtherCode | Self::QueuedFailedOtherCode => {
                ("failed", Some("recipient_not_found"), unwritten)
            }
            Self::Queued => ("pending", None, json!({})),
            Self::Unknown | Self::UnobservedUnknown => {
                ("manual_reconcile", Some("transport_timeout"), unknown)
            }
            Self::Sending => ("sending", None, json!({})),
            Self::Succeeded | Self::ObservedSucceeded => {
                ("succeeded", None, json!({"operation": "return"}))
            }
        })
    }

    /// 投递是否已过发送围栏（`sending_at` 非空）。
    fn fenced(self) -> bool {
        !matches!(self, Self::Queued | Self::QueuedFailedOtherCode)
    }
}

/// 把恢复记录写成“已判违约并建立召回”，召回动作与它的投递取给定形态（维护账号 SQL）。生产里这种
/// 并存来自：提醒经 Admin 重试回到已入队、买家此时已被停用而判了违约，或提醒与召回在同一轮被领取
/// 后先后落定；父记录的阻断仍是提醒的投影。重复调用改写同一召回动作与投递。
async fn set_recall(owner: &PgPool, sale: &Sale, recall: Recall) {
    let (state, error) = recall.action();
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT delivery_id FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_recall'",
    )
    .bind(sale.recovery)
    .fetch_optional(owner)
    .await
    .expect("读取召回动作")
    .flatten();
    let delivery_id = match (recall.delivery(), existing) {
        (None, _) => None,
        (Some(_), Some(existing)) => Some(existing),
        (Some(_), None) => {
            let delivery_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO public.deliveries
                    (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
                     status, fencing_version, attempt_count)
                 VALUES ($1, $2, decode(repeat('78', 32), 'hex'), 'settlement_recovery_action', $3,
                         'Winner', $4, 'pending', 1, 0)",
            )
            .bind(delivery_id)
            .bind(Uuid::new_v4())
            .bind(format!("recovery:{}", sale.recovery))
            .bind(json!({
                "schema_version": 1, "operation": "return", "world": "main",
                "external_mail_id": sale.mail_id, "credits": 0, "cod": BUYER,
                "attachment_ids": [sale.external_equipment],
            }))
            .run(owner, "写入召回投递")
            .await;
            Some(delivery_id)
        }
    };
    if let (Some(delivery_id), Some((status, failure_code, metadata))) =
        (delivery_id, recall.delivery())
    {
        sqlx::query(
            "UPDATE public.deliveries
             SET status = $2,
                 lease_token = CASE WHEN $2 = 'sending' THEN gen_random_uuid() END,
                 lease_expires_at = CASE WHEN $2 = 'sending'
                                         THEN clock_timestamp() + interval '1 hour' END,
                 claimed_at = CASE WHEN $2 <> 'pending' THEN clock_timestamp() END,
                 sending_at = CASE WHEN $6 THEN clock_timestamp() END,
                 completed_at = CASE WHEN $2 NOT IN ('pending', 'sending')
                                     THEN clock_timestamp() END,
                 failure_code = $3,
                 external_reference = CASE WHEN $2 = 'succeeded'
                                           THEN 'mooglemail:main:return:' || $5 END,
                 result_metadata = $4,
                 updated_at = clock_timestamp()
             WHERE id = $1",
        )
        .bind(delivery_id)
        .bind(status)
        .bind(failure_code)
        .bind(metadata)
        .bind(&sale.mail_id)
        .bind(recall.fenced())
        .run(owner, "改写召回投递")
        .await;
    }
    sqlx::query(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, state_version, expected_cod,
             expected_attachment_ids, delivery_id, last_error_code, completed_at, proof_kind,
             proof_reference, proof_digest, proof_observed_at)
         VALUES (gen_random_uuid(), $1, 'payment_recall', 3, $2, 1, $3, $4, $5, $6,
                 CASE WHEN $2 IN ('failed', 'manual_reconcile', 'satisfied')
                      THEN clock_timestamp() END,
                 CASE WHEN $2 = 'satisfied' THEN 'delivery_recovery_recall_succeeded' END,
                 CASE WHEN $2 = 'satisfied' THEN $7 END,
                 CASE WHEN $2 = 'satisfied' THEN decode(repeat('c5', 32), 'hex') END,
                 CASE WHEN $2 = 'satisfied' THEN clock_timestamp() END)
         ON CONFLICT (recovery_id, kind) DO UPDATE
         SET execution_state = EXCLUDED.execution_state, delivery_id = EXCLUDED.delivery_id,
             last_error_code = EXCLUDED.last_error_code, completed_at = EXCLUDED.completed_at,
             proof_kind = EXCLUDED.proof_kind, proof_reference = EXCLUDED.proof_reference,
             proof_digest = EXCLUDED.proof_digest,
             proof_observed_at = EXCLUDED.proof_observed_at",
    )
    .bind(sale.recovery)
    .bind(state)
    .bind(BUYER)
    .bind(vec![sale.external_equipment.clone()])
    .bind(delivery_id)
    .bind(error)
    .bind(&sale.mail_id)
    .run(owner, "写入召回动作")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET payment_default_at = COALESCE(payment_default_at, clock_timestamp()) WHERE id = $1",
    )
    .bind(sale.recovery)
    .run(owner, "写入违约时刻")
    .await;
}

/// 召回动作的 (状态, 证明种类)。
async fn recall_state(pool: &PgPool, sale: &Sale) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT execution_state, proof_kind FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_recall'",
    )
    .bind(sale.recovery)
    .one(pool, "读取召回动作")
    .await
}

/// 提醒失败与违约召回并存。确定未外写的召回、尚未派发的召回、投递还没过发送围栏的召回不挡实收，
/// 推进同时收口召回与提醒并清阻断。召回结果未知（已观察或因阻断未被观察）、投递在途、已成功
/// （未被观察或已被观察为 satisfied）、缺少未外写标记、失败码不是 `recall_unavailable`（动作已失败，
/// 或动作仍在已入队而投递没过发送围栏就已失败）时实收照常被拒（不变量 4、6）；把召回改成确定
/// 未外写的形态后同一命令提交，证明被拒的是召回的形态。
#[tokio::test]
async fn postgres_payment_receipt_with_a_reminder_block_follows_the_recall_shape() {
    for recall in [
        Recall::Unwritten,
        Recall::Undispatched,
        Recall::Queued,
        Recall::Unknown,
        Recall::UnobservedUnknown,
        Recall::Sending,
        Recall::Succeeded,
        Recall::ObservedSucceeded,
        Recall::FailedUnmarked,
        Recall::FailedOtherCode,
        Recall::QueuedFailedOtherCode,
    ] {
        let (_database, owner, store) = TestDatabase::owner_runtime().await;
        let pool = store.postgres_pool();
        let env = seed_env(pool).await;
        let payment = Payment::Equipment;
        let (sale, _) = blocked_sale(&store, &env, payment, true, Reminder::Failed).await;
        let blocked = recovery_state(pool, &sale).await;
        set_recall(owner.postgres_pool(), &sale, recall).await;
        assert_eq!(recovery_state(pool, &sale).await, blocked, "{recall:?}：阻断仍是提醒的投影");

        let collecting = collect_command(&store, &sale).await;
        if !recall.admitted() {
            refuse(&store, &env, payment, &sale, &collecting, &format!("{recall:?}")).await;
            set_recall(owner.postgres_pool(), &sale, Recall::Unwritten).await;
        }
        let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
        assert_eq!(booked, "committed", "{recall:?}");
        assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));

        advance_and_close(&store, payment, &sale, Timestamp::now()).await;
        assert_eq!(
            recall_state(pool, &sale).await,
            ("satisfied".to_owned(), Some("recovery_recall_payment_observed".to_owned())),
            "{recall:?}：召回按付款成立收口"
        );
    }
}

/// 重寄轮：提醒在首轮失败，COD 被退回并收回，恢复 owner 重寄后再次逾期，到期推进把仍然失败的提醒
/// 重新投影为阻断（形态与首轮相同）；买家此时付款，实收提交并收口。退件接管与收回动作用 SQL 写出
/// （生产由退件记账与收回观察写出，并按共用口径重算阻断：离开逾期的提醒不再阻断）；重寄、再次
/// 逾期的投影、实收与收口都走生产端口。
#[tokio::test]
async fn postgres_payment_receipt_passes_a_reminder_block_restored_in_the_resend_round() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let payment = Payment::Equipment;
    let (sale, _) = blocked_sale(&store, &env, payment, true, Reminder::Failed).await;
    let (delivery, _) = payment_delivery(pool, sale.payment).await;

    let mail = returned_mail(owner.postgres_pool(), &sale).await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'reclaiming', state_version = state_version + 1, blocking_code = NULL,
             return_mail_id = $2, return_external_mail_id = $3,
             custody_proof_kind = 'delivery_recovery_take_succeeded',
             custody_proof_reference = $3, custody_proof_digest = decode(repeat('c4', 32), 'hex'),
             custody_proof_observed_at = clock_timestamp(),
             cod_return_count = 1, cod_return_limit = 2, updated_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(sale.recovery)
    .bind(mail)
    .bind(RETURNED_MID)
    .run(owner.postgres_pool(), "恢复记录进入回收中")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_recovery_return_consumptions
            (return_mail_id, recovery_id, recorded_at)
         VALUES ($1, $2, clock_timestamp())",
    )
    .bind(mail)
    .bind(sale.recovery)
    .run(owner.postgres_pool(), "写入退件消费事实")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, state_version, source_mail_id,
             expected_attachment_ids, proof_kind, proof_reference, proof_digest,
             proof_observed_at, created_at, updated_at, completed_at)
         VALUES ($1, $2, 'reclaim_equipment_take', 1, 'satisfied', 2, $3, $4,
                 'delivery_recovery_take_succeeded', $5, decode(repeat('c4', 32), 'hex'),
                 clock_timestamp(), clock_timestamp(), clock_timestamp(), clock_timestamp())",
    )
    .bind(Uuid::new_v4())
    .bind(sale.recovery)
    .bind(mail)
    .bind(vec![sale.external_equipment.clone()])
    .bind(RETURNED_MID)
    .run(owner.postgres_pool(), "写入已满足的回收动作")
    .await;

    let resent = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("未达上限的退回必须重寄")
        .expect("应领取到待重寄的恢复记录");
    assert_eq!(resent.stage, RecoveryStage::AwaitingPayment);
    assert_eq!(recovery_state(pool, &sale).await, ("awaiting_payment".to_owned(), None, None));
    // 重寄是一封新邮件，Sent MID 与首寄不同。
    let sale = Sale { mail_id: "8809002".to_owned(), ..sale };
    let template = json!("settlement_winner_equipment_cod");
    let sending = reclaim_payment(&store, &env, payment, &sale, delivery, template).await;
    fence_payment(&store, &env, payment, &sending).await;
    finish_payment(&store, &sale, sending).await;

    let deadline: Timestamp = sqlx::query_scalar(
        "SELECT payment_deadline_at FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(sale.recovery)
    .one(pool, "读取重寄后的付款截止")
    .await;
    let overdue_again = deadline + Duration::minutes(1);
    let advanced = store
        .advance_due_case(overdue_again)
        .await
        .expect("重寄轮到期推进")
        .expect("应推进再次逾期的恢复记录");
    assert_eq!(advanced.stage, RecoveryStage::PaymentOverdue);
    assert_eq!(
        recovery_state(pool, &sale).await,
        ("payment_overdue".to_owned(), Some("recovery_delivery_failed".to_owned()), None),
        "失败的提醒重新投影为阻断"
    );
    assert_eq!(audit_count(pool, &sale, "recovery.payment_reminder_block_restored").await, 1);

    let collecting = collect_command(&store, &sale).await;
    let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "重新投影的提醒阻断同样不挡实收");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    advance_and_close(&store, payment, &sale, overdue_again + Duration::minutes(1)).await;
}

/// Admin 在投递台重试失败的提醒投递（生产端口）。
async fn retry_reminder(
    store: &DatabaseStore,
    delivery_id: Uuid,
) -> Result<DeliveryAdminResult, ApplicationError> {
    let fencing_version: i64 =
        sqlx::query_scalar("SELECT fencing_version FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(store.postgres_pool(), "读取提醒投递 fence")
            .await;
    let action = DeliveryAdminAction::RetryFailed;
    store
        .execute(DeliveryAdminCommand {
            command_id: Uuid::new_v4(),
            delivery_id,
            expected_fencing_version: fencing_version,
            action,
            external_reference: None,
            failure_code: None,
            actor_id: "admin".to_owned(),
            request_id: None,
            request_hash: action.request_hash(delivery_id, fencing_version, None, None, "admin"),
        })
        .await
}

/// 实收与 Admin 重试提醒投递的先后与并发。两者都先锁恢复记录行，串行执行：
/// - 重试先到：阻断清空、提醒回到已入队，实收走阻断为空的路径；
/// - 重试落在“实收已提交、推进尚未执行”的窗口：重试照常生效（它不看付款），提醒回到已入队，推进
///   不收口已入队的提醒——这封提醒可能寄给已付款的买家，是登记在案的既有窗口，本用例固定它；
/// - 推进收口之后：重试被拒，提醒投递不动；
/// - 并发提交：无论谁先，付款都只入账一次，记录照常完成。
#[tokio::test]
async fn postgres_payment_receipt_and_admin_reminder_retry_serialize_on_the_recovery() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Order {
        RetryFirst,
        RetryInWindow,
        RetryAfterClosure,
        Concurrent,
    }
    let payment = Payment::Equipment;
    for order in
        [Order::RetryFirst, Order::RetryInWindow, Order::RetryAfterClosure, Order::Concurrent]
    {
        let (_database, store) = TestDatabase::runtime().await;
        let pool = store.postgres_pool();
        let env = seed_env(pool).await;
        let (sale, reminder_delivery) =
            blocked_sale(&store, &env, payment, true, Reminder::Failed).await;
        let collecting = collect_command(&store, &sale).await;
        let requeued = ("payment_overdue".to_owned(), None, None);
        let retried = match order {
            Order::RetryFirst => {
                let retried = retry_reminder(&store, reminder_delivery).await.expect("重试先到");
                assert_eq!(recovery_state(pool, &sale).await, requeued, "{order:?}：重试清空阻断");
                let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
                assert_eq!(booked, "committed", "{order:?}");
                Some(retried)
            }
            Order::RetryInWindow => {
                let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
                assert_eq!(booked, "committed", "{order:?}");
                let retried = retry_reminder(&store, reminder_delivery).await.expect("窗口内重试");
                assert_eq!(recovery_state(pool, &sale).await, requeued, "{order:?}");
                Some(retried)
            }
            Order::RetryAfterClosure => {
                let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
                assert_eq!(booked, "committed", "{order:?}");
                None
            }
            Order::Concurrent => {
                let (booked, retried) = tokio::join!(
                    collect(&store, &env, payment, &sale, &collecting, CASH),
                    retry_reminder(&store, reminder_delivery)
                );
                if booked != "committed" {
                    // 与重试的串行化冲突耗尽重试时由 Worker 的下一轮原样重试同一命令。
                    let again = collect(&store, &env, payment, &sale, &collecting, CASH).await;
                    assert_eq!(again, "committed", "{order:?}：首次结果 {booked}");
                }
                retried.ok()
            }
        };
        assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
        let entries = ledger(pool).await;

        let advanced = store
            .advance_due_case(Timestamp::now())
            .await
            .expect("付款成立后的推进")
            .expect("应推进已付款的恢复记录");
        assert!(advanced.completed, "{order:?}");
        assert_eq!(recovery_state(pool, &sale).await, ("completed".to_owned(), None, None));
        let (reminder, _, proof) = reminder_state(pool, &sale).await;
        let delivery_status: String =
            sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
                .bind(reminder_delivery)
                .one(pool, "读取提醒投递状态")
                .await;
        match retried {
            Some(result) => {
                assert_eq!(result.snapshot.status, DeliveryStatus::Pending, "{order:?}");
                assert_eq!(
                    (reminder.as_str(), proof.as_deref(), delivery_status.as_str()),
                    ("enqueued", None, "pending"),
                    "{order:?}：重排后的提醒留给投递与观察，推进不收口"
                );
            }
            None => {
                assert_eq!(
                    (reminder.as_str(), proof.as_deref(), delivery_status.as_str()),
                    ("satisfied", Some("recovery_reminder_payment_observed"), "failed"),
                    "{order:?}"
                );
                // 收口之后的重试被拒，提醒投递保持失败。
                let before = delivery_row(pool, reminder_delivery).await;
                retry_reminder(&store, reminder_delivery).await.expect_err("收口后重试被拒");
                assert_eq!(delivery_row(pool, reminder_delivery).await, before, "{order:?}");
            }
        }
        // 没有第二次入账：同一命令重放后账本不变。
        let replayed = collect(&store, &env, payment, &sale, &collecting, CASH).await;
        assert_eq!(replayed, "committed", "{order:?}：重放");
        assert_eq!(
            (booking(pool, &sale).await, ledger(pool).await),
            (("satisfied".to_owned(), 1, SELLER_AMOUNT), entries),
            "{order:?}"
        );
    }
}

/// 邮件凭据作用域为 shared 的环境：同一账号在 main 与 isekai 的观察都可接受（内部交付需要 isekai
/// 的在库观察）。
async fn seed_shared_env(pool: &PgPool) -> Env {
    let credential = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id, fingerprint,
             status, state_version, player_name)
         VALUES ($1, 'mail_cookie', 'mooglemail:shared', 'reminder-receipt', $2, $3, 'test-key',
                 'reminder-receipt', 'active', 1, $4)",
    )
    .bind(credential)
    .bind(vec![1_u8])
    .bind(vec![0_u8; 12])
    .bind(super::BOT)
    .run(pool, "写入合成邮件凭据")
    .await;
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', $1, now())",
    )
    .bind(GENERATION)
    .run(pool, "写入邮件运行代际")
    .await;
    Env { credential }
}

/// 内部交付的证据：同一认证账号的身份，加上该账号在装备所在世界对这件装备的在库观察。
fn handoff_evidence(
    env: &Env,
    command: &SettlementInternalCommand,
) -> SettlementInternalEvidenceSnapshot {
    let claim = &command.claim;
    let mut snapshot = evidence(
        env,
        command.command_id,
        InternalEvidencePurpose::SettlementClaim {
            obligation_id: claim.obligation_id.as_uuid(),
            claim_token: claim.claim_token,
            claim_fencing: claim.claim_fencing,
            state_version: claim.state_version,
        },
        None,
        None,
    );
    snapshot.identity.world = claim.world;
    snapshot.identity.digest = snapshot.identity.compute_digest();
    let mut binding = snapshot.identity.clone();
    binding.world = claim.equipment_world;
    binding.digest = binding.compute_digest();
    let mut equipment = VerifiedMailEquipmentPresence {
        binding,
        equipment_id: claim.equipment_id,
        external_equipment_id: claim.external_equipment_id.clone(),
        category: "weapon_1handed".to_owned(),
        observed_at: snapshot.observed_from,
        digest: [0; 32],
    };
    equipment.digest = equipment.compute_digest();
    snapshot.equipment = Some(equipment);
    snapshot.digest = snapshot.compute_digest();
    snapshot
}

/// 例外只限付款实收，装备交付（handoff）的内部履约不放行：isekai 载体 COD 的实收提交后、推进之前，
/// 交付的内部履约仍被恢复图的后继校验以 Conflict 拒绝；推进清空阻断后同一命令提交。
///
/// 不是生产形态：有载体 COD 实收的成交买家是外部玩家，交付走外部邮件（实收后即可领取，见
/// `postgres_payment_receipt_passes_an_overdue_reminder_block`）；内部交付只用于 Bot 自己中标。这里
/// 在实收之后用 SQL 把赢家改绑为 Bot，只为让交付的内部履约走到图校验。图校验之前的各道校验与阻断
/// 无关（推进之后同一命令通过即可证明），图校验之后的资产冲突门对同一阻断返回的是 Unproven，
/// 所以推进之前的 Conflict 只能来自后继校验。
#[tokio::test]
async fn postgres_internal_handoff_stays_refused_until_the_reminder_block_is_lifted() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_shared_env(pool).await;
    let payment = Payment::Carrier;
    let (sale, _) = blocked_sale(&store, &env, payment, true, Reminder::Failed).await;
    let blocked = recovery_state(pool, &sale).await;
    let collecting = collect_command(&store, &sale).await;
    let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed");

    let changed = sqlx::query(
        "UPDATE public.users
         SET username = $2, state_version = state_version + 1, updated_at = now()
         WHERE id = (SELECT recipient_user_id FROM public.settlement_obligations WHERE id = $1)",
    )
    .bind(sale.payment)
    .bind(super::BOT)
    .run(pool, "赢家改绑为 Bot")
    .await;
    assert_eq!(changed.rows_affected(), 1);
    let handoff = sale.handoff.expect("isekai 成交带交付义务");
    let claim = claim_obligation(&store, handoff).await;
    let recipient_version: i64 =
        sqlx::query_scalar("SELECT state_version FROM public.users WHERE id = $1")
            .bind(claim.recipient_user_id.expect("交付收件人"))
            .one(pool, "读取收件人版本")
            .await;
    let command = SettlementInternalCommand::new(
        claim,
        Some(u64::try_from(recipient_version).expect("版本非负")),
        false,
    )
    .expect("内部交付命令");

    assert_eq!(recovery_state(pool, &sale).await, blocked, "实收之后阻断仍在");
    let refused = SettlementInternalFulfillmentStore::satisfy_internal(
        &store,
        &command,
        &handoff_evidence(&env, &command),
    )
    .await;
    assert!(
        matches!(refused, Ok(SettlementInternalCommitOutcome::RolledBack(FundingError::Conflict))),
        "阻断未清时交付的内部履约被后继校验拒绝"
    );
    let state: String = sqlx::query_scalar(
        "SELECT execution_state FROM public.settlement_obligation_fulfillments
         WHERE obligation_id = $1",
    )
    .bind(handoff)
    .one(pool, "读取交付履约")
    .await;
    assert_eq!(state, "pending");

    advance_and_close(&store, payment, &sale, Timestamp::now()).await;
    let delivered = SettlementInternalFulfillmentStore::satisfy_internal(
        &store,
        &command,
        &handoff_evidence(&env, &command),
    )
    .await;
    match delivered {
        Ok(SettlementInternalCommitOutcome::Committed) => {}
        Ok(SettlementInternalCommitOutcome::FundingDeferred) => panic!("交付不应延后"),
        Ok(SettlementInternalCommitOutcome::RolledBack(error)) | Err(error) => {
            panic!("阻断清空后同一命令应提交：{error:?}")
        }
    }
}
