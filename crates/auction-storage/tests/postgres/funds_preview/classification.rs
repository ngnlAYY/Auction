//! 投递与恢复动作的分类：零资产通知的终态失败、已释放的未寄出投递、在途收款及其召回派生项。

use auction_application::mail::{
    MailDeliveryOrigin, MailNotificationField, MailNotificationTemplate,
};
use auction_application::recovery::RecoveryWorkStore;
use auction_domain::RecoveryPolicy;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{BUYER, Mode, preview, seed_env, seed_sale_at, send_payment, submit};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 一条已落库的通知投递行。
struct Notice {
    id: Uuid,
    command_id: Uuid,
    origin: MailDeliveryOrigin,
    origin_id: String,
    payload: Value,
}

/// 按来源生成满足来源身份与模板约束的零资产 Send 通知（与入队校验同一口径）。
fn notice(origin: MailDeliveryOrigin) -> Notice {
    let template = MailNotificationTemplate::ALL
        .into_iter()
        .find(|template| template.binding().origin == origin)
        .expect("来源有通知模板");
    let binding = template.binding();
    let command_id = Uuid::new_v4();
    let (origin_id, external_mail_id) = match origin {
        MailDeliveryOrigin::LotWatch => (format!("lot_watch:{command_id}"), command_id.to_string()),
        MailDeliveryOrigin::SellerSummary => {
            (format!("seller_summary:{}:alice", Uuid::new_v4()), command_id.to_string())
        }
        MailDeliveryOrigin::ConsignmentNotice => {
            let notice_id = Uuid::new_v4();
            (format!("consignment_notice:{notice_id}"), format!("consignment-notice:{notice_id}"))
        }
        MailDeliveryOrigin::SettlementRecoveryAction => {
            (format!("recovery:{}", Uuid::new_v4()), "4243".to_owned())
        }
        other => panic!("夹具未覆盖的来源：{other:?}"),
    };
    Notice {
        id: Uuid::new_v4(),
        command_id,
        origin,
        origin_id,
        payload: json!({
            "schema_version": 1,
            "operation": "send",
            "world": binding.world.unwrap_or("main"),
            "external_mail_id": external_mail_id,
            "template": template.as_str(),
            "result_code": binding.result_codes[0],
            "body": (binding.body == MailNotificationField::Required).then_some("Frozen notice body"),
            "user_key_user_id": (binding.user_key == MailNotificationField::Required)
                .then(Uuid::new_v4),
            "credits": 0,
            "cod": 0,
            "attachment_ids": [],
        }),
    }
}

/// 写入一条已进入发送围栏后终结的投递。
async fn insert_terminal(
    pool: &PgPool,
    notice: &Notice,
    status: &str,
    failure_code: &str,
    metadata: Value,
) {
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at, failure_code,
             result_metadata)
         VALUES ($1, $2, decode(repeat('77', 32), 'hex'), $3, $4, 'Gone Player', $5, $6, 1, 1,
                 clock_timestamp(), clock_timestamp(), clock_timestamp(), $7, $8)",
    )
    .bind(notice.id)
    .bind(notice.command_id)
    .bind(notice.origin.as_str())
    .bind(&notice.origin_id)
    .bind(&notice.payload)
    .bind(status)
    .bind(failure_code)
    .bind(metadata)
    .run(pool, "写入终态投递")
    .await;
}

fn delivery_blockers(blockers: &[String], id: Uuid) -> Vec<String> {
    let prefix = format!("delivery:\"{id}\":");
    blockers.iter().filter_map(|item| item.strip_prefix(&prefix)).map(str::to_owned).collect()
}

/// 收件人不存在而确定失败、或被 Admin 判失败的零资产通知不再算结果未知，开户不被它们挡住。
#[tokio::test]
async fn postgres_funds_preview_assetless_notification_failures_are_not_outcome_unknown() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let mut ids = Vec::new();
    for origin in [
        MailDeliveryOrigin::LotWatch,
        MailDeliveryOrigin::SellerSummary,
        MailDeliveryOrigin::ConsignmentNotice,
    ] {
        let notice = notice(origin);
        insert_terminal(
            pool,
            &notice,
            "failed",
            "recipient_not_found",
            json!({"outcome_unknown": false, "zero_asset_notification": true}),
        )
        .await;
        ids.push(notice.id);
    }
    let judged = notice(MailDeliveryOrigin::LotWatch);
    insert_terminal(
        pool,
        &judged,
        "failed",
        "admin_reconciled_failed",
        json!({"resolution": "admin_reconciled_failed"}),
    )
    .await;
    ids.push(judged.id);

    let preview = preview(&store).await;
    assert_eq!(preview.blockers, Vec::<String>::new());
    ids.sort();
    assert_eq!(preview.facts["assetless_failed_deliveries"], json!(ids));
    let (_, opened) = submit(&store, &env, Mode::RecordOnly, 0).await;
    assert_eq!(opened.expect("record_only 开户应提交"), "ready");
}

/// 反例：带现金的失败投递、停在人工核对的零资产通知、载荷缺必填字段的失败投递仍然阻断。
#[tokio::test]
async fn postgres_funds_preview_unproven_failures_still_block() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let failed = json!({"outcome_unknown": false});

    let mut with_cash = notice(MailDeliveryOrigin::LotWatch);
    with_cash.payload["credits"] = json!(5);
    insert_terminal(pool, &with_cash, "failed", "recipient_not_found", failed.clone()).await;

    let unknown = notice(MailDeliveryOrigin::SellerSummary);
    insert_terminal(
        pool,
        &unknown,
        "manual_reconcile",
        "gateway_outcome_unknown",
        json!({"outcome_unknown": true}),
    )
    .await;

    let mut truncated = notice(MailDeliveryOrigin::LotWatch);
    truncated.payload.as_object_mut().expect("载荷是对象").remove("attachment_ids");
    insert_terminal(pool, &truncated, "failed", "recipient_not_found", failed).await;

    let preview = preview(&store).await;
    assert_eq!(
        delivery_blockers(&preview.blockers, with_cash.id),
        ["failed_assets_unproven", "outcome_unknown"]
    );
    assert_eq!(delivery_blockers(&preview.blockers, unknown.id), ["outcome_unknown"]);
    assert_eq!(delivery_blockers(&preview.blockers, truncated.id), ["outcome_unknown"]);
    assert_eq!(preview.facts["assetless_failed_deliveries"], json!([]));
    for blocker in &preview.blockers {
        assert!(preview.blocks.add_funds.contains(blocker), "追加额度同样被挡：{blocker}");
        assert!(!preview.blocks.reverify.contains(blocker), "零额复核不看证明类：{blocker}");
    }
}

/// 资金占用已按系统证明释放的未寄出投递不算结果未知，也不算资产不明；缺少释放处置标记的同码
/// 失败照常阻断。
#[tokio::test]
async fn postgres_funds_preview_released_unsent_delivery_is_not_outcome_unknown() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let mut released = notice(MailDeliveryOrigin::LotWatch);
    released.payload["credits"] = json!(90);
    insert_terminal(
        pool,
        &released,
        "failed",
        "funding_released_unsent",
        json!({"resolution": "operator_released_unsent"}),
    )
    .await;
    let mut unmarked = notice(MailDeliveryOrigin::LotWatch);
    unmarked.payload["credits"] = json!(90);
    insert_terminal(pool, &unmarked, "failed", "funding_released_unsent", json!({})).await;

    let preview = preview(&store).await;
    assert_eq!(delivery_blockers(&preview.blockers, released.id), Vec::<String>::new());
    assert_eq!(
        delivery_blockers(&preview.blockers, unmarked.id),
        ["failed_assets_unproven", "outcome_unknown"]
    );
}

/// 该恢复记录上某种动作的 ID。
async fn action_id(pool: &PgPool, recovery_id: Uuid, kind: &str) -> Uuid {
    sqlx::query_scalar(
        "SELECT id FROM public.settlement_recovery_actions WHERE recovery_id = $1 AND kind = $2",
    )
    .bind(recovery_id)
    .bind(kind)
    .one(pool, "读取恢复动作")
    .await
}

/// 终态失败的零资产付款提醒没有资产去向需要核对：提醒动作与它的投递都不再阻断。
/// 反例：提醒停在结果未知（人工核对）时，动作与投递照常阻断。
#[tokio::test]
async fn postgres_funds_preview_failed_assetless_reminder_is_not_unresolved() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let settled_at = (Timestamp::now() - Duration::days(10))
        .duration_trunc(Duration::minutes(1))
        .expect("按分钟取整");
    let sale = seed_sale_at(pool, 9_930_002, settled_at, super::Unwritten::None).await;
    send_payment(&store, &env, &sale).await;
    let recovery_id: Uuid =
        sqlx::query_scalar("SELECT id FROM public.settlement_recoveries WHERE lot_id = $1")
            .bind(sale.lot_id)
            .one(pool, "读取恢复记录")
            .await;
    store
        .advance_due_case(settled_at + Duration::days(7) + Duration::minutes(1))
        .await
        .expect("推进逾期")
        .expect("应推进逾期的恢复记录");
    let reminder = action_id(pool, recovery_id, "payment_reminder").await;
    let mail = notice(MailDeliveryOrigin::SettlementRecoveryAction);
    insert_terminal(
        pool,
        &mail,
        "failed",
        "recipient_not_found",
        json!({"outcome_unknown": false, "zero_asset_notification": true}),
    )
    .await;
    let set_action = async |state: &str| {
        sqlx::query(
            "UPDATE public.settlement_recovery_actions
             SET execution_state = $2, last_error_code = 'recovery_delivery_failed',
                 delivery_id = $3, completed_at = clock_timestamp(),
                 updated_at = clock_timestamp()
             WHERE id = $1",
        )
        .bind(reminder)
        .bind(state)
        .bind(mail.id)
        .run(pool, "提醒动作终结")
        .await;
    };
    set_action("failed").await;
    let unresolved = format!("recovery_action:\"{reminder}\":assets_unresolved");

    let failed = preview(&store).await;
    assert!(!failed.blockers.contains(&unresolved), "{:?}", failed.blockers);
    assert_eq!(delivery_blockers(&failed.blockers, mail.id), Vec::<String>::new());

    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'manual_reconcile', failure_code = 'gateway_outcome_unknown',
             result_metadata = '{\"outcome_unknown\": true}'::jsonb
         WHERE id = $1",
    )
    .bind(mail.id)
    .run(pool, "提醒投递结果未知")
    .await;
    set_action("manual_reconcile").await;
    let unknown = preview(&store).await;
    assert!(unknown.blocks.add_funds.contains(&unresolved), "{:?}", unknown.blockers);
    assert_eq!(delivery_blockers(&unknown.blockers, mail.id), ["outcome_unknown"]);
}

/// 已外发未入账的拍卖 COD 属于在途收款：只挡首次开户；追加额度不挡，面额计入预留并在提交时逐笔
/// 登记；零额复核不挡。付款违约后的召回在写入前确定失败（买家已付款）时，召回动作、恢复阻断与
/// 召回投递都归入同一类，不另加预留。反例：召回投递的结果里缺少明确的“未外写”标记时，派生项回到
/// 证明类并重新挡住追加额度，召回投递重新算结果未知；在途收款本身仍不挡。
#[tokio::test]
async fn postgres_funds_preview_unclosed_collection_and_recall_items_become_a_reserve() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let settled_at = (Timestamp::now() - Duration::days(10))
        .duration_trunc(Duration::minutes(1))
        .expect("按分钟取整");
    let sale = seed_sale_at(pool, 9_930_001, settled_at, super::Unwritten::None).await;
    send_payment(&store, &env, &sale).await;
    let lot = format!("lot:\"{}\":", sale.lot_id);
    let unclosed = format!("{lot}payment_collection_unclosed");

    let sent = preview(&store).await;
    assert_eq!(sent.blockers, std::slice::from_ref(&unclosed), "首次开户仍被在途收款挡住");
    assert_eq!(sent.blocks.add_funds, Vec::<String>::new(), "在途收款不挡追加额度");
    assert_eq!(sent.blocks.reverify, Vec::<String>::new());
    assert_eq!(sent.collection_reserve, BUYER);
    let reserved = &sent.collection_reserve_lots;
    assert_eq!(reserved.len(), 1);
    assert_eq!(
        (reserved[0].lot_id, reserved[0].payment_obligation_id, reserved[0].face_amount),
        (sale.lot_id, sale.payment_obligation, BUYER)
    );
    assert_eq!(
        sent.facts["collection_reserve_items"],
        json!([{
            "kind": "lot", "id": sale.lot_id, "amount": BUYER,
            "payment_obligation_id": sale.payment_obligation,
            "delivery_id": reserved[0].delivery_id,
        }])
    );
    assert_eq!((sent.cash_floor.reverify, sent.cash_floor.add_funds_base), (0, BUYER));

    // 逾期提醒寄出、宽限期届满后判定违约，建立召回动作。
    let recovery_id: Uuid =
        sqlx::query_scalar("SELECT id FROM public.settlement_recoveries WHERE lot_id = $1")
            .bind(sale.lot_id)
            .one(pool, "读取恢复记录")
            .await;
    let overdue_at = settled_at + Duration::days(7) + Duration::minutes(1);
    store.advance_due_case(overdue_at).await.expect("推进逾期").expect("应推进逾期的恢复记录");
    let proven_at = overdue_at + Duration::hours(1);
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'satisfied', state_version = state_version + 1,
             proof_kind = 'delivery_recovery_reminder_sent', proof_reference = 'reminder-mid',
             proof_digest = decode(repeat('a1', 32), 'hex'), proof_observed_at = $2,
             completed_at = $2, updated_at = $2
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(recovery_id)
    .bind(proven_at)
    .run(pool, "提醒动作改为已满足")
    .await;
    store
        .declare_due_payment_default(proven_at + RecoveryPolicy::payment_default_grace())
        .await
        .expect("判定付款违约")
        .expect("宽限期届满必须判定");
    let recall = action_id(pool, recovery_id, "payment_recall").await;
    let recall_action = format!("recovery_action:\"{recall}\":assets_unresolved");
    let pending = preview(&store).await;
    assert_eq!(pending.blockers, std::slice::from_ref(&unclosed), "尚未准备的召回动作不是阻断项");

    // 买家已付款：召回在写入前确定失败，恢复记录留下投递失败阻断。
    let recall_delivery = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at, failure_code,
             result_metadata)
         VALUES ($1, $2, decode(repeat('78', 32), 'hex'), 'settlement_recovery_action', $3,
                 'Winner', $4, 'failed', 1, 1, clock_timestamp(), clock_timestamp(),
                 clock_timestamp(), 'recall_unavailable', $5)",
    )
    .bind(recall_delivery)
    .bind(Uuid::new_v4())
    .bind(format!("recovery:{recall}"))
    .bind(json!({
        "schema_version": 1, "operation": "return", "world": "main",
        "external_mail_id": super::payment_mail_id(&sale), "credits": 0, "cod": BUYER,
        "attachment_ids": [sale.external_equipment_id],
    }))
    .bind(json!({
        "stage": "action_preflight", "operation": "return", "category": "recall_unavailable",
        "write_started": false, "outcome_unknown": false,
    }))
    .run(pool, "写入确定未外写的召回投递")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'failed', last_error_code = 'recovery_delivery_failed',
             delivery_id = $2, completed_at = clock_timestamp(), updated_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(recall)
    .bind(recall_delivery)
    .run(pool, "召回动作失败")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries SET blocking_code = 'recovery_delivery_failed'
         WHERE id = $1",
    )
    .bind(recovery_id)
    .run(pool, "写入召回失败阻断")
    .await;

    let failed = preview(&store).await;
    let mut expected = vec![format!("{lot}recovery_blocked"), unclosed.clone(), recall_action];
    expected.sort();
    assert_eq!(failed.blockers, expected, "召回投递本身不再算结果未知");
    assert_eq!(failed.blocks.add_funds, Vec::<String>::new(), "派生项同属在途收款，不挡追加额度");
    assert_eq!(failed.blocks.reverify, Vec::<String>::new(), "零额复核不被在途收款挡住");
    assert_eq!(failed.collection_reserve, BUYER, "派生项不另加预留");
    assert_eq!(failed.facts["verified_unwritten_recalls"], json!([recall_delivery]));

    sqlx::query(
        "UPDATE public.deliveries SET result_metadata = result_metadata - 'write_started'
         WHERE id = $1",
    )
    .bind(recall_delivery)
    .run(pool, "去掉未外写标记")
    .await;
    let unproven = preview(&store).await;
    let mut proof = expected.clone();
    proof.push(format!("delivery:\"{recall_delivery}\":failed_assets_unproven"));
    proof.push(format!("delivery:\"{recall_delivery}\":outcome_unknown"));
    proof.sort();
    assert_eq!(unproven.blockers, proof, "缺标记时召回投递重新算结果未知");
    let add_funds: Vec<String> = proof.iter().filter(|item| **item != unclosed).cloned().collect();
    assert_eq!(unproven.blocks.add_funds, add_funds, "派生项回到证明类，只有在途收款本身不挡追加");
    assert_eq!(unproven.facts["verified_unwritten_recalls"], json!([]));
}

/// 带载体现金的付款召回（isekai 付款载体的形状：现金 1C、COD 为货款加载体额，这里由 SQL 写在一笔
/// main 成交上）已成功，召回动作凭证明收口、冻结预期等于投递载荷时，不再报现金去向不明。
/// 反例：动作转人工核对，或冻结预期与载荷不符时照常阻断追加额度。
#[tokio::test]
async fn postgres_funds_preview_settled_carrier_recall_cash_is_not_unattributed() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let settled_at = (Timestamp::now() - Duration::days(10))
        .duration_trunc(Duration::minutes(1))
        .expect("按分钟取整");
    let sale = seed_sale_at(pool, 9_930_003, settled_at, super::Unwritten::None).await;
    send_payment(&store, &env, &sale).await;
    let recovery_id: Uuid =
        sqlx::query_scalar("SELECT id FROM public.settlement_recoveries WHERE lot_id = $1")
            .bind(sale.lot_id)
            .one(pool, "读取恢复记录")
            .await;
    let overdue_at = settled_at + Duration::days(7) + Duration::minutes(1);
    store.advance_due_case(overdue_at).await.expect("推进逾期").expect("应推进逾期的恢复记录");
    let proven_at = overdue_at + Duration::hours(1);
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'satisfied', state_version = state_version + 1,
             proof_kind = 'delivery_recovery_reminder_sent', proof_reference = 'reminder-mid',
             proof_digest = decode(repeat('a1', 32), 'hex'), proof_observed_at = $2,
             completed_at = $2, updated_at = $2
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(recovery_id)
    .bind(proven_at)
    .run(pool, "提醒动作改为已满足")
    .await;
    store
        .declare_due_payment_default(proven_at + RecoveryPolicy::payment_default_grace())
        .await
        .expect("判定付款违约")
        .expect("宽限期届满必须判定");
    let recall = action_id(pool, recovery_id, "payment_recall").await;

    const CARRIER: i64 = 1;
    let mail_id = super::payment_mail_id(&sale);
    let recall_delivery = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at,
             external_reference, result_metadata)
         VALUES ($1, $2, decode(repeat('79', 32), 'hex'), 'settlement_recovery_action', $3,
                 'Winner', $4, 'succeeded', 1, 1, clock_timestamp(), clock_timestamp(),
                 clock_timestamp(), $5, $6)",
    )
    .bind(recall_delivery)
    .bind(Uuid::new_v4())
    .bind(format!("recovery:{recovery_id}"))
    .bind(json!({
        "schema_version": 1, "operation": "return", "world": "main",
        "external_mail_id": mail_id, "credits": CARRIER, "cod": BUYER + CARRIER,
        "attachment_ids": [],
    }))
    .bind(format!("mooglemail:main:return:{mail_id}"))
    .bind(json!({
        "operation": "return", "external_mail_id": mail_id, "proof": "sent_recall_observed_v1",
        "expected_credits": CARRIER, "expected_cod": BUYER + CARRIER,
        "expected_attachment_ids": [],
    }))
    .run(pool, "写入已成功的载体召回投递")
    .await;
    // 第二个参数为真时按证明收口，否则转人工核对；第三个参数是动作冻结的 COD 预期。
    let set_recall = async |satisfied: bool, expected_cod: i64| {
        sqlx::query(
            "UPDATE public.settlement_recovery_actions
             SET execution_state = CASE WHEN $3 THEN 'satisfied' ELSE 'manual_reconcile' END,
                 delivery_id = $2, expected_credits = $4, expected_cod = $5,
                 proof_kind = CASE WHEN $3 THEN 'delivery_recovery_recall_succeeded' END,
                 proof_reference = CASE WHEN $3 THEN $6 END,
                 proof_digest = CASE WHEN $3 THEN decode(repeat('a2', 32), 'hex') END,
                 proof_observed_at = CASE WHEN $3 THEN GREATEST(created_at, clock_timestamp()) END,
                 last_error_code = CASE WHEN $3 THEN NULL ELSE 'recovery_outcome_unknown' END,
                 completed_at = GREATEST(created_at, clock_timestamp()),
                 updated_at = GREATEST(created_at, clock_timestamp())
             WHERE id = $1",
        )
        .bind(recall)
        .bind(recall_delivery)
        .bind(satisfied)
        .bind(CARRIER)
        .bind(expected_cod)
        .bind(&mail_id)
        .run(pool, "改写召回动作")
        .await;
    };
    let unattributed = format!("delivery:\"{recall_delivery}\":legacy_generic_cash_unattributed");

    set_recall(true, BUYER + CARRIER).await;
    let settled = preview(&store).await;
    assert_eq!(delivery_blockers(&settled.blockers, recall_delivery), Vec::<String>::new());

    set_recall(false, BUYER + CARRIER).await;
    let manual = preview(&store).await;
    assert!(manual.blocks.add_funds.contains(&unattributed), "{:?}", manual.blockers);

    set_recall(true, BUYER).await;
    let mismatched = preview(&store).await;
    assert!(mismatched.blocks.add_funds.contains(&unattributed), "{:?}", mismatched.blockers);
}
