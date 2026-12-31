//! 邮件投稿的 take 与回执并存时，资产冲突门仍能以投稿事实闭合已完成的 take。
//!
//! 接受投稿后入站决定的 `delivery_ids` 是 [take, 投稿回执]。闭合查询不能用 jsonb 相等比较，否则数组含
//! 回执时不命中，已完成的 take 被当成未闭合出站动作，装备损失预览以 `conflicting_asset_operation` 阻断。
//! 回执未发送与已成功时放行；`delivery_ids` 不含 take、只含回执、take 证明不成立、take 只有 Admin 人工判成功
//! 结论（守卫上线前的存量形态）时仍失败关闭。

use auction_application::core::RequestHash;
use auction_application::mail::{
    MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryOperation, MailDeliveryOrigin,
    MailNotificationTemplate,
};
use auction_application::settlement::{SettlementEquipmentLossPort, SettlementWorkStore};
use auction_domain::CommandId;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::settlement::{
    SELLER, SOLD, Settled, record_equipment_cod_inventory_failure, seed, settle_through_ports,
};
use crate::support;
use crate::support::query_ext::{RunExt, scalar};

const MID: &str = "5550001";
const REJECTED_MID: &str = "5550000";

fn command(operation: MailDeliveryOperation, eid: &str) -> MailDeliveryCommand {
    // 取回与退回只携带装备；模板、结果码与正文只属于通知。
    let asset_action = operation != MailDeliveryOperation::Send;
    MailDeliveryCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        request_hash: RequestHash::new([if asset_action { 0x31 } else { 0x32 }; 32]),
        origin: MailDeliveryOrigin::MailIntake,
        origin_id: format!("main:{MID}:{}", operation.as_str()),
        operation,
        world_id: "main".to_owned(),
        external_mail_id: MID.to_owned(),
        recipient: SELLER.to_owned(),
        template: (!asset_action).then_some(MailNotificationTemplate::AuctionSubmissionReceipt),
        result_code: (!asset_action).then(|| "accepted".to_owned()),
        user_key_user_id: None,
        credits: 0,
        cod: 0,
        attachment_ids: if asset_action { vec![eid.to_owned()] } else { Vec::new() },
        notification_body: (!asset_action).then(|| "Fixture submission receipt.".to_owned()),
    }
}

/// 把投递置为已成功；take 带原样证明，回执不需要装备证明。
async fn mark_succeeded(admin: &PgPool, delivery_id: Uuid, operation: &str, metadata: Value) {
    let now = Timestamp::now();
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'succeeded', sending_at = $2, completed_at = $3,
             external_reference = $4, result_metadata = $5
         WHERE id = $1",
    )
    .bind(delivery_id)
    .bind(now - Duration::minutes(30))
    .bind(now - Duration::minutes(20))
    .bind(format!("mooglemail:main:{operation}:{MID}"))
    .bind(metadata)
    .run(admin, "置投递成功")
    .await;
}

async fn set_delivery_ids(admin: &PgPool, ids: &[Uuid]) {
    sqlx::query(
        "UPDATE public.inbound_mail
         SET decision_metadata = jsonb_set(decision_metadata, '{delivery_ids}', $1)
         WHERE external_mail_id = $2",
    )
    .bind(json!(ids.iter().map(Uuid::to_string).collect::<Vec<_>>()))
    .bind(MID)
    .run(admin, "改写入站决定的投递列表")
    .await;
}

async fn blockers(store: &DatabaseStore, lot_id: Uuid) -> Vec<String> {
    store.preview_equipment_loss(lot_id).await.expect("预览装备损失").blockers
}

#[tokio::test]
async fn postgres_intake_take_with_receipt_closes_the_asset_conflict_gate() {
    let (_database, admin, service) = support::TestDatabase::owner_runtime().await;
    let seeded = seed(&admin).await;
    let Settled { claim, now, .. } = settle_through_ports(&admin, &service, &seeded).await;
    service.complete(claim, now).await.expect("完成结算 workflow");
    let pool = service.postgres_pool();
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, state_version, accounting_mode)
         VALUES ('1001', 'ready', 1, 'record_only')",
    )
    .run(pool, "写入只记账资金账户")
    .await;
    record_equipment_cod_inventory_failure(&service, seeded.lots[SOLD]).await;
    let lot_id = seeded.lots[SOLD];
    let eid = seeded.external_ids[SOLD].clone();
    assert!(blockers(&service, lot_id).await.is_empty(), "夹具在加入投稿事实前必须放行");

    // 该 lot 的来源改为邮件投稿，并写入与处理器同形的已接受入站决定与 take、回执入队。
    let admin_pool = admin.postgres_pool();
    sqlx::query(
        "UPDATE public.auction_submissions
         SET source_kind = 'mail', mailbox_key = 'mooglemail:main', external_mail_id = $2,
             source_reference = NULL, source_fingerprint = NULL
         WHERE id = (SELECT submission_id FROM public.lots WHERE id = $1)",
    )
    .bind(lot_id)
    .bind(MID)
    .run(admin_pool, "把寄售来源改为邮件投稿")
    .await;
    let submission_id: Uuid = scalar(
        admin_pool,
        "SELECT submission_id FROM public.lots WHERE id = $1",
        lot_id,
        "读取投稿",
    )
    .await;
    let auction_id: Uuid =
        scalar(admin_pool, "SELECT auction_id FROM public.lots WHERE id = $1", lot_id, "读取场次")
            .await;
    let take =
        service.enqueue(command(MailDeliveryOperation::Take, &eid)).await.expect("take 入队");
    let receipt =
        service.enqueue(command(MailDeliveryOperation::Send, &eid)).await.expect("回执入队");
    let received = Timestamp::now() - Duration::hours(1);
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest, received_at,
             status, decision_code, decision_metadata, processed_at, sender, subject)
         VALUES ($1, 'mooglemail:main', $2, 'main', 'equipment', $3, $4, 'accepted',
                 'auction_accepted', $5, $4 + interval '1 minute', $6, 'Auction submission')",
    )
    .bind(Uuid::new_v4())
    .bind(MID)
    .bind([0x33_u8; 32].as_slice())
    .bind(received)
    .bind(json!({
        "auction_id": auction_id.to_string(),
        "submission_id": submission_id.to_string(),
        "attachment_count": 1,
        "delivery_ids": [take.delivery_id.to_string(), receipt.delivery_id.to_string()],
        "receipt_enqueued": true,
    }))
    .bind(SELLER)
    .run(admin_pool, "写入入站决定")
    .await;
    let proof = |kind: &str| {
        json!({
            "proof": "action_removed_or_success_page",
            "operation": kind,
            "external_mail_id": MID,
            "expected_credits": 0,
            "expected_cod": 0,
            "expected_attachment_ids": [eid],
        })
    };
    mark_succeeded(admin_pool, take.delivery_id, "take", proof("take")).await;

    // 正例：回执尚未发送，再到回执已成功（此时与 take 的 status 相同）。
    assert!(blockers(&service, lot_id).await.is_empty(), "回执未发送时 take 应被闭合");
    mark_succeeded(admin_pool, receipt.delivery_id, "send", json!({})).await;
    assert!(blockers(&service, lot_id).await.is_empty(), "回执已成功时 take 应被闭合");

    // 反例：失败关闭的条件一律不放宽。
    let conflict = vec!["conflicting_asset_operation".to_owned()];
    set_delivery_ids(admin_pool, &[Uuid::new_v4(), receipt.delivery_id]).await;
    assert_eq!(blockers(&service, lot_id).await, conflict, "投递列表不含该 take 仍判冲突");
    set_delivery_ids(admin_pool, &[receipt.delivery_id]).await;
    assert_eq!(blockers(&service, lot_id).await, conflict, "回执不得当作 take 的闭合证据");
    set_delivery_ids(admin_pool, &[take.delivery_id, receipt.delivery_id]).await;
    assert!(blockers(&service, lot_id).await.is_empty(), "还原后重新闭合");
    sqlx::query(
        "UPDATE public.deliveries
         SET result_metadata = jsonb_set(result_metadata, '{proof}', '\"unproven\"'::jsonb)
         WHERE id = $1",
    )
    .bind(take.delivery_id)
    .run(admin_pool, "破坏 take 证明")
    .await;
    assert_eq!(blockers(&service, lot_id).await, conflict, "take 证明不成立仍判冲突");

    mark_succeeded(admin_pool, take.delivery_id, "take", proof("take")).await;
    assert!(blockers(&service, lot_id).await.is_empty(), "系统证明还原后重新闭合");

    // 更早一次整封拒收的退回：四种拒收决定都按同一证明闭合，其余决定码仍判冲突。
    let mut rejected = command(MailDeliveryOperation::Return, &eid);
    rejected.command_id = CommandId::from_uuid(Uuid::new_v4());
    rejected.request_hash = RequestHash::new([0x34; 32]);
    rejected.origin_id = format!("main:{REJECTED_MID}:return");
    rejected.external_mail_id = REJECTED_MID.to_owned();
    let rejected = service.enqueue(rejected).await.expect("拒收退回入队");
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest, received_at,
             status, decision_code, decision_metadata, processed_at, sender, subject)
         VALUES ($1, 'mooglemail:main', $2, 'main', 'equipment', $3, $4, 'rejected',
                 'auction_assets_rejected', $5, $4 + interval '1 minute', $6, 'Auction')",
    )
    .bind(Uuid::new_v4())
    .bind(REJECTED_MID)
    .bind([0x35_u8; 32].as_slice())
    .bind(Timestamp::now() - Duration::hours(2))
    .bind(json!({
        "attachment_count": 1,
        "delivery_ids": [rejected.delivery_id.to_string()],
    }))
    .bind(SELLER)
    .run(admin_pool, "写入拒收决定")
    .await;
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'succeeded', sending_at = $2, completed_at = $3,
             external_reference = $4, result_metadata = $5
         WHERE id = $1",
    )
    .bind(rejected.delivery_id)
    .bind(Timestamp::now() - Duration::minutes(50))
    .bind(Timestamp::now() - Duration::minutes(40))
    .bind(format!("mooglemail:main:return:{REJECTED_MID}"))
    .bind(json!({
        "proof": "action_removed_or_success_page",
        "operation": "return",
        "external_mail_id": REJECTED_MID,
    }))
    .run(admin_pool, "置拒收退回成功")
    .await;
    for code in [
        "auction_equipment_rejected",
        "auction_assets_rejected",
        "unknown_assets_rejected",
        "user_assets_rejected",
        "auction_no_attachments",
    ] {
        sqlx::query(
            "UPDATE public.inbound_mail SET decision_code = $1 WHERE external_mail_id = $2",
        )
        .bind(code)
        .bind(REJECTED_MID)
        .run(admin_pool, "改写拒收决定码")
        .await;
        let expected = if code == "auction_no_attachments" { conflict.clone() } else { Vec::new() };
        assert_eq!(blockers(&service, lot_id).await, expected, "拒收决定码 {code}");
    }
    sqlx::query("UPDATE public.inbound_mail SET decision_code = $1 WHERE external_mail_id = $2")
        .bind("auction_assets_rejected")
        .bind(REJECTED_MID)
        .run(admin_pool, "还原拒收决定码")
        .await;

    // 存量形态：守卫上线前 Admin 判成功的入站 take（其余列与系统成功行相同，引用也精确，
    // 只有人工结论、没有系统证明）。冲突门不承认人工结论，不得为它放宽（不变量 6：失败关闭）。
    mark_succeeded(
        admin_pool,
        take.delivery_id,
        "take",
        json!({"resolution": "admin_reconciled_succeeded"}),
    )
    .await;
    assert_eq!(blockers(&service, lot_id).await, conflict, "人工判成功的 take 仍判冲突");

    service.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}
