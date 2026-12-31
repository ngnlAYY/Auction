//! 已交付装备的邮件再投稿必须在同一 intake 事务中复用旧 equipment_id 并创建新 lot；
//! 同事务追加的 `preview_catalog_changed` 事件必须能经 Public 回放读出。

use std::assert_matches;

use auction_application::core::{
    ApplicationError, CompetitionTransactionError, RequestHash, TransactionPolicy,
    TransactionRunner,
};
use auction_application::mail::{
    MailAuctionIntakeRecord, MailAuctionIntakeTransaction, MailAuctionIntakeWrite,
    MailAuctionItemWrite,
};
use auction_application::realtime::{PublicRealtimeReader, PublicRealtimeRequest};
use auction_domain::{CommandId, EquipmentId, EquipmentKeyEnvelope};
use auction_time::{TimeDelta, Timestamp};
use serde_json::json;
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::historic_policy;
use crate::support::fixtures::seed_user;
use crate::support::query_ext::{FetchExt, RunExt, scalar};
use crate::support::rows::{AuctionRow, CommandRow, EquipmentRow, LotRow};

/// 来信携带的装备编号（规范形式）。
const MAIL_EID: &str = "900000001";

fn policy_snapshot(now: auction_time::Timestamp) -> serde_json::Value {
    historic_policy(
        now,
        50_000,
        100_000,
        100,
        json!({
            "version": 2,
            "mode": "hold_curve_v2",
            "compensation_pool_enabled": true,
            "anchors": []
        }),
        json!({"version": 2, "payment_timeout_seconds": 86_400, "mode": "remind_v1"}),
    )
}

#[tokio::test]
async fn postgres_mail_intake_reuses_delivered_equipment_for_resale() {
    submit_resale(MAIL_EID).await;
}

#[tokio::test]
async fn postgres_mail_intake_rejects_zero_padded_equipment_alias() {
    // 历史行带前导零、来信是规范 EID：仍是同一实物，不另建装备；历史行无法外发，也不复用。
    submit_resale("00900000001").await;
}

/// 库内装备编号为 `stored_eid` 时投递 `MAIL_EID` 的再投稿：原文相等则复用，只有别名相等则冲突。
async fn submit_resale(stored_eid: &str) {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let now = Timestamp::now();
    let old_auction = Uuid::new_v4();
    let old_lot = Uuid::new_v4();
    let old_command = Uuid::new_v4();
    let equipment = Uuid::new_v4();
    let winner = Uuid::new_v4();
    let delivery = Uuid::new_v4();
    let target_auction = Uuid::new_v4();
    let target_command = Uuid::new_v4();
    let fingerprint = "resale-fingerprint";
    let policy = policy_snapshot(now);

    seed_user(pool, winner, "seller01").await;
    EquipmentRow {
        attributes: Some(&json!({"type":"Two-Handed","quality":"Legendary","prefix":"Ethereal",
                 "suffix":"of the Vampire","tradeable":true,"level":100,"stats":{}})),
        ..EquipmentRow::new(
            equipment,
            "main",
            stored_eid,
            "Legendary Ethereal Great Mace of the Vampire",
            "Two-Handed",
            now - TimeDelta::days(20),
        )
    }
    .insert(pool, "equipment")
    .await;
    sqlx::query(
        "INSERT INTO public.equipment_secrets
            (equipment_id, ciphertext, nonce, encryption_key_id, fingerprint)
         VALUES ($1, $2, $3, 'test-key', $4)",
    )
    .bind(equipment)
    .bind(vec![1_u8; 32])
    .bind(vec![0_u8; 12])
    .bind(fingerprint)
    .run(pool, "equipment secret")
    .await;
    AuctionRow::new(
        old_auction,
        "main",
        1,
        "old resale auction",
        "settled",
        (now - TimeDelta::days(20), now - TimeDelta::days(20)),
        &policy,
    )
    .opened()
    .insert(pool, "old auction")
    .await;
    CommandRow {
        command_id: old_command,
        kind: "settlement-test",
        aggregate_id: old_auction,
        request_hash: &[1_u8; 32],
    }
    .insert(pool, "old command")
    .await;
    LotRow {
        current_price: Some(50_000),
        leader_user_id: Some(winner),
        effective_end_at: Some(now - TimeDelta::days(20)),
        ..LotRow::new(old_lot, old_auction, equipment, 1, "sold", 50_000, ("Two-Handed", 1))
    }
    .insert(pool, "old lot")
    .await;
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, completed_at, external_reference)
         VALUES ($1, $2, $3, 'mail_intake', 'old-delivery', 'seller01', '{}'::jsonb,
                 'succeeded', $4, 'old-mid')",
    )
    .bind(delivery)
    .bind(Uuid::new_v4())
    .bind([2_u8; 32].as_slice())
    .bind(now - TimeDelta::days(20))
    .run(pool, "old delivery")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligations
            (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
             obligation_kind, business_state, recipient_user_id, amount, carrier_credit,
             equipment_id)
         VALUES ($1, $2, $3, 'main', $4, 1, 'winner_equipment_cod', 'ready', $5, 50000, 0, $6)",
    )
    .bind(Uuid::new_v4())
    .bind(old_auction)
    .bind(old_lot)
    .bind(old_command)
    .bind(winner)
    .bind(equipment)
    .run(pool, "old obligation")
    .await;
    let old_obligation: Uuid = sqlx::query_scalar(
        "SELECT id FROM public.settlement_obligations WHERE lot_id=$1 AND obligation_kind='winner_equipment_cod'",
    )
    .bind(old_lot)
    .one(pool, "read old obligation")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation, delivery_id, completed_at)
         VALUES ($1, 'satisfied', 'main', 'send', $2, $3)",
    )
    .bind(old_obligation)
    .bind(delivery)
    .bind(now - TimeDelta::days(20))
    .run(pool, "old fulfillment")
    .await;

    let mut target_tx = pool.begin().await.expect("target tx");
    AuctionRow::new(target_auction, "main", 2, "new resale target", "draft", (now, now), &policy)
        .opened()
        .insert(&mut *target_tx, "target auction")
        .await;
    sqlx::query(
        "INSERT INTO public.auction_intake_targets (world_id, auction_id, target_status)
         VALUES ('main', $1, 'draft')",
    )
    .bind(target_auction)
    .run(&mut *target_tx, "target row")
    .await;
    target_tx.commit().await.expect("target commit");

    sqlx::query(
        "INSERT INTO public.auction_commands
            (command_id, command_kind, aggregate_id, request_hash, result_code)
         VALUES ($1, 'mail_auction_intake', $2, $3, 'pending')",
    )
    .bind(target_command)
    .bind(old_auction)
    .bind([3_u8; 32].as_slice())
    .run(pool, "intake command placeholder")
    .await;
    // 删除占位行，让 owner 事务走自己的命令账本写入。
    sqlx::query("DELETE FROM public.auction_commands WHERE command_id=$1")
        .bind(target_command)
        .run(pool, "remove placeholder")
        .await;

    let write = MailAuctionIntakeWrite {
        command_id: CommandId::from_uuid(target_command),
        aggregate_id: Uuid::new_v4(),
        world_id: "main".to_owned(),
        mailbox_key: "mooglemail:main".to_owned(),
        external_mail_id: "7000002".to_owned(),
        seller: "seller01".to_owned(),
        received_at: now,
        now,
        submission_id: Uuid::new_v4(),
        request_hash: RequestHash::new([4; 32]),
        items: vec![MailAuctionItemWrite {
            equipment_id: EquipmentId::from_uuid(Uuid::new_v4()),
            lot_id: Uuid::new_v4(),
            external_equipment_id: MAIL_EID.to_owned(),
            name: "Legendary Ethereal Great Mace of the Vampire".to_owned(),
            category: "Two-Handed".to_owned(),
            level: Some(100),
            attributes: json!({"type":"Two-Handed","quality":"Legendary","prefix":"Ethereal",
                               "suffix":"of the Vampire","tradeable":true,"level":100,"stats":{}}),
            collected_at: now,
            start_price: 50000,
            key_envelope: EquipmentKeyEnvelope::new(
                vec![1_u8; 32],
                vec![0_u8; 12],
                "test-key".to_owned(),
                fingerprint.to_owned(),
            )
            .expect("key envelope"),
        }],
    };
    let pg = &store;
    let outcome = pg
        .run(TransactionPolicy::serializable(), |tx| {
            let write = write.clone();
            Box::pin(async move {
                let record = MailAuctionIntakeRecord {
                    command_id: write.command_id,
                    world_id: write.world_id.clone(),
                    mailbox_key: write.mailbox_key.clone(),
                    result: tx
                        .add_mail_auction_intake(write)
                        .await
                        .map_err(ApplicationError::from)?,
                };
                let result = record.result.clone();
                // 与应用层入站用例相同：审计与实时事件在同一事务内追加。
                tx.append_mail_auction_record(record).await.map_err(ApplicationError::from)?;
                Ok::<_, ApplicationError>(result)
            })
        })
        .await;
    if stored_eid != MAIL_EID {
        assert_matches!(
            outcome,
            Err(ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::AdminIntakeEquipmentConflict
            ))
        );
        let equipment_rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM public.equipment").one(pool, "统计装备").await;
        assert_eq!(equipment_rows, 1, "同一实物不得另建装备");
        return;
    }
    let result = outcome.expect("resale intake must commit");
    assert_eq!(result.added_count, 1);
    let page = store
        .list_public_events(PublicRealtimeRequest {
            auction_id: target_auction,
            after: 0,
            page_size: 10,
        })
        .await
        .expect("read target realtime events")
        .expect("target auction visible");
    assert!(!page.refetch_required, "event must pass the public registry");
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].stream_sequence, 1);
    assert_eq!(page.events[0].kind, "preview_catalog_changed");
    assert_eq!(
        page.events[0].payload,
        json!({
            "world": "main",
            "auction_id": target_auction,
            "preview_revision": result.preview_revision,
        })
    );
    let new_lot: (Uuid, Uuid, Uuid, String) = sqlx::query_as(
        "SELECT lot.id, lot.auction_id, lot.equipment_id, lot.status
         FROM public.lots AS lot
         WHERE lot.id = $1",
    )
    .bind(result.lot_ids[0])
    .one(pool, "new lot")
    .await;
    assert_eq!(new_lot.1, target_auction);
    assert_eq!(new_lot.2, equipment, "resale must reuse old equipment id");
    assert_eq!(new_lot.3, "pending");
    let old_still_sold: String =
        scalar(pool, "SELECT status FROM public.lots WHERE id=$1", old_lot, "old lot").await;
    assert_eq!(old_still_sold, "sold");
}
