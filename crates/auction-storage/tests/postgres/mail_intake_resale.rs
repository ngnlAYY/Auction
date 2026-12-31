//! 拍卖过的装备经邮件再次投稿：只有能证明 Bot 最后把它寄给了来信人并已领取时才复用旧装备行。
//!
//! 赢家转卖与原卖家再投（流拍、撤拍、成交撤销后退回）同一口径；新 lot 冻结本次读到的属性，历史场次
//! 显示不变；同事务追加的 `preview_catalog_changed` 事件必须能经 Public 回放读出。

use auction_application::auction::PublicLotReader;
use auction_application::core::{
    ApplicationError, CompetitionTransactionError, RequestHash, TransactionPolicy,
    TransactionRunner,
};
use auction_application::mail::{
    EquipmentRejectionReason, MailAuctionIntakeLookup, MailAuctionIntakeRecord,
    MailAuctionIntakeResult, MailAuctionIntakeTransaction, MailAuctionIntakeWrite,
    MailAuctionItemWrite, RejectedEquipment,
};
use auction_application::realtime::{PublicRealtimeReader, PublicRealtimeRequest};
use auction_domain::{CommandId, EquipmentId, EquipmentKeyEnvelope};
use auction_storage::DatabaseStore;
use auction_time::{TimeDelta, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support::TestDatabase;
use crate::support::delivery_rows::{frozen_notice, insert_pending_delivery};
use crate::support::fixtures::{count, policy_snapshot, seed_user};
use crate::support::query_ext::{RunExt, scalar};
use crate::support::rows::{AuctionRow, CommandRow, EquipmentRow, LotRow};

const NAME: &str = "Legendary Ethereal Great Mace of the Vampire";
const CATEGORY: &str = "Two-Handed";
const SELLER: &str = "seller01";

/// 上一场的结局：lot 状态、末端义务、收件人与履约证明。
#[derive(Clone, Copy)]
struct PriorRun {
    /// 库内登记的装备编号。
    eid: &'static str,
    lot_status: &'static str,
    obligation_kind: &'static str,
    /// 投递的收件人；赢家交付时同时是赢家的用户名。
    recipient: &'static str,
    execution_state: &'static str,
    proof_kind: Option<&'static str>,
}

impl PriorRun {
    /// 成交并由赢家付清 COD 领取。
    const fn won(eid: &'static str, winner: &'static str) -> Self {
        Self {
            eid,
            lot_status: "sold",
            obligation_kind: "winner_equipment_cod",
            recipient: winner,
            execution_state: "satisfied",
            proof_kind: Some("mooglemail_sent_collected"),
        }
    }

    /// 退回原卖家并已领取。
    const fn returned(
        eid: &'static str,
        lot_status: &'static str,
        obligation_kind: &'static str,
    ) -> Self {
        Self { lot_status, obligation_kind, ..Self::won(eid, SELLER) }
    }
}

fn attributes(level: i32) -> Value {
    json!({"type": CATEGORY, "quality": "Legendary", "prefix": "Ethereal",
           "suffix": "of the Vampire", "tradeable": true, "level": level, "stats": {}})
}

fn fingerprint(eid: &str) -> String {
    format!("fingerprint-{}", eid.trim_start_matches('0'))
}

/// 正在接收投稿的预览场次。
async fn seed_target(pool: &PgPool) -> Uuid {
    let auction_id = Uuid::new_v4();
    let opens_at = Timestamp::now() + TimeDelta::hours(6);
    let closes_at = opens_at + TimeDelta::days(3);
    let mut transaction = pool.begin().await.expect("开启目标场次事务");
    AuctionRow {
        preview_scheduled_at: opens_at - TimeDelta::hours(12),
        ..AuctionRow::new(
            auction_id,
            "main",
            100,
            "resale target",
            "preview",
            (opens_at, closes_at),
            &policy_snapshot(closes_at, 50_000, 30_000),
        )
    }
    .insert(&mut *transaction, "目标场次")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_intake_targets (world_id, auction_id, target_status)
         VALUES ('main', $1, 'preview')",
    )
    .bind(auction_id)
    .run(&mut *transaction, "收件目标")
    .await;
    transaction.commit().await.expect("提交目标场次");
    auction_id
}

/// 写入一件拍卖过的装备；`auction` 给定时 lot 直接建在该场次，否则另建一个已结算场次。
async fn seed_prior(
    pool: &PgPool,
    sequence: i32,
    run: PriorRun,
    auction: Option<Uuid>,
) -> (Uuid, Uuid) {
    let ended = Timestamp::now() - TimeDelta::days(20);
    let equipment = Uuid::new_v4();
    let lot = Uuid::new_v4();
    let command = Uuid::new_v4();
    let submission = Uuid::new_v4();
    let auction_id = match auction {
        Some(auction_id) => auction_id,
        None => {
            let auction_id = Uuid::new_v4();
            AuctionRow {
                settled_at: Some(ended),
                ..AuctionRow::new(
                    auction_id,
                    "main",
                    i64::from(sequence),
                    "prior auction",
                    "settled",
                    (ended - TimeDelta::days(1), ended),
                    &policy_snapshot(ended, 50_000, 30_000),
                )
                .opened()
            }
            .insert(pool, "上一场次")
            .await;
            auction_id
        }
    };
    EquipmentRow {
        attributes: Some(&attributes(100)),
        ..EquipmentRow::new(equipment, "main", run.eid, NAME, CATEGORY, ended - TimeDelta::days(2))
    }
    .insert(pool, "已登记装备")
    .await;
    sqlx::query(
        "INSERT INTO public.equipment_secrets
            (equipment_id, ciphertext, nonce, encryption_key_id, fingerprint)
         VALUES ($1, $2, $3, 'test-key', $4)",
    )
    .bind(equipment)
    .bind(vec![1_u8; 32])
    .bind(vec![0_u8; 12])
    .bind(fingerprint(run.eid))
    .run(pool, "装备 key")
    .await;
    CommandRow {
        command_id: command,
        kind: "resale-test",
        aggregate_id: auction_id,
        request_hash: &[1_u8; 32],
    }
    .insert(pool, "上一场命令")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_submissions
            (id, source_command_id, auction_id, mailbox_key, external_mail_id, seller, received_at)
         VALUES ($1, $2, $3, 'mooglemail:main', $4, $5, $6)",
    )
    .bind(submission)
    .bind(command)
    .bind(auction_id)
    .bind(format!("{}", 1_000 + sequence))
    .bind(SELLER)
    .bind(ended - TimeDelta::days(2))
    .run(pool, "上一场投稿")
    .await;
    let winner = if run.lot_status == "sold" {
        let winner = Uuid::new_v4();
        let username = if run.recipient == SELLER {
            format!("winner{sequence}")
        } else {
            run.recipient.to_owned()
        };
        seed_user(pool, winner, &username).await;
        Some(winner)
    } else {
        None
    };
    LotRow {
        current_price: Some(50_000),
        leader_user_id: winner,
        effective_end_at: Some(ended),
        submission_id: Some(submission),
        created_at: Some(ended - TimeDelta::days(2)),
        ..LotRow::new(
            lot,
            auction_id,
            equipment,
            sequence,
            run.lot_status,
            50_000,
            (CATEGORY, sequence),
        )
    }
    .insert(pool, "上一场 lot")
    .await;
    seed_delivery(pool, sequence, run, (auction_id, lot, equipment, command), winner).await;
    (equipment, lot)
}

/// 上一场的末端义务、寄出投递与履约。
async fn seed_delivery(
    pool: &PgPool,
    sequence: i32,
    run: PriorRun,
    (auction_id, lot, equipment, command): (Uuid, Uuid, Uuid, Uuid),
    winner: Option<Uuid>,
) {
    let sent = Timestamp::now() - TimeDelta::days(19);
    let to_winner = run.obligation_kind == "winner_equipment_cod";
    let obligation = Uuid::new_v4();
    let delivery = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.settlement_obligations
            (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
             obligation_kind, business_state, recipient_user_id, recipient_game_identity,
             amount, carrier_credit, equipment_id)
         VALUES ($1, $2, $3, 'main', $4, 1, $5, 'ready', $6, $7, $8, 0, $9)",
    )
    .bind(obligation)
    .bind(auction_id)
    .bind(lot)
    .bind(command)
    .bind(run.obligation_kind)
    .bind(winner.filter(|_| to_winner))
    .bind((!to_winner).then_some(run.recipient))
    .bind(if to_winner { 50_000_i64 } else { 0 })
    .bind(equipment)
    .run(pool, "末端义务")
    .await;
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, completed_at, external_reference)
         VALUES ($1, $2, $3, 'settlement', $4, $5, '{}'::jsonb, 'succeeded', $6, $7)",
    )
    .bind(delivery)
    .bind(Uuid::new_v4())
    .bind([2_u8; 32].as_slice())
    .bind(obligation.to_string())
    .bind(run.recipient)
    .bind(sent)
    .bind(format!("mooglemail:main:send:{}", 5_000 + sequence))
    .run(pool, "寄出投递")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation, delivery_id,
             completed_at, proof_kind, proof_reference, proof_digest, proof_observed_at)
         VALUES ($1, $2, 'main', 'send', $3, $4, $5, $6, $7, $8)",
    )
    .bind(obligation)
    .bind(run.execution_state)
    .bind(delivery)
    .bind((run.execution_state == "satisfied").then_some(sent))
    .bind(run.proof_kind)
    .bind(run.proof_kind.map(|_| format!("{}", 5_000 + sequence)))
    .bind(run.proof_kind.map(|_| vec![3_u8; 32]))
    .bind(run.proof_kind.map(|_| sent))
    .run(pool, "履约")
    .await;
}

/// 以一封新来信投递 `eids`，全部装备读到的等级为 `level`。
async fn submit(
    store: &DatabaseStore,
    mail_id: i64,
    eids: &[&str],
    level: i32,
) -> Result<MailAuctionIntakeResult, ApplicationError> {
    let now = Timestamp::now();
    let write = MailAuctionIntakeWrite {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        aggregate_id: Uuid::new_v4(),
        world_id: "main".to_owned(),
        mailbox_key: "mooglemail:main".to_owned(),
        external_mail_id: mail_id.to_string(),
        seller: SELLER.to_owned(),
        received_at: now,
        now,
        submission_id: Uuid::new_v4(),
        request_hash: RequestHash::new([4; 32]),
        items: eids
            .iter()
            .map(|eid| MailAuctionItemWrite {
                equipment_id: EquipmentId::from_uuid(Uuid::new_v4()),
                lot_id: Uuid::new_v4(),
                external_equipment_id: (*eid).to_owned(),
                name: NAME.to_owned(),
                category: CATEGORY.to_owned(),
                level: Some(level),
                attributes: attributes(level),
                collected_at: now,
                start_price: 50_000,
                key_envelope: EquipmentKeyEnvelope::new(
                    vec![1_u8; 32],
                    vec![0_u8; 12],
                    "test-key".to_owned(),
                    fingerprint(eid),
                )
                .expect("key envelope"),
            })
            .collect(),
    };
    store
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
        .await
}

/// 整封按装备登记冲突拒绝，返回被点名的编号。
fn conflicting(outcome: Result<MailAuctionIntakeResult, ApplicationError>) -> Vec<String> {
    match outcome {
        Err(ApplicationError::CompetitionTransaction(
            CompetitionTransactionError::MailEquipmentConflict { equipment },
        )) => equipment
            .into_iter()
            .map(|RejectedEquipment { external_equipment_id, name }| {
                assert_eq!(name.as_deref(), Some(NAME), "说明信要写装备名");
                external_equipment_id
            })
            .collect(),
        other => panic!("应按装备登记冲突拒绝：{other:?}"),
    }
}

/// 赢家转卖：装备升级过也能再投；新场次显示当时的属性，旧场次与装备行不变。
#[tokio::test]
async fn postgres_mail_intake_resale_freezes_current_attributes() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let target = seed_target(pool).await;
    // 用户名大小写与来信不同仍是同一玩家。
    let (equipment, old_lot) =
        seed_prior(pool, 1, PriorRun::won("900000001", "Seller01"), None).await;

    let result = submit(&store, 7_000_002, &["900000001"], 120).await.expect("赢家可以转卖");
    assert_eq!(result.added_count, 1);
    let new_lot = result.lot_ids[0];

    let reader = store.public_lot_reader(Vec::new());
    let shown = reader.public_lot(new_lot).await.expect("读取新 lot").expect("新 lot 可见");
    assert_eq!(shown.equipment_id.as_uuid(), equipment, "必须复用旧装备行");
    let shown = shown.preview.expect("预览详情");
    assert_eq!((shown.equipment.level, shown.summary.equipment_level), (Some(120), Some(120)));
    let history = reader.public_lot(old_lot).await.expect("读取旧 lot").expect("旧 lot 可见");
    let history = history.live.expect("已结算详情").summary;
    assert_eq!(history.equipment.level, Some(100), "以前场次的显示不变");
    let registered_level: i64 = scalar(
        pool,
        "SELECT (attributes->>'level')::bigint FROM public.equipment WHERE id=$1",
        equipment,
        "装备行",
    )
    .await;
    assert_eq!(registered_level, 100, "装备行由历史场次共用，不改写");
    let preview_is_current: bool = scalar(
        pool,
        "SELECT item.collected_at = lot.equipment_collected_at
         FROM public.lots AS lot
         JOIN public.auction_preview_items AS item
           ON item.auction_id = lot.auction_id AND item.equipment_id = lot.equipment_id
         WHERE lot.id = $1",
        new_lot,
        "预览条目采集时刻",
    )
    .await;
    assert!(preview_is_current, "预览条目取本次采集时刻");

    let page = store
        .list_public_events(PublicRealtimeRequest { auction_id: target, after: 0, page_size: 10 })
        .await
        .expect("读取实时事件")
        .expect("目标场次可见");
    assert!(!page.refetch_required, "事件必须能经公开登记表读出");
    let [event] = page.events.as_slice() else { panic!("只有一条事件") };
    assert_eq!((event.stream_sequence, event.kind.as_str()), (1, "preview_catalog_changed"));
    assert_eq!(
        event.payload,
        json!({
            "world": "main",
            "auction_id": target,
            "preview_revision": result.preview_revision,
        })
    );
}

/// 原卖家再投：流拍、撤拍与成交撤销后退回并已领取的都可以。
#[tokio::test]
async fn postgres_mail_intake_accepts_equipment_returned_to_its_seller() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    seed_target(pool).await;
    let runs = [
        PriorRun::returned("900000001", "unsold", "unsold_return"),
        PriorRun::returned("900000002", "withdrawn", "withdrawn_return"),
        PriorRun::returned("900000003", "sold", "withdrawn_return"),
    ];
    for (sequence, run) in (1..).zip(runs) {
        let (equipment, _) = seed_prior(pool, sequence, run, None).await;
        let result = submit(&store, 7_000_000 + i64::from(sequence), &[run.eid], 100)
            .await
            .unwrap_or_else(|error| panic!("{} 应可再投：{error:?}", run.obligation_kind));
        let reused: Uuid = scalar(
            pool,
            "SELECT equipment_id FROM public.lots WHERE id=$1",
            result.lot_ids[0],
            "新 lot",
        )
        .await;
        assert_eq!(reused, equipment, "必须复用旧装备行");
        // 新 lot 尚未结束，同一件装备不能再投第二次。
        assert_eq!(
            conflicting(submit(&store, 7_100_000 + i64::from(sequence), &[run.eid], 100).await),
            [run.eid]
        );
    }
}

/// 不能证明在来信人手里的装备整封拒收，说明信一次列全，不留下任何投稿事实。
#[tokio::test]
async fn postgres_mail_intake_refuses_equipment_not_proven_with_the_sender() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let target = seed_target(pool).await;
    let runs = [
        // 赢家是别人。
        PriorRun::won("900000001", "buyer01"),
        // 已寄出，尚未核对到领取。
        PriorRun {
            execution_state: "enqueued",
            proof_kind: None,
            ..PriorRun::won("900000002", "Seller01")
        },
        // Bot 内部留存，没有寄给任何人。
        PriorRun {
            proof_kind: Some("bot_internal_v1"),
            ..PriorRun::returned("900000003", "unsold", "unsold_return")
        },
        // 历史行带前导零：仍是同一实物，不另建装备；历史行无法外发，也不复用。
        PriorRun::returned("00900000004", "unsold", "unsold_return"),
    ];
    for (sequence, run) in (1..).zip(runs) {
        seed_prior(pool, sequence, run, None).await;
    }
    // 本场撤回并已退回的装备不能再进同一场。
    seed_prior(
        pool,
        5,
        PriorRun::returned("900000005", "withdrawn", "withdrawn_return"),
        Some(target),
    )
    .await;
    let equipment_rows = count(pool, "SELECT count(*) FROM public.equipment").await;

    let rejected = submit(
        &store,
        7_000_001,
        &["900000001", "900000002", "900000003", "900000099", "900000004", "900000005"],
        100,
    )
    .await;
    assert_eq!(
        conflicting(rejected),
        ["900000001", "900000002", "900000003", "900000004", "900000005"],
        "首次登记的装备不列入，其余一次列全"
    );
    assert_eq!(count(pool, "SELECT count(*) FROM public.equipment").await, equipment_rows);
    assert_eq!(
        count(
            pool,
            "SELECT count(*) FROM public.auction_submissions WHERE external_mail_id = '7000001'"
        )
        .await,
        0
    );
}

/// 已安排退回的投稿在读装备页之前就取回冻结的原因与清单；没有说明信时没有可沿用的结论。
#[tokio::test]
async fn postgres_mail_intake_returns_the_frozen_rejection_before_reading_equipment() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let lookup = MailAuctionIntakeLookup {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        world_id: "main".to_owned(),
        mailbox_key: "mooglemail:main".to_owned(),
        external_mail_id: "7000001".to_owned(),
        seller: SELLER.to_owned(),
        received_at: Timestamp::now(),
    };
    let find = || {
        store.run(TransactionPolicy::read_committed(), |tx| {
            let lookup = lookup.clone();
            Box::pin(async move {
                tx.load_mail_auction_acceptance(lookup).await.map_err(ApplicationError::from)
            })
        })
    };
    let mut scheduled_return = frozen_notice("return", "main", "7000001", "", "");
    for field in ["template", "result_code", "body"] {
        scheduled_return[field] = Value::Null;
    }
    scheduled_return["attachment_ids"] = json!(["900000001"]);
    let notice = frozen_notice(
        "send",
        "main",
        "7000001",
        "auction_equipment_rejected",
        "quality_not_allowed",
    );
    for (digest, origin_id, payload) in
        [(5_u8, "main:7000001:return", scheduled_return), (6, "main:7000001:send", notice)]
    {
        assert!(find().await.expect("没有可沿用的结论").is_none(), "{origin_id} 之前");
        insert_pending_delivery(
            pool,
            Uuid::new_v4(),
            digest,
            "mail_intake",
            origin_id,
            SELLER,
            &payload,
        )
        .await;
    }
    match find().await {
        Err(ApplicationError::CompetitionTransaction(
            CompetitionTransactionError::MailReturnScheduled { reason, detail },
        )) => {
            assert_eq!(reason, Some(EquipmentRejectionReason::QualityNotAllowed));
            assert_eq!(detail.as_deref(), Some("Frozen body"));
        }
        other => panic!("应取回冻结的拒收决定：{:?}", other.map(|found| found.is_some())),
    }
}
