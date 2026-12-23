//! 追加额度（含 `--compensation-credits`）与在途收款。
//!
//! 追加额度写 opening 来源，COD 实收以 opening 来源为寄出边界。已外发未入账的拍卖 COD 不挡追加：
//! 逐笔按面额从观察现金里预留，并与新来源同事务登记为收款预留事实；实收的边界只对登记过的付款放行，
//! 没有登记的付款照旧被最近一次来源拒绝（失败关闭）。容量口径：观察现金 >= 未支出占用 + 隔离增量 +
//! 自有 + 补偿 + 预留，预留取在途面额上界，同一笔现金不会既被授权成额度、又在入账时再发行一次。

use std::assert_matches;

use auction_application::settlement::{FundingCommitOutcome, FundingError};
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    BUYER, CASH, COMPENSATION, PROPRIETARY, Payment, SELLER_AMOUNT, UID, account_status, booking,
    collect, collect_command, committed, expire_claims, ledger, payment_delivery, pool_allocation,
    reconcile, reconcile_command, reconciled_audit, reserve_item, reserves, seed_env, seed_sale,
    seed_sale_at, send_payment, sent_after_boundary, submit, unclosed,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 开户早于本 lot 结算（补偿额度为 0）。COD 寄出之前追加补偿：现金恰好覆盖时提交，之后寄出的 COD
/// 在买家付款后正常入账。反例：现金差 1、C 超过未注资补偿；重放返回原结果。
async fn top_up_before_dispatch_books_the_collection(payment: Payment) {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let opened = committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    assert_eq!(opened.account_status, "ready");
    let sale = seed_sale(pool, payment).await;

    let (preview, command) = reconcile_command(&store, 0, COMPENSATION).await;
    assert_eq!(preview.blockers, Vec::<String>::new());
    assert_eq!((preview.unfunded_compensation, preview.collection_reserve), (COMPENSATION, 0));
    let floor = preview.cash_floor.add_funds_base + COMPENSATION;
    assert_eq!(floor, preview.allocated_local + preview.isolated_liabilities + COMPENSATION);
    let before = ledger(pool).await;
    assert_matches!(
        submit(&store, &env, &command, floor - 1).await,
        FundingCommitOutcome::RolledBack(FundingError::Unavailable),
        "{payment:?} 现金差 1"
    );
    let (_, over) = reconcile_command(&store, 0, COMPENSATION + 1).await;
    assert_matches!(
        submit(&store, &env, &over, CASH).await,
        FundingCommitOutcome::RolledBack(FundingError::Invalid),
        "{payment:?} 超过未注资的补偿需求"
    );
    assert_eq!(ledger(pool).await, before, "被拒的追加不留任何写入");
    assert_eq!(pool_allocation(pool, "compensation").await, 0);

    let funded = committed(submit(&store, &env, &command, floor).await);
    assert_eq!(funded.account_status, "ready");
    assert!(funded.source_id.is_some(), "追加额度写 opening 来源");
    assert_eq!(funded.allocated_credits, preview.isolated_liabilities + COMPENSATION);
    assert_eq!(pool_allocation(pool, "compensation").await, COMPENSATION);
    let after = ledger(pool).await;
    assert_eq!((after.0, after.2), (before.0 + 1, before.2 + 1));
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!(audit["mode"], "add_funds");
    assert_eq!(
        (&audit["collection_reserve"], &audit["deferred_isolation"]),
        (&0.into(), &0.into())
    );
    assert_eq!(audit["collection_reserve_items"], json!([]));
    assert_eq!(reserves(pool).await, Vec::new(), "没有在途收款时不登记预留");

    // 幂等（不变量 1）：同 ID 同参重放返回原结果，不重复发行。
    let replayed = committed(submit(&store, &env, &command, CASH).await);
    assert_eq!(
        (replayed.source_id, replayed.account_version, replayed.allocated_credits),
        (funded.source_id, funded.account_version, funded.allocated_credits)
    );
    assert_eq!(ledger(pool).await, after);
    assert_eq!(pool_allocation(pool, "compensation").await, COMPENSATION);

    send_payment(&store, &env, payment, &sale).await;
    let collecting = collect_command(&store, &sale).await;
    let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "{payment:?} 追加后寄出的 COD 入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    assert_eq!(pool_allocation(pool, "compensation").await, 0, "补偿已划给本 lot");
    if let Some(handoff) = sale.handoff {
        let business: String = sqlx::query_scalar(
            "SELECT business_state FROM public.settlement_obligations WHERE id = $1",
        )
        .bind(handoff)
        .one(pool, "读取交付义务")
        .await;
        assert_eq!(business, "ready", "异世界交付随入账解锁");
    }
    assert_eq!(account_status(pool).await, "ready");
}

#[tokio::test]
async fn postgres_funds_reconcile_compensation_top_up_before_dispatch_books_equipment_cod() {
    top_up_before_dispatch_books_the_collection(Payment::Equipment).await;
}

#[tokio::test]
async fn postgres_funds_reconcile_compensation_top_up_before_dispatch_books_carrier_cod() {
    top_up_before_dispatch_books_the_collection(Payment::Carrier).await;
}

/// 交付义务的业务状态。
async fn business_state(pool: &PgPool, obligation: Uuid) -> String {
    sqlx::query_scalar("SELECT business_state FROM public.settlement_obligations WHERE id = $1")
        .bind(obligation)
        .one(pool, "读取义务业务状态")
        .await
}

/// 该对账命令在命令账本 `authorization` 里记下的预留清单。
async fn authorized_reserve_items(pool: &PgPool, command_id: Uuid) -> Value {
    sqlx::query_scalar(
        "SELECT \"authorization\"->'collection_reserve_items'
         FROM public.settlement_funding_commands WHERE command_id = $1",
    )
    .bind(command_id)
    .one(pool, "读取命令账本的预留清单")
    .await
}

/// 原互锁场景：开户时补偿为 0，COD 已寄出且买家已付，实收因补偿额度不足回滚。追加补偿不再被这笔
/// 在途 COD 挡住：现金恰好覆盖 占用 + 面额 + C 时提交，差 1 时拒绝且无写入；预留表恰一行，各列与
/// 投递一致；同一实收命令随后入账。不重复计入（不变量 2、6）：现金保持不变时，入账后的未支出占用
/// 等于 追加前占用 + 隔离增量 + B + C，余量等于 面额 − B（装备 0；载体 1，是随 COD 收回的载体
/// 现金），再追加 余量 + 1 被拒。
async fn top_up_over_in_flight_cod_books_the_collection(payment: Payment) {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let opened = committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    assert_eq!(opened.account_status, "ready");
    let sale = seed_sale(pool, payment).await;
    send_payment(&store, &env, payment, &sale).await;
    let face = BUYER + payment.carrier();
    let collecting = collect_command(&store, &sale).await;
    let stuck = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(stuck, "rolled_back(Unavailable)", "{payment:?} 补偿额度不足，实收回滚");

    let (preview, command) = reconcile_command(&store, 0, COMPENSATION).await;
    let item = reserve_item(pool, payment, &sale).await;
    assert_eq!(preview.blockers, [unclosed(&sale)], "在途收款仍挡首次开户");
    assert_eq!(preview.blocks.add_funds, Vec::<String>::new(), "在途收款不挡追加额度");
    assert_eq!(preview.blocks.reverify, Vec::<String>::new());
    assert_eq!((preview.unfunded_compensation, preview.collection_reserve), (COMPENSATION, face));
    assert_eq!(preview.collection_reserve_lots, std::slice::from_ref(&item));
    assert_eq!(
        preview.facts["collection_reserve_items"],
        json!([{
            "kind": "lot", "id": sale.lot, "amount": face,
            "payment_obligation_id": sale.payment, "delivery_id": item.delivery_id,
        }])
    );
    let floor = preview.cash_floor.add_funds_base + COMPENSATION;
    assert_eq!(floor, preview.allocated_local + preview.isolated_liabilities + face + COMPENSATION);
    let before = ledger(pool).await;
    assert_matches!(
        submit(&store, &env, &command, floor - 1).await,
        FundingCommitOutcome::RolledBack(FundingError::Unavailable),
        "{payment:?} 现金差 1：面额没有被预留出来就不能追加"
    );
    assert_eq!(ledger(pool).await, before, "被拒的追加不留任何写入");
    assert_eq!(reserves(pool).await, Vec::new());
    assert_eq!(pool_allocation(pool, "compensation").await, 0);

    let funded = committed(submit(&store, &env, &command, floor).await);
    let source = funded.source_id.expect("追加额度写 opening 来源");
    assert_eq!(funded.allocated_credits, preview.isolated_liabilities + COMPENSATION);
    let (delivery, sending_at) = payment_delivery(pool, sale.payment).await;
    assert_eq!(
        reserves(pool).await,
        [(source, sale.payment, delivery, sending_at.expect("付款邮件已寄出"), face)],
        "{payment:?} 预留表恰一行，各列与当前派发一致"
    );
    let items = json!([item]);
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!((&audit["mode"], &audit["collection_reserve"]), (&json!("add_funds"), &json!(face)));
    assert_eq!(audit["collection_reserve_items"], items);
    assert_eq!(audit["suppressed_blockers"], json!([unclosed(&sale)]));
    assert_eq!(authorized_reserve_items(pool, command.command_id).await, items);
    assert!(sent_after_boundary(pool, sale.payment).await, "新来源不充当这笔付款的边界");

    let booked = collect(&store, &env, payment, &sale, &collecting, floor).await;
    assert_eq!(booked, "committed", "{payment:?} 同一实收命令入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    assert_eq!(pool_allocation(pool, "compensation").await, 0, "补偿已划给本 lot");
    if let Some(handoff) = sale.handoff {
        assert_eq!(business_state(pool, handoff).await, "ready", "异世界交付随入账解锁");
    }
    assert_eq!(account_status(pool).await, "ready");

    // 同一笔现金没有被计两次：占用合计按等式成立且不超过现金；余量之外再追加 1 即被拒。
    let (settled, _) = reconcile_command(&store, 0, 0).await;
    assert_eq!(settled.blockers, Vec::<String>::new());
    assert_eq!((settled.collection_reserve, settled.collection_reserve_lots.len()), (0, 0));
    assert_eq!(
        settled.allocated_local,
        preview.allocated_local + preview.isolated_liabilities + BUYER + COMPENSATION
    );
    let headroom = floor - settled.allocated_local;
    assert_eq!(headroom, face - BUYER, "{payment:?} 余量 = 面额 − 买方金额");
    let after = ledger(pool).await;
    let (_, over) = reconcile_command(&store, headroom + 1, 0).await;
    assert_matches!(
        submit(&store, &env, &over, floor).await,
        FundingCommitOutcome::RolledBack(FundingError::Unavailable),
        "{payment:?} 入账后没有多出可授权的现金"
    );
    assert_eq!(ledger(pool).await, after, "被拒的追加不留任何写入");
    assert_eq!(reserves(pool).await.len(), 1, "预留行只追加，不因入账或被拒的追加变化");
}

#[tokio::test]
async fn postgres_funds_reconcile_compensation_top_up_books_in_flight_equipment_cod() {
    top_up_over_in_flight_cod_books_the_collection(Payment::Equipment).await;
}

#[tokio::test]
async fn postgres_funds_reconcile_compensation_top_up_books_in_flight_carrier_cod() {
    top_up_over_in_flight_cod_books_the_collection(Payment::Carrier).await;
}

/// 两笔在途 COD（装备与载体各一）：一次追加写两行预留，预留行面额合计 = facts 中 lot 条目合计 =
/// `collection_reserve`；现金少 1 时拒绝。两笔实收先后入账后占用等式照样成立。
#[tokio::test]
async fn postgres_funds_reconcile_top_up_reserves_every_in_flight_cod() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let at = Timestamp::now() - Duration::hours(2);
    let sales = [
        (Payment::Equipment, seed_sale_at(pool, Payment::Equipment, at, 1).await),
        (Payment::Carrier, seed_sale_at(pool, Payment::Carrier, at, 2).await),
    ];
    for (payment, sale) in &sales {
        expire_claims(pool).await;
        send_payment(&store, &env, *payment, sale).await;
    }
    let faces = 2 * BUYER + 1;
    let compensation = 2 * COMPENSATION;

    let (preview, command) = reconcile_command(&store, 0, compensation).await;
    assert_eq!(preview.blocks.add_funds, Vec::<String>::new());
    assert_eq!((preview.unfunded_compensation, preview.collection_reserve), (compensation, faces));
    assert_eq!(preview.collection_reserve_lots.len(), 2);
    assert!(preview.collection_reserve_lots.is_sorted_by_key(|item| item.lot_id));
    let floor = preview.cash_floor.add_funds_base + compensation;
    let before = ledger(pool).await;
    assert_matches!(
        submit(&store, &env, &command, floor - 1).await,
        FundingCommitOutcome::RolledBack(FundingError::Unavailable)
    );
    assert_eq!((ledger(pool).await, reserves(pool).await.len()), (before, 0));

    let funded = committed(submit(&store, &env, &command, floor).await);
    let rows = reserves(pool).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| Some(row.0) == funded.source_id));
    let reserved: i64 = rows.iter().map(|row| row.4).sum();
    let listed: i64 = preview.facts["collection_reserve_items"]
        .as_array()
        .expect("预留条目")
        .iter()
        .filter(|item| item["kind"] == "lot")
        .map(|item| item["amount"].as_i64().expect("面额"))
        .sum();
    assert_eq!((reserved, listed), (faces, faces), "登记的预留与计入容量的预留是同一份清单");

    for (payment, sale) in &sales {
        expire_claims(pool).await;
        let collecting = collect_command(&store, sale).await;
        let booked = collect(&store, &env, *payment, sale, &collecting, floor).await;
        assert_eq!(booked, "committed", "{payment:?}");
        assert_eq!(booking(pool, sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    }
    let settled = super::preview(&store).await;
    assert_eq!(
        settled.allocated_local,
        preview.allocated_local + preview.isolated_liabilities + 2 * BUYER + compensation
    );
    assert_eq!(floor - settled.allocated_local, 1, "余量只有随载体 COD 收回的 1C");
    assert_eq!(pool_allocation(pool, "compensation").await, 0);
}

/// 买家尚未付款、同时追加自有额度：面额取上界，现金只够 占用 + P + C 时拒绝；含面额余量时提交并
/// 登记预留。买家之后付款，实收照常入账。
#[tokio::test]
async fn postgres_funds_reconcile_add_funds_reserves_an_unpaid_in_flight_cod() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let sale = seed_sale(pool, Payment::Equipment).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;

    let extra = 5;
    let (preview, command) = reconcile_command(&store, extra, COMPENSATION).await;
    assert_eq!(preview.blocks.add_funds, Vec::<String>::new());
    let occupied = preview.allocated_local + preview.isolated_liabilities + extra + COMPENSATION;
    let before = ledger(pool).await;
    assert_matches!(
        submit(&store, &env, &command, occupied).await,
        FundingCommitOutcome::RolledBack(FundingError::Unavailable),
        "买家未付的面额也要求 Bot 先有等额现金"
    );
    assert_eq!((ledger(pool).await, reserves(pool).await.len()), (before, 0));

    let funded = committed(submit(&store, &env, &command, occupied + BUYER).await);
    assert_eq!(funded.allocated_credits, preview.isolated_liabilities + extra + COMPENSATION);
    assert_eq!(pool_allocation(pool, "proprietary").await, PROPRIETARY + extra);
    let rows = reserves(pool).await;
    assert_eq!(rows.len(), 1, "P > 0 的追加同样登记预留");
    assert_eq!(
        (rows[0].0, rows[0].1, rows[0].4),
        (funded.source_id.expect("来源"), sale.payment, BUYER)
    );

    // 买家付款后现金增加 B。
    let collecting = collect_command(&store, &sale).await;
    let booked =
        collect(&store, &env, Payment::Equipment, &sale, &collecting, occupied + 2 * BUYER).await;
    assert_eq!(booked, "committed");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
}

/// 付款始终在途的两次追加各写一行预留；其间与入账后的零额复核都不写来源、不动边界；追加命令重放
/// 返回原结果且不再写来源、分录与预留行，同 ID 换参数冲突（不变量 1）。实收最后照常入账。
#[tokio::test]
async fn postgres_funds_reconcile_repeated_top_ups_keep_the_collection_bookable() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let sale = seed_sale(pool, Payment::Equipment).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;

    let first = committed(reconcile(&store, &env, 0, 1, CASH).await);
    let (preview, command) = reconcile_command(&store, 0, COMPENSATION - 1).await;
    assert_eq!(preview.unfunded_compensation, COMPENSATION - 1);
    assert_eq!(preview.collection_reserve, BUYER, "第一次追加之后付款仍在途，仍须预留");
    let second = committed(submit(&store, &env, &command, CASH).await);
    let rows = reserves(pool).await;
    assert_eq!(
        rows.iter().map(|row| (Some(row.0), row.1)).collect::<Vec<_>>(),
        [(first.source_id, sale.payment), (second.source_id, sale.payment)],
        "两次追加各登记一行"
    );
    assert!(sent_after_boundary(pool, sale.payment).await);

    // 幂等：重放返回原结果，来源、分录、命令与预留行数不变；同 ID 换参数冲突。
    let after = ledger(pool).await;
    let replayed = committed(submit(&store, &env, &command, CASH).await);
    assert_eq!(
        (replayed.source_id, replayed.account_version, replayed.allocated_credits),
        (second.source_id, second.account_version, second.allocated_credits)
    );
    let mut altered = command.clone();
    altered.proprietary_credits = 1;
    altered.confirm = altered.confirmation();
    assert_matches!(
        submit(&store, &env, &altered, CASH).await,
        FundingCommitOutcome::RolledBack(FundingError::Conflict)
    );
    assert_eq!((ledger(pool).await, reserves(pool).await), (after, rows.clone()));

    // 零额复核不写来源，边界不动。
    let verified = committed(reconcile(&store, &env, 0, 0, CASH).await);
    assert_eq!((verified.account_status.as_str(), verified.source_id), ("ready", None));
    assert_eq!(ledger(pool).await, (after.0, after.1, after.2 + 1));
    assert_eq!(reserves(pool).await, rows);
    assert!(sent_after_boundary(pool, sale.payment).await);

    let collecting = collect_command(&store, &sale).await;
    let booked = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "两次追加之后同一笔在途付款照常入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    assert_eq!(pool_allocation(pool, "compensation").await, 0);

    // 入账后的零额复核照旧：阻断全空、没有隔离增量，不写来源。
    let sources = ledger(pool).await.0;
    let settled = committed(reconcile(&store, &env, 0, 0, CASH).await);
    assert_eq!((settled.account_status.as_str(), settled.source_id), ("ready", None));
    assert_eq!(ledger(pool).await.0, sources);
    assert_eq!(reserves(pool).await, rows, "预留行不因入账改写");
}

/// 反例：放行只对被点名的付款成立。追加之后以 owner 身份另造一条更晚、不带预留行的 opening 来源
/// （生产代码不会写出这种来源），这笔付款重新落在边界之内，实收以 Unproven 回滚、不入账
/// （拒绝码 `funding_receipt_send_before_boundary`，判定见纯逻辑用例）。
#[tokio::test]
async fn postgres_funds_reconcile_later_source_without_reserve_still_refuses_the_collection() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let sale = seed_sale(pool, Payment::Equipment).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;
    committed(reconcile(&store, &env, 0, COMPENSATION, CASH).await);
    assert!(sent_after_boundary(pool, sale.payment).await);

    sqlx::query(
        "INSERT INTO public.settlement_funding_sources
            (id, uid, kind, source_key, amount, proof_digest)
         VALUES ($1, $2, 'reconciliation', $3, 0, decode(repeat('5c', 32), 'hex'))",
    )
    .bind(Uuid::new_v4())
    .bind(UID)
    .bind(Uuid::new_v4())
    .run(owner.postgres_pool(), "另造不带预留行的 opening 来源")
    .await;
    assert!(!sent_after_boundary(pool, sale.payment).await);

    let before = ledger(pool).await;
    let collecting = collect_command(&store, &sale).await;
    let refused = collect(&store, &env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(refused, "rolled_back(Unproven)", "没有预留事实的来源照旧充当边界");
    assert_eq!(booking(pool, &sale).await, ("enqueued".to_owned(), 0, 0));
    assert_eq!(ledger(pool).await, before);
    assert_eq!(pool_allocation(pool, "compensation").await, COMPENSATION, "补偿未被划走");
}

/// 反例：不能预留的在途形态归证明类，照常挡住追加额度。付款投递只有 `succeeded` 状态而没有寄出
/// 时刻（实收会以 SendingTimeMissing 拒绝），或载荷 COD 与付款义务的 amount + carrier_credit 不等。
#[tokio::test]
async fn postgres_funds_reconcile_unreservable_in_flight_cod_still_blocks_add_funds() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    let sale = seed_sale(pool, Payment::Equipment).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;
    let (delivery, sending_at) = payment_delivery(pool, sale.payment).await;
    let refused = async |reason: &str| {
        let before = ledger(pool).await;
        let (preview, command) = reconcile_command(&store, 0, COMPENSATION).await;
        assert_eq!(preview.blockers, [unclosed(&sale)], "{reason}");
        assert_eq!(preview.blocks.add_funds, [unclosed(&sale)], "{reason}：归证明类");
        assert_eq!(preview.blocks.reverify, Vec::<String>::new(), "{reason}");
        assert_eq!((preview.collection_reserve, preview.collection_reserve_lots.len()), (0, 0));
        assert_matches!(
            submit(&store, &env, &command, CASH).await,
            FundingCommitOutcome::RolledBack(FundingError::Unproven),
            "{reason}"
        );
        assert_eq!((ledger(pool).await, reserves(pool).await.len()), (before, 0), "{reason}");
    };

    sqlx::query("UPDATE public.deliveries SET sending_at = NULL WHERE id = $1")
        .bind(delivery)
        .run(owner.postgres_pool(), "抹去寄出时刻")
        .await;
    refused("没有寄出时刻").await;

    sqlx::query(
        "UPDATE public.deliveries
         SET sending_at = $2, payload = jsonb_set(payload, '{cod}', to_jsonb($3::bigint))
         WHERE id = $1",
    )
    .bind(delivery)
    .bind(sending_at)
    .bind(BUYER + 1)
    .run(owner.postgres_pool(), "改写载荷 COD")
    .await;
    refused("COD 面额与付款义务不等").await;

    sqlx::query(
        "UPDATE public.deliveries SET payload = jsonb_set(payload, '{cod}', to_jsonb($2::bigint))
         WHERE id = $1",
    )
    .bind(delivery)
    .bind(BUYER)
    .run(owner.postgres_pool(), "恢复载荷 COD")
    .await;
    let (restored, _) = reconcile_command(&store, 0, COMPENSATION).await;
    assert_eq!(restored.blocks.add_funds, Vec::<String>::new(), "形态恢复后可预留");
    assert_eq!(restored.collection_reserve, BUYER);
}
