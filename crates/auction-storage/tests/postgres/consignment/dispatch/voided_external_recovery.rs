//! 恢复后外部核对对“已作废、尚未重发”的寄售轮投递的恢复身份（PG18）。
//!
//! 作废清空了行上的 sending_at，delivery_current_send_attempt 不再解析出当前尝试；恢复身份必须仍取
//! 该已作废尝试的冻结预期（带标题），否则已领取的匹配邮件只得到未决阻塞，Admin 对账重试会把同一件
//! 装备再寄一次。保护不变量 4、6：外部结果未知时转人工，绝不重发。
//!
//! 领取、起写、作废、迟到证据、恢复身份读取、隔离与 Admin 动作都走生产端口；通用投递的反例用 SQL 夹具。

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, VOID_ESCALATION_COUNT, WriteStart,
};
use auction_application::core::ApplicationError;
use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminError, DeliveryAdminGuardBlocker,
    DeliveryAdminGuardSnapshot, DeliveryAdminPort,
};
use auction_application::recovery::{
    EXTERNAL_RECOVERY_AMBIGUOUS_REASON, ExternalRecoveryDeliveryExpectation,
    ExternalRecoveryQuarantineMatch, ExternalRecoverySendEvidence, ExternalRecoveryStore,
    ExternalRecoveryUnresolvedBlock, SentDetailMatch, sent_detail_match,
};
use auction_domain::DeliveryStatus;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use super::fixture::Seeded;
use super::void::{Leg, fulfillment, lease, make_due, sent, start, void};
use super::void_admin_shape::{admin_reads, all, shape};
use crate::support::query_ext::{FetchExt, RunExt};

/// 夹具首轮冻结的标题（FakeContent）。
const SUBJECT: &str = "fake subject";

async fn expectation_of(
    store: &DatabaseStore,
    delivery_id: Uuid,
) -> Option<ExternalRecoveryDeliveryExpectation> {
    store
        .pending_claimed_send_expectations()
        .await
        .expect("读取恢复投递身份")
        .into_iter()
        .find(|expectation| expectation.delivery_id == delivery_id)
}

/// 领取并首次起写、随后作废；起写前的 claimed 形态按 payload 重建身份（对照）。
async fn voided(seeded: &Seeded) -> Leg {
    let leg = lease(seeded).await.expect("有待派发的首轮");
    let never_started =
        expectation_of(&seeded.runtime, leg.attempt.delivery_id).await.expect("claimed 在候选里");
    assert_eq!(never_started.evidence, ExternalRecoverySendEvidence::RestoredPayload);
    assert_eq!(never_started.subject, None, "从未起写的轮投递没有冻结标题");
    let first = start(seeded, leg).await;
    assert!(matches!(first, WriteStart::FirstCommitted { .. }), "{first:?}");
    assert!(
        expectation_of(&seeded.runtime, leg.attempt.delivery_id).await.is_none(),
        "sending 不在 pending / claimed 核对范围"
    );
    void(seeded, leg).await.expect("作废");
    leg
}

/// 已领取的 Sent 详情与恢复身份精确匹配 → 隔离（external_recovery_sent_match）→ 详情可读、三个会重发
/// 或判未发的 Admin 动作都被 SentSighted 拒绝且不留写入。
async fn assert_collected_match_quarantines(seeded: &Seeded, delivery_id: Uuid, fence: u64) {
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let identity = expectation_of(store, delivery_id).await.expect("作废后的轮投递在候选里");
    assert_eq!(identity.evidence, ExternalRecoverySendEvidence::Frozen);
    assert_eq!(identity.subject.as_deref(), Some(SUBJECT));
    assert_eq!(identity.fencing_version, i64::try_from(fence).expect("fence"));
    assert_eq!(identity.equipment_ids, Some(vec!["42".to_owned()]));

    let sent_at = Timestamp::now();
    let detail = |subject: &str| {
        sent_detail_match(
            &identity,
            &identity.world_id,
            &identity.recipient,
            subject,
            sent_at,
            sent_at - Duration::hours(1),
            true,
            0,
            0,
            &[],
        )
    };
    // 已领取的邮件没有剩余资产可比：只有冻结身份才能判精确；标题不同即身份不符。
    assert_eq!(detail(SUBJECT), SentDetailMatch::Exact);
    assert_eq!(detail("another subject"), SentDetailMatch::IdentityMismatch);

    let candidate = |subject: &str, mail_id: &str| ExternalRecoveryQuarantineMatch {
        delivery_id,
        fencing_version: identity.fencing_version,
        world_id: identity.world_id.clone(),
        external_mail_id: mail_id.to_owned(),
        sent_at,
        recipient: identity.recipient.clone(),
        subject: subject.to_owned(),
        expected_credits: identity.credits,
        expected_cod: identity.cod,
        expected_equipment_ids: identity.equipment_ids.clone(),
        collected: true,
        observed_at: sent_at,
    };
    let quarantine = |candidate: ExternalRecoveryQuarantineMatch| async move {
        store
            .quarantine_external_sent_matches(Uuid::new_v4(), "ops".to_owned(), vec![candidate])
            .await
            .expect("隔离批次")
            .remove(0)
    };
    // 反例：隔离事务内按同一语句重读冻结身份，标题不符的候选被跳过，投递不动。
    let before = shape(pool, delivery_id).await;
    let skipped = quarantine(candidate("another subject", "900301")).await;
    assert_eq!(skipped.status, "skipped", "{skipped:?}");
    assert_eq!(shape(pool, delivery_id).await, before);

    let outcome = quarantine(candidate(SUBJECT, "900302")).await;
    assert_eq!(outcome.status, "quarantined", "{outcome:?}");
    let row: (String, Option<String>, bool) = sqlx::query_as(
        "SELECT status, failure_code, sending_at IS NULL FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "隔离后的投递")
    .await;
    assert_eq!(
        row,
        ("manual_reconcile".to_owned(), Some("external_recovery_sent_match".to_owned()), true)
    );
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::ManualReconcile));

    assert_sent_sighted_refuses(seeded, delivery_id).await;
}

/// 三个会重新派发或改判未发的 Admin 动作（RetryFailed / ReconcileRetry / ReconcileFailed）预览与提交都被
/// SentSighted 拒绝，且不留任何写入：投递行、履约行、Admin 命令账本与审计逐项不变。
async fn assert_sent_sighted_refuses(seeded: &Seeded, delivery_id: Uuid) {
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let facts = || {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT jsonb_build_object(
                 'delivery', to_jsonb(delivery),
                 'commands', (SELECT count(*) FROM public.delivery_admin_commands AS command
                              WHERE command.delivery_id = delivery.id),
                 'audits', (SELECT count(*) FROM public.audit_records),
                 'fulfillment', (SELECT to_jsonb(fulfillment)
                                 FROM public.settlement_obligation_fulfillments AS fulfillment
                                 WHERE fulfillment.delivery_id = delivery.id))
             FROM public.deliveries AS delivery WHERE delivery.id = $1",
        )
        .bind(delivery_id)
        .one(pool, "投递事实")
    };
    let before = facts().await;
    let (detail, guard, _) = store.detail_with_guard(delivery_id).await.expect("处置详情");
    let fence = detail.delivery.fencing_version;
    for action in [
        DeliveryAdminAction::RetryFailed,
        DeliveryAdminAction::ReconcileRetry,
        DeliveryAdminAction::ReconcileFailed,
    ] {
        assert_eq!(
            guard.projected_blocker(action),
            Some(DeliveryAdminGuardBlocker::SentSighted),
            "{action:?} 的预览"
        );
        let failure_code = (action == DeliveryAdminAction::ReconcileFailed)
            .then(|| "verified_not_sent".to_owned());
        let command = DeliveryAdminCommand {
            command_id: Uuid::new_v4(),
            delivery_id,
            expected_fencing_version: fence,
            action,
            actor_id: "admin".to_owned(),
            request_id: None,
            request_hash: action.request_hash(
                delivery_id,
                fence,
                None,
                failure_code.as_deref(),
                "admin",
            ),
            external_reference: None,
            failure_code,
        };
        let error = DeliveryAdminPort::execute(store, command).await.expect_err("被守卫拒绝");
        assert!(
            matches!(error, ApplicationError::DeliveryAdmin(DeliveryAdminError::SentSighted)),
            "{action:?}: {error:?}"
        );
        assert_eq!(facts().await, before, "{action:?} 被拒后不留写入");
    }
}

/// 作废后停在 pending（迟到证据已把履约转 manual_reconcile，正是 Admin 对账重试守卫会放行的履约状态）：
/// 恢复身份仍是冻结预期，已领取的匹配邮件走隔离，对账重试继续被拒。
#[tokio::test]
async fn postgres_consignment_voided_pending_round_keeps_frozen_recovery_identity() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let leg = voided(&seeded).await;
    let delivery_id = leg.attempt.delivery_id;
    let late = seeded.service().record_evidence(sent(leg.attempt, "9001")).await;
    assert_eq!(
        late.expect_err("作废后证据冲突"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    assert_eq!(fulfillment(pool).await.0, "manual_reconcile");
    assert_eq!(shape(pool, delivery_id).await, ("pending".to_owned(), false, false, false));

    assert_collected_match_quarantines(&seeded, delivery_id, leg.attempt.fence).await;
    assert_eq!(fulfillment(pool).await.0, "manual_reconcile");
}

/// 作废后重新领取的 claimed（新 fence、尚未起写）：恢复身份仍取最新一次已作废起写的冻结预期，fence 是
/// 当前领取的 fence；已领取的匹配邮件走隔离，对账重试继续被拒。
#[tokio::test]
async fn postgres_consignment_voided_relet_round_keeps_frozen_recovery_identity() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let first = voided(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    make_due(pool).await;
    let second = lease(&seeded).await.expect("退避到期后可领取");
    assert!(second.attempt.fence > first.attempt.fence);
    assert_eq!(shape(pool, delivery_id).await, ("claimed".to_owned(), true, true, false));

    assert_collected_match_quarantines(&seeded, delivery_id, second.attempt.fence).await;
}

/// 把停在 pending 的轮投递按“找不到唯一匹配”未决阻塞（external_recovery_unresolved_send，不写隔离事实），
/// 断言阻塞后的行形态可读，返回带守卫的详情里的守卫与 fence。
async fn block_unresolved(
    seeded: &Seeded,
    delivery_id: Uuid,
    fence: u64,
) -> (DeliveryAdminGuardSnapshot, i64) {
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let outcomes = store
        .block_unresolved_send_deliveries(
            Uuid::new_v4(),
            "ops".to_owned(),
            vec![ExternalRecoveryUnresolvedBlock {
                delivery_id,
                fencing_version: i64::try_from(fence).expect("fence"),
                reason: EXTERNAL_RECOVERY_AMBIGUOUS_REASON.to_owned(),
                candidate_mail_ids: vec!["900401".to_owned(), "900402".to_owned()],
            }],
        )
        .await
        .expect("阻塞未决投递");
    assert_eq!(outcomes[0].status, "blocked", "{outcomes:?}");
    let row: (String, Option<String>, bool, i64) = sqlx::query_as(
        "SELECT status, failure_code, sending_at IS NULL,
                (SELECT count(*) FROM public.delivery_external_quarantines AS quarantine
                 WHERE quarantine.delivery_id = delivery.id)
         FROM public.deliveries AS delivery WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "未决阻塞后的投递")
    .await;
    assert_eq!(
        (row.0.as_str(), row.1.as_deref(), row.2, row.3),
        ("manual_reconcile", Some("external_recovery_unresolved_send"), true, 0)
    );
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::ManualReconcile));
    let (detail, guard, _) = store.detail_with_guard(delivery_id).await.expect("处置详情");
    (guard, detail.delivery.fencing_version)
}

/// 已作废尝试的迟到寄出证据把履约转人工（consignment_dispatch_sent_after_void）之后，轮投递又被未决阻塞：
/// 系统见过那次起写的寄出证据，重试、对账重试与判失败的预览和提交都按 SentSighted 拒绝，不留任何写入，
/// 履约上的标记不被清掉（不变量 4、6：外部结果未知只转人工，绝不由人工动作重新派发或判为未发）。
#[tokio::test]
async fn postgres_consignment_voided_round_with_late_evidence_refuses_admin_redispatch() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let leg = voided(&seeded).await;
    let delivery_id = leg.attempt.delivery_id;
    let late = seeded.service().record_evidence(sent(leg.attempt, "9001")).await;
    assert_eq!(
        late.expect_err("作废后证据冲突"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    let marked = fulfillment(pool).await;
    assert_eq!(
        (marked.0.as_str(), marked.3.as_deref()),
        ("manual_reconcile", Some("consignment_dispatch_sent_after_void"))
    );

    block_unresolved(&seeded, delivery_id, leg.attempt.fence).await;
    assert_sent_sighted_refuses(&seeded, delivery_id).await;
    assert_eq!(fulfillment(pool).await, marked, "履约与迟到证据标记不变");
    make_due(pool).await;
    assert!(lease(&seeded).await.is_none(), "被拒后仍不可领取");
}

/// 反例：迟到证据的标记只在停于人工核对的履约上生效，且不挡 Release。作废后重新领取（claimed），再由
/// 迟到证据转人工：Release 的预览不被拦；标记不在（履约只因作废上限转人工）的行见下一条用例。
#[tokio::test]
async fn postgres_consignment_voided_round_with_late_evidence_still_allows_release() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let first = voided(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    make_due(pool).await;
    lease(&seeded).await.expect("退避到期后可领取");
    let late = seeded.service().record_evidence(sent(first.attempt, "9001")).await;
    assert_eq!(
        late.expect_err("作废后证据冲突"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    assert_eq!(fulfillment(pool).await.3.as_deref(), Some("consignment_dispatch_sent_after_void"));
    assert_eq!(shape(pool, delivery_id).await, ("claimed".to_owned(), true, true, false));
    let (_, guard, _) = seeded.runtime.detail_with_guard(delivery_id).await.expect("处置详情");
    assert_ne!(
        guard.projected_blocker(DeliveryAdminAction::Release),
        Some(DeliveryAdminGuardBlocker::SentSighted)
    );
}

/// 履约先因累计第 5 次作废转人工，迟到寄出证据随后才到：证据只在命令账本留一条拒绝行，履约失败码仍是
/// 作废上限、标记写不上。系统同样见过寄出证据，未决阻塞后三个动作的预览与提交都按 SentSighted 拒绝且
/// 不留任何写入（不变量 4、6）；没有任何迟到证据的同形态见下一条反例。
#[tokio::test]
async fn postgres_consignment_voided_round_at_void_limit_with_late_evidence_refuses_admin_redispatch()
 {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let first = voided(&seeded).await;
    let mut leg = first;
    for _ in 1..VOID_ESCALATION_COUNT {
        make_due(pool).await;
        leg = lease(&seeded).await.expect("退避到期后可领取");
        let again = start(&seeded, leg).await;
        assert!(matches!(again, WriteStart::FirstCommitted { .. }), "{again:?}");
        void(&seeded, leg).await.expect("作废");
    }
    let delivery_id = leg.attempt.delivery_id;
    let late = seeded.service().record_evidence(sent(first.attempt, "9001")).await;
    assert_eq!(
        late.expect_err("作废后证据冲突"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    let escalated = fulfillment(pool).await;
    assert_eq!(
        (escalated.0.as_str(), escalated.3.as_deref()),
        ("manual_reconcile", Some("consignment_dispatch_void_limit")),
        "迟到证据不改写已转人工的履约"
    );

    block_unresolved(&seeded, delivery_id, leg.attempt.fence).await;
    assert_sent_sighted_refuses(&seeded, delivery_id).await;
    assert_eq!(fulfillment(pool).await, escalated, "履约不变");
    make_due(pool).await;
    assert!(lease(&seeded).await.is_none(), "被拒后仍不可领取");
}

/// 迟到证据到达时同一投递正以更高围栏 sending：只留账本拒绝行，履约仍 enqueued。新起写再被作废并重新
/// 领取后（claimed），守卫已凭账本认定“见过寄出证据”（重试类动作的预览为 SentSighted），Release 不受影响。
#[tokio::test]
async fn postgres_consignment_voided_round_with_ledger_only_late_evidence_still_allows_release() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let first = voided(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    make_due(pool).await;
    let second = lease(&seeded).await.expect("退避到期后可领取");
    let again = start(&seeded, second).await;
    assert!(matches!(again, WriteStart::FirstCommitted { .. }), "{again:?}");
    let late = seeded.service().record_evidence(sent(first.attempt, "9001")).await;
    assert_eq!(
        late.expect_err("作废后证据冲突"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    void(&seeded, second).await.expect("作废");
    make_due(pool).await;
    lease(&seeded).await.expect("退避到期后可领取");
    let state = fulfillment(pool).await;
    assert_eq!(state.0, "enqueued");
    assert_ne!(state.3.as_deref(), Some("consignment_dispatch_sent_after_void"), "履约上没有标记");
    assert_eq!(shape(pool, delivery_id).await, ("claimed".to_owned(), true, true, false));
    let (_, guard, _) = seeded.runtime.detail_with_guard(delivery_id).await.expect("处置详情");
    assert_eq!(
        guard.projected_blocker(DeliveryAdminAction::ReconcileRetry),
        Some(DeliveryAdminGuardBlocker::SentSighted)
    );
    assert_ne!(
        guard.projected_blocker(DeliveryAdminAction::Release),
        Some(DeliveryAdminGuardBlocker::SentSighted)
    );
}

/// 反例（原行为不变）：履约只因累计第 5 次作废转人工（consignment_dispatch_void_limit，没有迟到证据），
/// 轮投递被未决阻塞后，行上没有 sending_at：判失败因缺少发送围栏被拒且不留写入；对账重试的预览不被拦，
/// 与从未起写的投递被未决阻塞时同口径——它会重新派发，执行前须先人工核对 Sent。
#[tokio::test]
async fn postgres_consignment_voided_round_at_void_limit_blocked_unresolved_keeps_reconcile_retry()
{
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let mut leg = voided(&seeded).await;
    for _ in 1..VOID_ESCALATION_COUNT {
        make_due(pool).await;
        leg = lease(&seeded).await.expect("退避到期后可领取");
        let again = start(&seeded, leg).await;
        assert!(matches!(again, WriteStart::FirstCommitted { .. }), "{again:?}");
        void(&seeded, leg).await.expect("作废");
    }
    let delivery_id = leg.attempt.delivery_id;
    let escalated = fulfillment(pool).await;
    assert_eq!(
        (escalated.0.as_str(), escalated.3.as_deref()),
        ("manual_reconcile", Some("consignment_dispatch_void_limit"))
    );

    let (guard, fence) = block_unresolved(&seeded, delivery_id, leg.attempt.fence).await;
    assert_eq!(
        guard.projected_blocker(DeliveryAdminAction::ReconcileFailed),
        Some(DeliveryAdminGuardBlocker::MissingSendingFence)
    );
    assert_eq!(guard.projected_blocker(DeliveryAdminAction::ReconcileRetry), None);
    let before = shape(pool, delivery_id).await;
    let action = DeliveryAdminAction::ReconcileFailed;
    let command = DeliveryAdminCommand {
        command_id: Uuid::new_v4(),
        delivery_id,
        expected_fencing_version: fence,
        action,
        actor_id: "admin".to_owned(),
        request_id: None,
        request_hash: action.request_hash(
            delivery_id,
            fence,
            None,
            Some("verified_not_sent"),
            "admin",
        ),
        external_reference: None,
        failure_code: Some("verified_not_sent".to_owned()),
    };
    let error = DeliveryAdminPort::execute(store, command).await.expect_err("缺少发送围栏");
    assert!(
        matches!(error, ApplicationError::DeliveryAdmin(DeliveryAdminError::Stale)),
        "{error:?}"
    );
    assert_eq!(shape(pool, delivery_id).await, before, "判失败被拒后投递不动");
    assert_eq!(fulfillment(pool).await, escalated);
}

/// 反例（原行为不变）：作废后履约未转人工（仍 enqueued、在退避中），轮投递被未决阻塞：迟到证据的拦截
/// 不生效，对账重试照旧由履约状态门拒绝（履约不在 failed / manual_reconcile）。
#[tokio::test]
async fn postgres_consignment_voided_round_without_escalation_blocked_unresolved_is_not_sent_sighted()
 {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let leg = voided(&seeded).await;
    assert_eq!(fulfillment(pool).await.0, "enqueued");
    let (guard, _) = block_unresolved(&seeded, leg.attempt.delivery_id, leg.attempt.fence).await;
    assert_eq!(fulfillment(pool).await.0, "enqueued");
    assert_eq!(
        guard.projected_blocker(DeliveryAdminAction::ReconcileRetry),
        Some(DeliveryAdminGuardBlocker::SettlementFulfillmentState)
    );
}

/// 同一投递作废两次（起写、作废、退避到期重新领取、再起写、再作废）后有两条已作废尝试：恢复身份候选里
/// 该投递恰好出现一次，取的是冻结预期（只取其后没有更新寄售尝试的那一次起写）；出现多行时同一封 Sent 会
/// 对上多行而降为未决阻塞。已领取的精确匹配照旧走隔离，三个动作被 SentSighted 拒绝。
#[tokio::test]
async fn postgres_consignment_twice_voided_round_yields_single_frozen_recovery_identity() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let first = voided(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    make_due(pool).await;
    let second = lease(&seeded).await.expect("退避到期后可领取");
    assert!(second.attempt.fence > first.attempt.fence);
    let again = start(&seeded, second).await;
    assert!(matches!(again, WriteStart::FirstCommitted { .. }), "{again:?}");
    void(&seeded, second).await.expect("第二次作废");
    assert_eq!(shape(pool, delivery_id).await, ("pending".to_owned(), false, false, false));
    let voids: Vec<i64> = sqlx::query_scalar(
        "SELECT fence FROM public.consignment_dispatch_voids WHERE delivery_id = $1 ORDER BY fence",
    )
    .bind(delivery_id)
    .all(pool, "作废行")
    .await;
    assert_eq!(
        voids,
        [first.attempt.fence, second.attempt.fence]
            .map(|fence| i64::try_from(fence).expect("fence"))
    );

    let identities: Vec<_> = store
        .pending_claimed_send_expectations()
        .await
        .expect("读取恢复投递身份")
        .into_iter()
        .filter(|expectation| expectation.delivery_id == delivery_id)
        .collect();
    assert_eq!(identities.len(), 1, "{identities:?}");
    assert_eq!(identities[0].evidence, ExternalRecoverySendEvidence::Frozen);

    assert_collected_match_quarantines(&seeded, delivery_id, second.attempt.fence).await;
}

/// 反例：不属于寄售轮的通用投递即使留有旧的冻结尝试（Admin 重排后 sending_at 已清空），恢复身份仍按
/// payload 重建，旧尝试不关联到新的发送窗口。尝试行用 SQL 夹具写入。
#[tokio::test]
async fn postgres_external_recovery_identity_ignores_stale_attempt_of_generic_delivery() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let delivery_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count)
         VALUES ($1, $2, decode(repeat('11', 32), 'hex'), 'settlement', $3, 'SamplePlayer',
                 '{\"world\":\"main\",\"operation\":\"send\",\"template\":\"settlement_seller_payout\",\"credits\":300000,\"cod\":0}'::jsonb,
                 'pending', 1, 1)",
    )
    .bind(delivery_id)
    .bind(Uuid::new_v4())
    .bind(format!("generic:{delivery_id}"))
    .run(pool, "写入非寄售投递")
    .await;
    sqlx::query(
        "INSERT INTO public.delivery_send_attempts
            (delivery_id, fencing_version, command_id, request_digest, world_id, sending_at,
             expectation)
         SELECT id, 1, command_id, request_digest, 'main', created_at,
                jsonb_build_object(
                    'world_id', 'main', 'recipient', recipient, 'subject', 'Frozen subject',
                    'body_digest', (SELECT jsonb_agg(0) FROM generate_series(1, 32)),
                    'credits', 300000, 'cod', 0, 'equipment_ids', '[]'::jsonb,
                    'credential', 'null'::jsonb)
         FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .run(pool, "写入旧冻结尝试")
    .await;

    let identity = expectation_of(&seeded.runtime, delivery_id).await.expect("投递在候选里");
    assert_eq!(identity.evidence, ExternalRecoverySendEvidence::RestoredPayload);
    assert_eq!(identity.subject, None);
}
