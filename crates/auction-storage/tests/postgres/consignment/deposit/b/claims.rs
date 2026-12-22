//! 实物强占用：无空档转 position、直接 lot 插入守卫与释放后重列。

use auction_application::consignment::{CustodyControlStore, WithdrawDepositCommand};
use auction_domain::consignment::deposit::MatchedDepositItem;
use auction_domain::consignment::{ListingEquipmentIdentity, ListingVersion, OriginalMailKey};
use auction_domain::{UserId, World};
use uuid::Uuid;

use super::super::lot_guard::{insert_equipment, seed_auction};
use super::super::support::{
    ACCEPTED, DECIDE, DECISION, ENVELOPE, LISTING, RESERVATION, USER_1, parse_uuid, succeeds,
};
use super::helpers::{client_command, hash, repository, reservation_only};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, scalar};

/// 卖家撤回待寄挂单：生产上解除预约占用的路径之一。
fn withdrawal(seed: u128) -> WithdrawDepositCommand {
    WithdrawDepositCommand {
        command_id: client_command(seed),
        seller_user_id: UserId::from_uuid(parse_uuid(USER_1)),
        listing_id: parse_uuid(LISTING),
        expected_version: ListingVersion::new(3).expect("版本"),
        request_hash: hash(0x75),
        request_id: None,
    }
}

fn accepted_without_items() -> String {
    reservation_only()
}

fn item() -> MatchedDepositItem {
    MatchedDepositItem {
        ordinal: 1,
        listing_id: parse_uuid(LISTING),
        listing_version: ListingVersion::new(3).expect("版本"),
        seller_user_id: UserId::from_uuid(parse_uuid(USER_1)),
        reservation_id: parse_uuid(RESERVATION),
        reservation_generation: 1,
        equipment: ListingEquipmentIdentity::new("main", "42").expect("固定装备"),
        credential_ref: Some(parse_uuid(ENVELOPE)),
    }
}

#[tokio::test]
async fn postgres_reservation_transfers_claim_to_position_without_gap() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    succeeds(pool, &accepted_without_items()).await;
    let repository = repository(&database).await;
    let accepted = repository
        .test_accept_items_at(
            parse_uuid(DECIDE),
            parse_uuid(DECISION),
            OriginalMailKey::new("12345", World::Main, "555").expect("原信键"),
            vec![item()],
            auction_time::Timestamp::parse_from_rfc3339(ACCEPTED).expect("接受时刻"),
        )
        .await
        .expect("整封接受");
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].listing_version, 4);
    let position = accepted[0].position_id;
    let claim: (Option<String>, Option<String>, i64) = sqlx::query_as(
        "SELECT reservation_id::text, position_id::text, revision
         FROM public.consignment_equipment_claims WHERE world_id='main' AND canonical_eid='42'",
    )
    .one(pool, "读取占用")
    .await;
    assert_eq!(claim, (None, Some(position.to_string()), 2));
    let reservation: String = scalar(
        pool,
        "SELECT state FROM public.consignment_deposit_reservations WHERE id=$1",
        parse_uuid(RESERVATION),
        "读取预约",
    )
    .await;
    assert_eq!(reservation, "consumed");
    let stored_position: (String, String) = sqlx::query_as(
        "SELECT state, version::text FROM public.consignment_custody_positions WHERE id=$1",
    )
    .bind(position)
    .one(pool, "读取 position")
    .await;
    assert_eq!(stored_position, ("awaiting_take".to_owned(), "1".to_owned()));
    let items: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_deposit_items WHERE decision_id=$1",
    )
    .bind(parse_uuid(DECISION))
    .one(pool, "读取 item")
    .await;
    assert_eq!(items, 1);
}

#[tokio::test]
async fn postgres_raw_lot_insert_cannot_bypass_stale_equipment_snapshot() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    succeeds(pool, &reservation_only()).await;
    let auction = seed_auction(pool, 21).await;
    insert_equipment(pool, "61000000-0000-0000-0000-000000000021", "42").await;
    let lot = "62000000-0000-0000-0000-000000000021";
    super::super::support::fails(
        pool,
        &format!(
            "INSERT INTO public.lots
                (id, auction_id, equipment_id, lot_number, status, start_price,
                 category_key, category_number)
             VALUES ('{lot}', '{auction}', '61000000-0000-0000-0000-000000000021', 21,
                     'unsold', 100, 'Weapon', 21);"
        ),
        "23514",
        Some("c4_claims_equipment_busy"),
    )
    .await;
    let repository = repository(&database).await;
    repository.request_withdrawal(withdrawal(21)).await.expect("撤回并解除占用");
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.lots
                (id, auction_id, equipment_id, lot_number, status, start_price,
                 category_key, category_number)
             VALUES ('{lot}', '{auction}', '61000000-0000-0000-0000-000000000021', 21,
                     'unsold', 100, 'Weapon', 21);"
        ),
    )
    .await;
}

#[tokio::test]
async fn postgres_reservation_races_mail_admin_and_recovery_relist() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    succeeds(pool, &reservation_only()).await;
    let auction = seed_auction(pool, 22).await;
    insert_equipment(pool, "61000000-0000-0000-0000-000000000022", "42").await;
    let lot = "62000000-0000-0000-0000-000000000022";
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let lot_pool = pool.clone();
    let lot_barrier = barrier.clone();
    let lot_task = tokio::spawn(async move {
        let mut transaction =
            lot_pool.begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE").await.expect("开启 lot 事务");
        // 先读占用表固定快照，插入时看到的占用必然仍在持有中。
        sqlx::query("SELECT reservation_id FROM public.consignment_equipment_claims")
            .fetch_all(&mut *transaction)
            .await
            .expect("固定快照");
        lot_barrier.wait().await;
        let result = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO public.lots
                (id, auction_id, equipment_id, lot_number, status, start_price,
                 category_key, category_number)
             VALUES ('{lot}', '{auction}', '61000000-0000-0000-0000-000000000022', 22,
                     'unsold', 100, 'Weapon', 22);"
        )))
        .execute(&mut *transaction)
        .await;
        let code = result
            .err()
            .and_then(|error| error.as_database_error()?.code().map(std::borrow::Cow::into_owned));
        transaction.rollback().await.expect("回滚 lot");
        code
    });
    let repository = repository(&database).await;
    let withdraw_barrier = barrier.clone();
    let withdraw_task = tokio::spawn(async move {
        withdraw_barrier.wait().await;
        repository.request_withdrawal(withdrawal(22)).await
    });
    let lot_code = lot_task.await.expect("lot 任务");
    withdraw_task.await.expect("撤回任务").expect("竞争中的撤回必须提交");
    // 占用守卫按两种加锁次序分别报占用冲突或串行化冲突；插入无论如何不得成功。
    assert!(matches!(lot_code.as_deref(), Some("23514" | "40001")), "lot 插入结果: {lot_code:?}");
    let holder: Option<Uuid> = scalar(
        pool,
        "SELECT reservation_id FROM public.consignment_equipment_claims WHERE canonical_eid=$1",
        "42",
        "读取占用",
    )
    .await;
    assert_eq!(holder, None);
    let state: String = scalar(
        pool,
        "SELECT state FROM public.consignment_deposit_reservations WHERE id=$1",
        parse_uuid(RESERVATION),
        "读取预约",
    )
    .await;
    assert_eq!(state, "retired");
}
