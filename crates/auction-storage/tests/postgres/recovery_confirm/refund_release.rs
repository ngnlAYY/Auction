//! `equipment_recovered` 之后重挂被阻断时，买方退款照常放行：恢复记录停在 `relist_pending`，但装备已有
//! 在库证明、阻断只关乎“装备能不能再卖”时，退款的履约校验、资产冲突门与资金转换都放行。
//!
//! 反例：没有放行时刻的历史行、其它阻断码、带人工核对指针、没有在库证明的记录都不放行。幂等：退款先
//! 付出、重挂之后才成功时，恢复记录按已满足的退款履约收口，不再发第二笔退款。邮件投稿来的成交，本标的
//! 自己的投稿 take 按精确证明闭合后退款放行。
//!
//! 夹具与“重挂阻断被解除”这一尚无生产入口的前置只用直接 SQL，被测路径走生产端口。

use std::time::Duration as StdDuration;

use auction_application::core::RequestHash;
use auction_application::recovery::{
    RecoveryCommandRepository, RecoveryConfirmationAction, RecoveryResolutionStore,
};
use auction_application::settlement::{
    FundingError, SettlementDeliveryPreparation, SettlementFulfillmentClaim,
    SettlementFulfillmentStore, SettlementInternalCommand, SettlementInternalCommitOutcome,
    SettlementInternalFulfillmentStore,
};
use auction_domain::{CommandId, RecoveryStage};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::confirmation;
use super::conflict_history::seed_finished_intake;
use super::recovered::fixture::{
    FUNDING_UID, Recovered, evidence, insert_funding, insert_recovered_sale,
};
use crate::support;
use crate::support::fixtures::historic_policy;
use crate::support::query_ext::{FetchExt, RunExt};

/// isekai 下一场草稿接收场次；`intake_opens_at` 已到达即构成赛季边界，为空则只是普通的重挂目标。
pub(super) async fn insert_next_draft(
    pool: &PgPool,
    sequence: i64,
    intake_opens_at: Option<Timestamp>,
) -> Uuid {
    let auction = Uuid::new_v4();
    let open = Timestamp::now() + Duration::days(1);
    let preview = open - Duration::hours(23);
    let end = open + Duration::days(1);
    let policy = historic_policy(
        end,
        100,
        100_000,
        100,
        json!({"version": 1, "mode": "hold_curve_v1", "anchors": []}),
        json!({"version": 1, "payment_timeout_seconds": 604_800, "mode": "remind_v1"}),
    );
    let mut transaction = pool.begin().await.expect("开启草稿场次事务");
    sqlx::query(
        "INSERT INTO public.auctions
            (id, world_id, sequence, title, status, scheduled_open_at, preview_scheduled_at,
             scheduled_end_at, effective_end_at, intake_opens_at, policy_snapshot)
         VALUES ($1, 'isekai', $2, 'Next isekai season', 'draft', $3, $4, $5, $5, $6, $7)",
    )
    .bind(auction)
    .bind(sequence)
    .bind(open)
    .bind(preview)
    .bind(end)
    .bind(intake_opens_at)
    .bind(policy)
    .run(&mut *transaction, "写入草稿场次")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_intake_targets (world_id, auction_id, target_status)
         VALUES ('isekai', $1, 'draft')",
    )
    .bind(auction)
    .run(&mut *transaction, "写入草稿接收目标")
    .await;
    transaction.commit().await.expect("提交草稿场次");
    auction
}

pub(super) async fn claim_refund(
    store: &DatabaseStore,
    refund: Uuid,
) -> SettlementFulfillmentClaim {
    let now = Timestamp::now();
    SettlementFulfillmentStore::claim_due(
        store,
        "refund-release-worker".to_owned(),
        now,
        now + Duration::minutes(5),
        20,
    )
    .await
    .expect("领取履约")
    .into_iter()
    .find(|claim| claim.obligation_id.as_uuid() == refund)
    .expect("equipment_recovered 后的买方退款可以领取")
}

async fn refund_command(
    pool: &PgPool,
    claim: &SettlementFulfillmentClaim,
) -> SettlementInternalCommand {
    let user = claim.recipient_user_id.expect("退款收件人是注册用户");
    let version: i64 = sqlx::query_scalar("SELECT state_version FROM public.users WHERE id = $1")
        .bind(user)
        .one(pool, "读取收件人版本")
        .await;
    SettlementInternalCommand::external_refund(claim.clone(), u64::try_from(version).ok())
        .expect("退款资金命令")
}

/// 以同一 claim 提交一次外部退款资金转换。
pub(super) async fn attempt_refund(
    store: &DatabaseStore,
    claim: &SettlementFulfillmentClaim,
    credential: Uuid,
) -> Result<SettlementInternalCommitOutcome, FundingError> {
    let command = refund_command(store.postgres_pool(), claim).await;
    store.prepare_external_refund(&command, &evidence(command.command_id, claim, credential)).await
}

/// 断言消息里的结果标签（提交结果类型不提供 Debug）。
pub(super) fn label(outcome: &Result<SettlementInternalCommitOutcome, FundingError>) -> String {
    match outcome {
        Ok(SettlementInternalCommitOutcome::Committed) => "committed".to_owned(),
        Ok(SettlementInternalCommitOutcome::RolledBack(error)) => format!("rolled_back({error:?})"),
        Ok(_) => "other".to_owned(),
        Err(error) => format!("error({error:?})"),
    }
}

/// 资金转换被拒：没有提交，资金用途仍是卖方货款。
async fn assert_refund_rejected(
    store: &DatabaseStore,
    recovered: &Recovered,
    claim: &SettlementFulfillmentClaim,
    credential: Uuid,
    case: &str,
) {
    let outcome = attempt_refund(store, claim, credential).await;
    assert!(
        matches!(
            outcome,
            Err(FundingError::Unproven)
                | Ok(SettlementInternalCommitOutcome::RolledBack(FundingError::Unproven))
        ),
        "{case}：退款不得放行，实际 {}",
        label(&outcome)
    );
    assert_eq!(
        allocations(store.postgres_pool(), recovered.lot_id).await,
        vec![("seller".to_owned(), 100), ("tax".to_owned(), 0)],
        "{case}：资金用途不变"
    );
}

async fn allocations(pool: &PgPool, lot_id: Uuid) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT purpose, amount FROM public.settlement_funding_allocations
         WHERE uid = $1 AND lot_id = $2 ORDER BY purpose",
    )
    .bind(FUNDING_UID)
    .bind(lot_id)
    .all(pool, "读取资金分配")
    .await
}

/// 恢复记录的阶段、阻断码与放行时刻是否已写。
pub(super) async fn recovery_row(
    pool: &PgPool,
    recovery_id: Uuid,
) -> (String, Option<String>, bool) {
    sqlx::query_as(
        "SELECT stage, blocking_code, refund_released_at IS NOT NULL
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(recovery_id)
    .one(pool, "读取恢复记录")
    .await
}

/// 退款义务状态、退款履约执行状态与退款投递数。
async fn refund_row(pool: &PgPool, refund: Uuid) -> (String, String, i64) {
    sqlx::query_as(
        "SELECT o.business_state, f.execution_state,
                (SELECT count(*) FROM public.deliveries AS d
                 WHERE d.origin_kind = 'settlement' AND d.origin_id = o.id::text)
         FROM public.settlement_obligations AS o
         JOIN public.settlement_obligation_fulfillments AS f ON f.obligation_id = o.id
         WHERE o.id = $1",
    )
    .bind(refund)
    .one(pool, "读取退款义务")
    .await
}

async fn set_recovery(pool: &PgPool, recovery_id: Uuid, assignment: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE public.settlement_recoveries SET {assignment} WHERE id = $1"
    )))
    .bind(recovery_id)
    .run(pool, "改写恢复记录前置")
    .await;
}

/// 资金转换提交之后，经同一 claim 的 prepare 与 activate 把退款送进发送队列。
pub(super) async fn enqueue_refund(
    store: &DatabaseStore,
    claim: SettlementFulfillmentClaim,
    credential: Uuid,
    refund: Uuid,
) {
    let deadline = || std::time::Instant::now() + StdDuration::from_secs(60);
    let preparation = SettlementDeliveryPreparation {
        delivery_id: Uuid::new_v4(),
        prepare_command_id: CommandId::from_uuid(Uuid::new_v4()),
        request_hash: RequestHash::from_canonical_bytes(b"refund-release-prepare"),
        recipient: claim.recipient.clone(),
        payload: json!({
            "schema_version": 1,
            "operation": "send",
            "world": "main",
            "template": "settlement_buyer_refund",
            "variables": {"amount": "100", "reference": refund.to_string()},
            "credits": 100,
            "cod": 0,
            "equipment_secret_refs": [],
        }),
    };
    let custody = evidence(preparation.prepare_command_id.as_uuid(), &claim, credential);
    let prepared = store
        .prepare_delivery(claim, preparation, Timestamp::now(), Some((&custody, deadline())))
        .await
        .expect("重挂仍被阻断时退款 prepare 放行");
    let next = prepared.next_claim;
    let activate = CommandId::from_uuid(Uuid::new_v4());
    let custody = evidence(activate.as_uuid(), &next, credential);
    store
        .activate_delivery(
            next,
            activate,
            RequestHash::from_canonical_bytes(b"refund-release-activate"),
            Timestamp::now(),
            Some((&custody, deadline())),
        )
        .await
        .expect("重挂仍被阻断时退款 activate 放行");
}

/// 下一场收件起点已到，确认 `equipment_recovered` 后恢复记录停在 `relist_pending/relist_season_closed`：
/// 买方退款仍能完成资金转换并进入发送队列，恢复记录不因此前进。之后重挂成功，恢复记录按已满足的
/// 退款履约收口，退款投递与资金用途都只有一份。
#[tokio::test]
async fn postgres_season_closed_relist_still_releases_the_buyer_refund() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let recovered = insert_recovered_sale(pool, 7_910_011).await;
    let draft =
        insert_next_draft(pool, 7_910_012, Some(Timestamp::now() - Duration::minutes(1))).await;
    let credential = insert_funding(pool, &recovered).await;
    let recovery_id = recovered.sale.recovery_id;
    let refund = recovered.sale.refund;

    let result = store
        .confirm_recovery(confirmation(
            &recovered.sale,
            RecoveryConfirmationAction::EquipmentRecovered,
        ))
        .await
        .expect("确认 equipment_recovered");
    assert_eq!(result.stage, RecoveryStage::RelistPending);
    let blocked = ("relist_pending".to_owned(), Some("relist_season_closed".to_owned()), true);
    assert_eq!(recovery_row(pool, recovery_id).await, blocked, "阻断与放行时刻同一事务写入");
    assert_eq!(refund_row(pool, refund).await, ("ready".to_owned(), "pending".to_owned(), 0));

    let claim = claim_refund(&store, refund).await;

    // 反例：放行只认“有放行时刻 + 阻断只关乎再售 + 无人工指针”，逐项破坏后都被拒。
    set_recovery(pool, recovery_id, "refund_released_at = NULL").await;
    assert_refund_rejected(&store, &recovered, &claim, credential, "没有放行时刻的历史行").await;
    set_recovery(pool, recovery_id, "refund_released_at = updated_at").await;
    for code in ["recovery_delivery_failed", "send_unattributed", "cod_delivery_admin_failed"] {
        sqlx::query("UPDATE public.settlement_recoveries SET blocking_code = $2 WHERE id = $1")
            .bind(recovery_id)
            .bind(code)
            .run(pool, "改写阻断码")
            .await;
        assert_refund_rejected(&store, &recovered, &claim, credential, code).await;
    }
    set_recovery(pool, recovery_id, "blocking_code = 'relist_season_closed'").await;
    sqlx::query(
        "UPDATE public.settlement_recoveries SET manual_reconcile_delivery_id = $2 WHERE id = $1",
    )
    .bind(recovery_id)
    .bind(recovered.take_delivery)
    .run(pool, "写入人工核对指针")
    .await;
    assert_refund_rejected(&store, &recovered, &claim, credential, "带人工核对指针").await;
    set_recovery(pool, recovery_id, "manual_reconcile_delivery_id = NULL").await;
    // 没有在库证明（四个证明列同空同有）时不退款。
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
    assert_refund_rejected(&store, &recovered, &claim, credential, "没有在库证明").await;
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
    assert_eq!(recovery_row(pool, recovery_id).await, blocked);

    // 正例：同一条命令并发提交两次，资金用途只转换一次。
    let (first, second) = tokio::join!(
        attempt_refund(&store, &claim, credential),
        attempt_refund(&store, &claim, credential)
    );
    assert!(
        matches!(first, Ok(SettlementInternalCommitOutcome::Committed))
            || matches!(second, Ok(SettlementInternalCommitOutcome::Committed)),
        "重挂被赛季边界阻断时退款资金转换应提交：{} / {}",
        label(&first),
        label(&second)
    );
    let converted =
        vec![("refund".to_owned(), 100), ("seller".to_owned(), 0), ("tax".to_owned(), 0)];
    assert_eq!(allocations(pool, recovered.lot_id).await, converted);
    enqueue_refund(&store, claim, credential, refund).await;
    assert_eq!(refund_row(pool, refund).await, ("ready".to_owned(), "enqueued".to_owned(), 1));
    assert_eq!(recovery_row(pool, recovery_id).await, blocked, "退款付出不推进恢复记录");

    // 退款在远端被领取（外部结果，SQL 模拟）。恢复记录仍在 relist_pending，退款收口不认它。
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', proof_kind = 'mooglemail_sent_collected',
             proof_reference = '7910011', proof_digest = decode(repeat('e1', 32), 'hex'),
             proof_observed_at = date_trunc('second', clock_timestamp()),
             completed_at = date_trunc('second', clock_timestamp()),
             claim_token = NULL, claimed_at = NULL, claim_expires_at = NULL
         WHERE obligation_id = $1",
    )
    .bind(refund)
    .run(pool, "退款履约已满足")
    .await;
    let later = Timestamp::now() + Duration::minutes(2);
    assert_eq!(store.complete_due_refund(later).await.expect("退款收口扫描"), None);
    assert_eq!(
        store.advance_due_relist(later, Duration::minutes(5)).await.expect("到期重挂扫描"),
        None,
        "带阻断码的记录不自动重挂"
    );

    // 重挂阻断被解除（当前没有生产入口，SQL 模拟）之后重挂成功，恢复记录进入 refunding 并按已满足
    // 的退款履约完成；不再发第二笔退款。
    sqlx::query("UPDATE public.auctions SET intake_opens_at = NULL WHERE id = $1")
        .bind(draft)
        .run(pool, "撤掉赛季边界")
        .await;
    set_recovery(pool, recovery_id, "blocking_code = NULL, next_attempt_at = updated_at").await;
    let relisted = store
        .advance_due_relist(later, Duration::minutes(5))
        .await
        .expect("重挂")
        .expect("应领取到解除阻断的记录");
    assert_eq!(relisted.recovery_id.as_uuid(), recovery_id);
    assert_eq!(relisted.stage, RecoveryStage::Refunding);
    let completed = store
        .complete_due_refund(Timestamp::now() + Duration::minutes(2))
        .await
        .expect("退款收口")
        .expect("已满足的退款让恢复记录完成");
    assert!(completed.completed);
    assert_eq!(completed.recovery_id.as_uuid(), recovery_id);
    assert_eq!(refund_row(pool, refund).await, ("ready".to_owned(), "satisfied".to_owned(), 1));
    assert_eq!(allocations(pool, recovered.lot_id).await, converted, "资金用途没有第二次转换");
    let now = Timestamp::now() + Duration::minutes(10);
    let reclaimed = SettlementFulfillmentStore::claim_due(
        &store,
        "refund-release-worker".to_owned(),
        now,
        now + Duration::minutes(5),
        20,
    )
    .await
    .expect("领取履约");
    assert!(
        reclaimed.iter().all(|claim| claim.obligation_id.as_uuid() != refund),
        "已满足的退款不再被领取"
    );

    store.postgres_pool().close().await;
}

/// Worker 到期重挂写阻断的入口同样记录放行时刻：确认时没有重挂目标，恢复记录以无阻断的
/// `relist_pending` 等待，此时退款不放行；之后出现赛季边界，到期重挂把它阻断并写入放行时刻，退款随即
/// 可以完成资金转换。
#[tokio::test]
async fn postgres_worker_relist_block_releases_the_buyer_refund() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let recovered = insert_recovered_sale(pool, 7_910_021).await;
    let credential = insert_funding(pool, &recovered).await;
    let recovery_id = recovered.sale.recovery_id;
    let refund = recovered.sale.refund;

    let result = store
        .confirm_recovery(confirmation(
            &recovered.sale,
            RecoveryConfirmationAction::EquipmentRecovered,
        ))
        .await
        .expect("确认 equipment_recovered");
    assert_eq!(result.stage, RecoveryStage::RelistPending);
    assert_eq!(
        recovery_row(pool, recovery_id).await,
        ("relist_pending".to_owned(), None, false),
        "只是等待重挂目标时不写放行时刻"
    );
    let claim = claim_refund(&store, refund).await;
    assert_refund_rejected(&store, &recovered, &claim, credential, "等待重挂目标").await;

    insert_next_draft(pool, 7_910_022, Some(Timestamp::now() - Duration::minutes(1))).await;
    let blocked = store
        .advance_due_relist(Timestamp::now() + Duration::days(1), Duration::minutes(5))
        .await
        .expect("到期重挂")
        .expect("应领取到等待重挂的记录");
    assert_eq!(blocked.recovery_id.as_uuid(), recovery_id);
    assert!(!blocked.completed);
    assert_eq!(
        recovery_row(pool, recovery_id).await,
        ("relist_pending".to_owned(), Some("relist_season_closed".to_owned()), true)
    );

    let outcome = attempt_refund(&store, &claim, credential).await;
    assert!(
        matches!(outcome, Ok(SettlementInternalCommitOutcome::Committed)),
        "Worker 写下阻断后退款放行，实际 {}",
        label(&outcome)
    );
    assert_eq!(
        allocations(pool, recovered.lot_id).await,
        vec![("refund".to_owned(), 100), ("seller".to_owned(), 0), ("tax".to_owned(), 0)]
    );

    store.postgres_pool().close().await;
}

/// 邮件投稿来的装备（生产上的主要来源）：本标的自己的投稿 take 是早已收口的入库历史，买方退款放行时
/// 按精确证明闭合，不再把它当作未解释的出站动作。take 的证明不成立（结果未知）时仍被拒。
#[tokio::test]
async fn postgres_mail_submitted_sale_refund_closes_its_own_intake_take() {
    let (_database, admin, store) = support::TestDatabase::owner_runtime().await;
    let pool = admin.postgres_pool();
    let recovered = insert_recovered_sale(pool, 7_910_031).await;
    insert_next_draft(pool, 7_910_032, Some(Timestamp::now() - Duration::minutes(1))).await;
    let credential = insert_funding(pool, &recovered).await;
    let recovery_id = recovered.sale.recovery_id;
    let refund = recovered.sale.refund;
    // 来源改为邮件投稿并补上已证明成功的投稿 take（夹具的义务与生产一样带投稿引用）。
    let eid: String = sqlx::query_scalar(
        "SELECT equipment.external_equipment_id
         FROM public.lots AS lot
         JOIN public.equipment AS equipment ON equipment.id = lot.equipment_id
         WHERE lot.id = $1",
    )
    .bind(recovered.lot_id)
    .one(pool, "读取装备外部编号")
    .await;
    let take =
        seed_finished_intake(pool, &store, recovered.lot_id, "isekai", "Recovery seller", &eid)
            .await;

    let result = store
        .confirm_recovery(confirmation(
            &recovered.sale,
            RecoveryConfirmationAction::EquipmentRecovered,
        ))
        .await
        .expect("确认 equipment_recovered");
    assert_eq!(result.stage, RecoveryStage::RelistPending);
    assert_eq!(
        recovery_row(pool, recovery_id).await,
        ("relist_pending".to_owned(), Some("relist_season_closed".to_owned()), true)
    );
    let claim = claim_refund(&store, refund).await;

    // 反例：投稿 take 结果未知，不能证明装备确已入库，仍按冲突拒绝。
    sqlx::query(
        "UPDATE public.deliveries
         SET result_metadata = result_metadata || '{\"outcome_unknown\": true}'::jsonb
         WHERE id = $1",
    )
    .bind(take)
    .run(pool, "反例：投稿 take 结果未知")
    .await;
    assert_refund_rejected(&store, &recovered, &claim, credential, "投稿 take 缺精确证明").await;
    sqlx::query(
        "UPDATE public.deliveries SET result_metadata = result_metadata - 'outcome_unknown'
         WHERE id = $1",
    )
    .bind(take)
    .run(pool, "还原投稿 take 证明")
    .await;

    let outcome = attempt_refund(&store, &claim, credential).await;
    assert!(
        matches!(outcome, Ok(SettlementInternalCommitOutcome::Committed)),
        "邮件投稿来的成交，退款按精确证明闭合本标的投稿 take 后放行，实际 {}",
        label(&outcome)
    );
    assert_eq!(
        allocations(pool, recovered.lot_id).await,
        vec![("refund".to_owned(), 100), ("seller".to_owned(), 0), ("tax".to_owned(), 0)]
    );

    store.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}

/// 寄售占用的重挂阻断（`relist_equipment_held`）与赛季关闭同样放行买方退款。两种阻断由同一条 UPDATE
/// 写入、只是阻断码不同；寄售预约夹具只有 main 世界，这里在赛季关闭写下的阻断上用 SQL 换成寄售占用
/// 的阻断码，被测的是放行谓词对该码的判定。
#[tokio::test]
async fn postgres_equipment_held_relist_block_releases_the_buyer_refund() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let recovered = insert_recovered_sale(pool, 7_910_041).await;
    insert_next_draft(pool, 7_910_042, Some(Timestamp::now() - Duration::minutes(1))).await;
    let credential = insert_funding(pool, &recovered).await;
    let recovery_id = recovered.sale.recovery_id;

    store
        .confirm_recovery(confirmation(
            &recovered.sale,
            RecoveryConfirmationAction::EquipmentRecovered,
        ))
        .await
        .expect("确认 equipment_recovered");
    set_recovery(pool, recovery_id, "blocking_code = 'relist_equipment_held'").await;
    assert_eq!(
        recovery_row(pool, recovery_id).await,
        ("relist_pending".to_owned(), Some("relist_equipment_held".to_owned()), true)
    );

    let claim = claim_refund(&store, recovered.sale.refund).await;
    let outcome = attempt_refund(&store, &claim, credential).await;
    assert!(
        matches!(outcome, Ok(SettlementInternalCommitOutcome::Committed)),
        "寄售占用阻断下退款放行，实际 {}",
        label(&outcome)
    );
    assert_eq!(
        allocations(pool, recovered.lot_id).await,
        vec![("refund".to_owned(), 100), ("seller".to_owned(), 0), ("tax".to_owned(), 0)]
    );

    store.postgres_pool().close().await;
}
