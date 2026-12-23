//! 收款预留事实表的数据库守卫、并发交错与退回重寄。
//!
//! 预留行只由追加额度的对账与新来源同事务写入；本文件直接以运行账号与 owner 身份操作该表，验证
//! 插入守卫逐条失败关闭、只追加触发器与权限各自生效，并用锁交错固定对账与实收、对账与寄出之间
//! 的先后（不变量 2、3、6、8）。

use std::assert_matches;

use auction_application::delivery::{DeliverySendResult, DeliveryWorkStore};
use auction_application::recovery::RecoveryResolutionStore;
use auction_application::settlement::{FundingCommitOutcome, FundingError};
use auction_domain::RecoveryStage;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    BUYER, CASH, COMPENSATION, Env, PROPRIETARY, Payment, SELLER_AMOUNT, Sale, UID, booking,
    claim_payment, collect, collect_command, committed, expire_claims, fence_payment,
    finish_payment, ledger, payment_delivery, pool_allocation, reclaim_payment, reconcile,
    reconcile_command, reserves, seed_env, seed_sale, seed_sale_at, send_payment,
    sent_after_boundary, submit,
};
use crate::support::TestDatabase;
use crate::support::lock_waiters::blocked_by_observed;
use crate::support::query_ext::{FetchExt, RunExt};

const INSUFFICIENT_PRIVILEGE: &str = "42501";
const CHECK_VIOLATION: &str = "23514";
const UNIQUE_VIOLATION: &str = "23505";
/// 只追加触发器 `reject_append_only_ledger_mutation_000155` 的错误码。
const APPEND_ONLY: &str = "55000";

/// 一行待插入的预留。
#[derive(Clone)]
struct Row {
    source: Uuid,
    uid: String,
    payment: Uuid,
    delivery: Uuid,
    sending_at: Timestamp,
    face: i64,
}

/// 数据库错误的 (SQLSTATE, 约束名)；成功返回 `None`。
fn rejection(
    result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
) -> Option<(String, String)> {
    let error = result.err()?;
    let database = error.as_database_error().unwrap_or_else(|| panic!("非数据库错误：{error}"));
    Some((
        database.code().map_or_default(std::borrow::Cow::into_owned),
        database.constraint().unwrap_or_default().to_owned(),
    ))
}

async fn insert<'c, E>(executor: E, row: &Row) -> Option<(String, String)>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    rejection(
        sqlx::query(
            "INSERT INTO public.settlement_funding_collection_reserves
                (source_id, uid, payment_obligation_id, delivery_id, sending_at, face_amount)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(row.source)
        .bind(&row.uid)
        .bind(row.payment)
        .bind(row.delivery)
        .bind(row.sending_at)
        .bind(row.face)
        .execute(executor)
        .await,
    )
}

async fn statement(pool: &PgPool, sql: &'static str) -> Option<(String, String)> {
    rejection(sqlx::query(sql).execute(pool).await)
}

fn guard(constraint: &str) -> Option<(String, String)> {
    Some((CHECK_VIOLATION.to_owned(), constraint.to_owned()))
}

/// 本 UID 某种来源的 ID，按建立时刻排序。
async fn sources(pool: &PgPool, kind: &str) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT id FROM public.settlement_funding_sources
         WHERE uid = $1 AND kind = $2 ORDER BY created_at",
    )
    .bind(UID)
    .bind(kind)
    .all(pool, "读取资金来源")
    .await
}

/// 反例：以运行账号直接插入预留行，守卫逐条以 23514 与各自的约束名拒绝；生产形状的行通过守卫
/// （随后撞主键）。运行账号没有 UPDATE、DELETE、TRUNCATE 权限；owner 执行时被只追加触发器拒绝。
#[tokio::test]
async fn postgres_funds_reconcile_collection_reserve_guard_and_append_only() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let at = Timestamp::now() - Duration::hours(2);
    let open = seed_sale_at(pool, Payment::Equipment, at, 1).await;
    let booked = seed_sale_at(pool, Payment::Equipment, at, 2).await;
    for sale in [&open, &booked] {
        expire_claims(pool).await;
        send_payment(&store, &env, Payment::Equipment, sale).await;
    }
    committed(reconcile(&store, &env, 0, 2 * COMPENSATION, CASH).await);
    expire_claims(pool).await;
    let collecting = collect_command(&store, &booked).await;
    let outcome = collect(&store, &env, Payment::Equipment, &booked, &collecting, CASH).await;
    assert_eq!(outcome, "committed");
    let reconciliations = sources(pool, "reconciliation").await;
    let [opening, top_up] = reconciliations[..] else {
        panic!("应有开户与追加两条来源")
    };
    let collected = sources(pool, "collected_payment").await[0];
    let existing = reserves(pool).await;
    assert_eq!(existing.len(), 2);

    let (delivery, sending_at) = payment_delivery(pool, open.payment).await;
    let valid = Row {
        source: top_up,
        uid: UID.to_owned(),
        payment: open.payment,
        delivery,
        sending_at: sending_at.expect("已寄出"),
        face: BUYER,
    };
    assert_eq!(
        insert(pool, &valid).await,
        Some((
            UNIQUE_VIOLATION.to_owned(),
            "settlement_funding_collection_reserves_pkey".to_owned()
        )),
        "生产形状的行通过守卫，同一来源下同一付款不可重复登记"
    );
    let (booked_delivery, booked_sent) = payment_delivery(pool, booked.payment).await;
    let cases = [
        ("来源种类不是 reconciliation", Row { source: collected, ..valid.clone() }, "source"),
        ("UID 不符", Row { uid: "9999".to_owned(), ..valid.clone() }, "source"),
        ("寄出晚于来源", Row { source: opening, ..valid.clone() }, "time"),
        ("面额不等", Row { face: BUYER + 1, ..valid.clone() }, "payment"),
        (
            "寄出时刻不等",
            Row { sending_at: valid.sending_at - Duration::seconds(1), ..valid.clone() },
            "payment",
        ),
        ("投递不是当前派发", Row { delivery: booked_delivery, ..valid.clone() }, "payment"),
        (
            "付款已入账",
            Row {
                payment: booked.payment,
                delivery: booked_delivery,
                sending_at: booked_sent.expect("已寄出"),
                ..valid.clone()
            },
            "payment",
        ),
        (
            "不是拍卖付款义务",
            Row { payment: open.payout, face: SELLER_AMOUNT, ..valid.clone() },
            "payment",
        ),
    ];
    for (reason, row, constraint) in cases {
        assert_eq!(
            insert(pool, &row).await,
            guard(&format!("funding_collection_reserve_{constraint}")),
            "{reason}"
        );
    }

    // 守卫的后两段在 owner 事务里各自构造后回滚：寄售合同义务（合同列非空），以及“已有实收绑定
    // 但履约尚未 satisfied”的付款。
    let mut consignment = owner.postgres_pool().begin().await.expect("开启 owner 事务");
    for sql in [
        "ALTER TABLE public.settlement_obligations DISABLE TRIGGER USER",
        "ALTER TABLE public.settlement_obligations
            DROP CONSTRAINT c5_obligation_origin_ck,
            DROP CONSTRAINT c5_obligation_contract_fk,
            DROP CONSTRAINT c5_obligation_equipment_fk,
            DROP CONSTRAINT c5_obligation_world_fk",
    ] {
        sqlx::query(sql).run(&mut *consignment, "放开合同列约束（事务内，随后回滚）").await;
    }
    sqlx::query("UPDATE public.settlement_obligations SET contract_id = $2 WHERE id = $1")
        .bind(open.payment)
        .bind(Uuid::new_v4())
        .run(&mut *consignment, "把付款义务改成合同来源")
        .await;
    assert_eq!(
        insert(&mut *consignment, &valid).await,
        guard("funding_collection_reserve_payment"),
        "寄售义务"
    );
    consignment.rollback().await.expect("回滚");

    let mut bound = owner.postgres_pool().begin().await.expect("开启 owner 事务");
    sqlx::query(
        "INSERT INTO public.settlement_funding_receipts
            (source_id, uid, payment_obligation_id, delivery_id, external_mail_id, evidence)
         VALUES ($1, $2, $3, $4, '424242', '{}'::jsonb)",
    )
    .bind(top_up)
    .bind(UID)
    .bind(open.payment)
    .bind(delivery)
    .run(&mut *bound, "构造已有实收绑定、履约未 satisfied 的付款")
    .await;
    assert_eq!(
        insert(&mut *bound, &valid).await,
        guard("funding_collection_reserve_unbooked"),
        "已有实收绑定"
    );
    bound.rollback().await.expect("回滚");

    // 权限：运行账号只有 SELECT、INSERT。
    for sql in [
        "UPDATE public.settlement_funding_collection_reserves SET face_amount = face_amount + 1",
        "DELETE FROM public.settlement_funding_collection_reserves",
        "TRUNCATE public.settlement_funding_collection_reserves",
    ] {
        assert_eq!(
            statement(pool, sql).await.map(|(code, _)| code).as_deref(),
            Some(INSUFFICIENT_PRIVILEGE),
            "运行账号：{sql}"
        );
        assert_eq!(
            statement(owner.postgres_pool(), sql).await.map(|(code, _)| code).as_deref(),
            Some(APPEND_ONLY),
            "owner 被只追加触发器拒绝：{sql}"
        );
    }
    assert_eq!(reserves(pool).await, existing, "全部反例之后预留表没有变化");
}

/// 会话 PID 与它持有的事务，用作锁交错的闸。
async fn gate<'a>(
    pool: &'a PgPool,
    lock: &str,
    id: Option<Uuid>,
) -> (sqlx::Transaction<'a, sqlx::Postgres>, i32) {
    let mut tx = pool.begin().await.expect("开启闸事务");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").one(&mut *tx, "读取 PID").await;
    let query = sqlx::query(sqlx::AssertSqlSafe(lock.to_owned()));
    match id {
        Some(id) => query.bind(id).run(&mut *tx, "闸事务加锁").await,
        None => query.run(&mut *tx, "闸事务加锁").await,
    };
    (tx, pid)
}

const WORLDS_LOCK: &str = "SELECT id FROM public.worlds ORDER BY id FOR UPDATE";
const DELIVERY_LOCK: &str = "SELECT id FROM public.deliveries WHERE id = $1 FOR UPDATE";

/// 并发，对账先于实收：两者都排在 worlds 锁上，对账先到。对账提交后实收事务的快照已旧，在账户
/// 行上遇到串行化冲突并重试，重试读到新来源与预留行，入账。
#[tokio::test]
async fn postgres_funds_reconcile_top_up_committing_first_lets_the_waiting_collection_book() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let sale = seed_sale(pool, Payment::Equipment).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;
    let collecting = collect_command(&store, &sale).await;
    let (_, command) = reconcile_command(&store, 0, COMPENSATION).await;

    let (blocker, pid) = gate(pool, WORLDS_LOCK, None).await;
    let (topped, booked, ()) = tokio::join!(
        submit(&store, &env, &command, CASH),
        async {
            assert!(blocked_by_observed(pool, pid, 1).await, "对账应先排在 worlds 锁上");
            collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await
        },
        async {
            assert!(blocked_by_observed(pool, pid, 2).await, "实收应排在对账之后");
            blocker.commit().await.expect("放行");
        }
    );
    let funded = committed(topped);
    assert_eq!(booked, "committed", "实收重试后读到预留行并入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    let rows = reserves(pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((Some(rows[0].0), rows[0].1), (funded.source_id, sale.payment));
    assert_eq!(pool_allocation(pool, "compensation").await, 0);
}

/// 并发，实收先于对账：实收先提交，对账事务重试后按新快照重算预览，摘要已变，返回 Conflict 且
/// 不留任何写入（没有来源、分录、命令与预留行）。
#[tokio::test]
async fn postgres_funds_reconcile_collection_committing_first_conflicts_the_waiting_top_up() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    // 开户时补偿已注资，实收不需要等追加。
    let sale = seed_sale(pool, Payment::Equipment).await;
    committed(reconcile(&store, &env, PROPRIETARY, COMPENSATION, CASH).await);
    send_payment(&store, &env, Payment::Equipment, &sale).await;
    let collecting = collect_command(&store, &sale).await;
    let (preview, command) = reconcile_command(&store, 1, 0).await;
    assert_eq!(preview.collection_reserve_lots.len(), 1, "对账的预览点名了这笔在途付款");
    let before = ledger(pool).await;

    let (blocker, pid) = gate(pool, WORLDS_LOCK, None).await;
    let (booked, topped, ()) = tokio::join!(
        collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH),
        async {
            assert!(blocked_by_observed(pool, pid, 1).await, "实收应先排在 worlds 锁上");
            submit(&store, &env, &command, CASH).await
        },
        async {
            assert!(blocked_by_observed(pool, pid, 2).await, "对账应排在实收之后");
            blocker.commit().await.expect("放行");
        }
    );
    assert_eq!(booked, "committed");
    assert_matches!(topped, FundingCommitOutcome::RolledBack(FundingError::Conflict));
    let after = ledger(pool).await;
    assert_eq!((after.0, after.2), (before.0, before.2), "被拒的对账没有来源与命令");
    assert_eq!(reserves(pool).await, Vec::new(), "已入账的付款不登记预留");
    assert_eq!(pool_allocation(pool, "proprietary").await, PROPRIETARY);
}

/// 在途付款中“寄出不晚于某条 opening 来源、且该来源没有为它登记预留”的笔数；对账与寄出无论如何
/// 交错都必须为 0，否则这笔付款永远无法入账。
async fn stranded_in_flight(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*)
         FROM public.settlement_obligations o
         JOIN public.settlement_obligation_fulfillments f ON f.obligation_id = o.id
         JOIN public.deliveries d ON d.id = f.delivery_id
         JOIN public.settlement_funding_sources s ON s.uid = $1 AND s.kind = 'reconciliation'
         WHERE o.obligation_kind IN ('winner_equipment_cod', 'winner_payment_carrier_cod')
           AND f.execution_state <> 'satisfied'
           AND d.sending_at IS NOT NULL
           AND d.sending_at <= s.created_at
           AND NOT EXISTS (
               SELECT 1 FROM public.settlement_funding_collection_reserves r
               WHERE r.source_id = s.id AND r.payment_obligation_id = o.id
                 AND r.delivery_id = d.id AND r.sending_at = d.sending_at)",
    )
    .bind(UID)
    .one(pool, "清点被边界困住的在途付款")
    .await
}

/// 开户后有一笔已领取、尚未过发送围栏的付款投递，以及按此刻预览生成的追加命令。
async fn claimed_before_top_up(
    store: &DatabaseStore,
    env: &Env,
) -> (Sale, super::Sending, auction_application::settlement::FundingReconciliationCommand) {
    let pool = store.postgres_pool();
    committed(reconcile(store, env, PROPRIETARY, 0, CASH).await);
    let sale = seed_sale(pool, Payment::Equipment).await;
    let sending = claim_payment(store, env, Payment::Equipment, &sale).await;
    let (preview, command) = reconcile_command(store, 0, COMPENSATION).await;
    assert_eq!(preview.collection_reserve, 0, "尚未寄出，不是在途收款");
    (sale, sending, command)
}

/// 并发，对账先于寄出：两者排在投递行锁上，对账先到并按“尚未寄出”的预览提交；寄出随后取得行锁，
/// 寄出时刻晚于新来源，不需要预留，实收按普通边界入账。
#[tokio::test]
async fn postgres_funds_reconcile_top_up_before_a_waiting_send_keeps_the_send_after_the_source() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let (sale, sending, command) = claimed_before_top_up(&store, &env).await;

    let (blocker, pid) = gate(pool, DELIVERY_LOCK, Some(sending.claim.delivery_id)).await;
    let (topped, (), ()) = tokio::join!(
        submit(&store, &env, &command, CASH),
        async {
            assert!(blocked_by_observed(pool, pid, 1).await, "对账应先排在投递行锁上");
            fence_payment(&store, &env, Payment::Equipment, &sending).await;
        },
        async {
            assert!(blocked_by_observed(pool, pid, 2).await, "寄出应排在对账之后");
            blocker.commit().await.expect("放行");
        }
    );
    committed(topped);
    assert_eq!(reserves(pool).await, Vec::new(), "对账时尚未寄出，不登记预留");
    assert_eq!(stranded_in_flight(pool).await, 0);
    assert!(sent_after_boundary(pool, sale.payment).await, "寄出时刻晚于新来源");
    finish_payment(&store, &sale, sending).await;
    let collecting = collect_command(&store, &sale).await;
    let booked = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed");
}

/// 并发，寄出先于对账：寄出先提交，对账在投递行上遇到串行化冲突并重试，重试后的预览多出这笔在途
/// 付款，摘要变化返回 Conflict、无写入；操作者重新预览后追加并登记预留。
#[tokio::test]
async fn postgres_funds_reconcile_send_before_a_waiting_top_up_conflicts_the_stale_preview() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let (sale, sending, command) = claimed_before_top_up(&store, &env).await;
    let before = ledger(pool).await;

    let (blocker, pid) = gate(pool, DELIVERY_LOCK, Some(sending.claim.delivery_id)).await;
    let ((), topped, ()) = tokio::join!(
        fence_payment(&store, &env, Payment::Equipment, &sending),
        async {
            assert!(blocked_by_observed(pool, pid, 1).await, "寄出应先排在投递行锁上");
            submit(&store, &env, &command, CASH).await
        },
        async {
            assert!(blocked_by_observed(pool, pid, 2).await, "对账应排在寄出之后");
            blocker.commit().await.expect("放行");
        }
    );
    assert_matches!(topped, FundingCommitOutcome::RolledBack(FundingError::Conflict));
    assert_eq!((ledger(pool).await, reserves(pool).await.len()), (before, 0), "过期预览不留写入");
    assert_eq!(stranded_in_flight(pool).await, 0);

    finish_payment(&store, &sale, sending).await;
    committed(reconcile(&store, &env, 0, COMPENSATION, CASH).await);
    assert_eq!(reserves(pool).await.len(), 1, "重新预览后的追加登记预留");
    assert_eq!(stranded_in_flight(pool).await, 0);
    let collecting = collect_command(&store, &sale).await;
    let booked = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed");
}

/// 把在途付款的恢复记录写成“COD 已退回、装备已收回、未达退回上限”的形状（生产由退件接管与回收
/// 动作写出），供恢复 owner 重寄。
async fn mark_cod_returned(owner: &PgPool, sale: &Sale) {
    let mail_id = Uuid::new_v4();
    let returned_mid = "7700123";
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest,
             received_at, status, decision_code, decision_metadata, processed_at,
             sender, subject)
         VALUES ($1, 'funds-reconcile-returns', $2, 'main', 'delivery', $3,
                 clock_timestamp(), 'accepted',
                 'settlement_recovery_returned', $4, clock_timestamp(),
                 'MoogleMail', $5)",
    )
    .bind(mail_id)
    .bind(returned_mid)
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
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'reclaiming', state_version = state_version + 1, return_mail_id = $2,
             return_external_mail_id = $3,
             custody_proof_kind = 'delivery_recovery_take_succeeded',
             custody_proof_reference = $3, custody_proof_digest = decode(repeat('c4', 32), 'hex'),
             custody_proof_observed_at = clock_timestamp(),
             cod_return_count = 1, cod_return_limit = 2, updated_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(sale.recovery)
    .bind(mail_id)
    .bind(returned_mid)
    .run(owner, "恢复记录进入回收中")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_recovery_return_consumptions
            (return_mail_id, recovery_id, recorded_at)
         VALUES ($1, $2, clock_timestamp())",
    )
    .bind(mail_id)
    .bind(sale.recovery)
    .run(owner, "写入退件消费事实")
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
    .bind(mail_id)
    .bind(vec![sale.external_equipment.clone()])
    .bind(returned_mid)
    .run(owner, "写入已满足的回收动作")
    .await;
}

/// 追加后 COD 被退回并由恢复 owner 重寄：重寄复用同一投递行并重置寄出时刻，旧预留行不再匹配，也
/// 不需要匹配——新的寄出时刻晚于全部来源，实收按普通边界入账。预留行只追加，没有被改写。
#[tokio::test]
async fn postgres_funds_reconcile_resent_cod_books_by_the_ordinary_boundary() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let sale = seed_sale(pool, Payment::Equipment).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;
    committed(reconcile(&store, &env, 0, COMPENSATION, CASH).await);
    let reserved = reserves(pool).await;
    assert_eq!(reserved.len(), 1);
    let (delivery, first_sent) = payment_delivery(pool, sale.payment).await;

    mark_cod_returned(owner.postgres_pool(), &sale).await;
    let advance = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("未达上限的退回必须重寄")
        .expect("应领取到待重寄的恢复记录");
    assert_eq!(advance.stage, RecoveryStage::AwaitingPayment);
    assert_eq!(payment_delivery(pool, sale.payment).await, (delivery, None), "同一投递行待重寄");
    let pending = super::preview(&store).await;
    assert_eq!(pending.collection_reserve, 0, "待重寄的付款不是在途收款");

    // 重寄是一封新邮件，Sent MID 与首寄不同。
    let sale = Sale { mail_id: "8809001".to_owned(), ..sale };
    let template = json!("settlement_winner_equipment_cod");
    let sending =
        reclaim_payment(&store, &env, Payment::Equipment, &sale, delivery, template.clone()).await;
    fence_payment(&store, &env, Payment::Equipment, &sending).await;
    let result = DeliverySendResult {
        external_reference: format!("mooglemail:main:send:{}", sale.mail_id),
        result_metadata: json!({
            "operation": "send",
            "template": template,
            "external_reference_proven": true,
            "sent_verified": true,
            "proof": "sent_exact_payload_v1",
            "settlement_obligation_id": sale.payment.to_string(),
            "send_expectation": serde_json::to_value(sending.expectation.as_ref()).expect("冻结身份"),
            "sending_fencing_version": sending.claim.fencing_version,
        }),
    };
    store.succeed(sending.claim, result, Timestamp::now()).await.expect("重寄以 Sent 证明收口");
    let (_, second_sent) = payment_delivery(pool, sale.payment).await;
    assert!(second_sent > first_sent, "重寄的寄出时刻晚于首寄");
    assert_eq!(reserves(pool).await, reserved, "预留行未被改写");
    assert_ne!(Some(reserved[0].3), second_sent, "旧预留行不再匹配当前寄出时刻");
    assert!(sent_after_boundary(pool, sale.payment).await, "重寄晚于全部来源");

    let collecting = collect_command(&store, &sale).await;
    let booked = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "重寄后的实收按普通边界入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    assert_eq!(reserves(pool).await, reserved);
}
