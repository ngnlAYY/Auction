//! 释放的正向路径、幂等与并发：占用恢复、旧投递退役、换身份补寄重新过资金门，另一笔现金投递恢复放行。

use std::assert_matches;

use auction_application::core::ApplicationError;
use auction_application::delivery::{
    DeliveryAdminPort, DeliveryFenceOutcome, DeliverySendResult, DeliveryUnsentReleasePort,
    DeliveryWorkStore,
};
use auction_application::settlement::{
    FundingDeliveryOutcome, FundingError, FundingReconciliationReader,
};
use auction_time::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    AMOUNT, UID, allocation_state, authorize_cash, delivery_state, dispatch, failed_payout,
    not_started, pass_cash_gate, release_command, release_entries, seed_mail_session, seed_payout,
    seed_strict_account,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

/// 首笔货款确定未外写：释放前第二笔现金投递被整账户延期；释放后占用恢复、旧投递退役、履约以
/// 派发 2 重寄并经 Sent 收口为 spent，第二笔恢复放行。
#[tokio::test]
async fn postgres_unsent_release_restores_funds_and_redispatches() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let first = failed_payout(&store, &session, 1, not_started(), false).await;
    assert_eq!(delivery_state(pool, first.delivery).await.0, "failed");

    let second = seed_payout(pool, 2).await;
    let (second_delivery, _second_claim) = dispatch(&store, second.obligation).await;
    let (blocked_claim, _, gate) = pass_cash_gate(&store, &session, second_delivery).await;
    assert_matches!(gate, DeliveryFenceOutcome::Deferred, "未知占用期间另一笔现金投递被延期");

    let preview = store.preview_unsent_release(first.delivery).await.expect("释放预览");
    assert!(preview.eligible, "阻断项：{:?}", preview.blockers);
    assert_eq!(preview.expected_fencing_version, first.fencing);
    assert_eq!(preview.allocation_id, Some(first.payout.allocation));
    assert_eq!(preview.amount, Some(AMOUNT));
    assert_eq!(preview.next_dispatch_no, Some(2));
    assert_eq!(
        allocation_state(pool, first.payout.allocation).await.0,
        "unknown",
        "预览没有副作用"
    );

    let command = release_command(first.delivery, first.fencing);
    let result = store.release_unsent(command.clone()).await.expect("释放");
    assert!(!result.replayed);
    assert_eq!(result.obligation_id, first.payout.obligation);
    assert_eq!(result.allocation_id, first.payout.allocation);
    assert_eq!(result.amount, AMOUNT);
    assert_eq!(result.released_dispatch_no, 2);
    assert_eq!(result.retired_fencing_version, first.fencing + 1);

    assert_eq!(
        allocation_state(pool, first.payout.allocation).await,
        ("available".to_owned(), None),
        "占用恢复为可用并清空投递指针"
    );
    assert_eq!(release_entries(pool, first.payout.allocation).await, 1);
    let retired: (String, Option<String>, i64, Value) = sqlx::query_as(
        "SELECT status, failure_code, fencing_version, result_metadata
         FROM public.deliveries WHERE id = $1",
    )
    .bind(first.delivery)
    .one(pool, "读取旧投递")
    .await;
    assert_eq!(retired.0, "failed");
    assert_eq!(retired.1.as_deref(), Some("funding_released_unsent"));
    assert_eq!(retired.2, first.fencing + 1);
    assert_eq!(retired.3["resolution"], "operator_released_unsent");
    assert_eq!(retired.3["write_started"], false, "原失败事实保留");
    let binding: Uuid = sqlx::query_scalar(
        "SELECT allocation_id FROM public.settlement_funding_delivery_bindings
         WHERE delivery_id = $1",
    )
    .bind(first.delivery)
    .one(pool, "读取历史绑定")
    .await;
    assert_eq!(binding, first.payout.allocation, "历史绑定保留");
    let fulfillment: (String, i32, Option<Uuid>) = sqlx::query_as(
        "SELECT execution_state, dispatch_no, delivery_id
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(first.payout.obligation)
    .one(pool, "读取履约")
    .await;
    assert_eq!(fulfillment, ("pending".to_owned(), 2, None));
    let disposition: (String, Option<String>, i64, bool, String) = sqlx::query_as(
        "SELECT kind, reason_code, fencing_version, resolves_alert, actor_source
         FROM public.delivery_dispositions WHERE delivery_id = $1",
    )
    .bind(first.delivery)
    .one(pool, "读取处置事实")
    .await;
    assert_eq!(disposition.0, "operator_acknowledged");
    assert_eq!(disposition.1.as_deref(), Some("funding_released_unsent"));
    assert_eq!(disposition.2, first.fencing + 1);
    assert!(disposition.3, "处置事实解除旧失败的待处理状态");
    let audit: (String, String) =
        sqlx::query_as("SELECT action, entity_id FROM public.audit_records WHERE id = $1")
            .bind(command.command_id)
            .one(pool, "读取审计")
            .await;
    assert_eq!(audit, ("delivery.funding_released_unsent".to_owned(), first.delivery.to_string()));
    let detail = DeliveryAdminPort::detail(&store, first.delivery).await;
    assert!(detail.is_ok(), "退役投递的 Admin 详情仍可读取：{:?}", detail.err());
    let after = store.preview_unsent_release(first.delivery).await.expect("释放后预览");
    assert!(!after.eligible, "已释放的投递不可再次释放");
    let funding = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    let retired_id = first.delivery.to_string();
    assert!(
        !funding.blockers.iter().any(|blocker| blocker.contains(&retired_id)),
        "已释放的投递不再阻断资金预览：{:?}",
        funding.blockers
    );

    // 换身份补寄：派发 2 的历史行由释放事实授权，新投递重新过资金门并以 Sent 证明收口。
    let (resend, _resend_claim) = dispatch(&store, first.payout.obligation).await;
    assert_ne!(resend, first.delivery);
    let dispatch_row: (Uuid, Option<Uuid>, Option<Uuid>) = sqlx::query_as(
        "SELECT delivery_id, authorized_by, authorized_by_release
         FROM public.settlement_fulfillment_dispatches
         WHERE obligation_id = $1 AND dispatch_no = 2",
    )
    .bind(first.payout.obligation)
    .one(pool, "读取补寄派发")
    .await;
    assert_eq!(dispatch_row, (resend, None, Some(command.command_id)));
    let (claim, expectation, gate) = pass_cash_gate(&store, &session, resend).await;
    assert_matches!(gate, DeliveryFenceOutcome::Sending, "补寄重新预留同一分配并进入 sending");
    assert_eq!(
        allocation_state(pool, first.payout.allocation).await,
        ("in_flight".to_owned(), Some(resend))
    );
    let sent = DeliverySendResult {
        external_reference: "mooglemail:main:send:781002".to_owned(),
        result_metadata: json!({
            "operation": "send",
            "template": claim.payload["template"],
            "external_reference_proven": true,
            "sent_verified": true,
            "proof": "sent_exact_payload_v1",
            "send_expectation": serde_json::to_value(expectation.as_ref()).expect("冻结身份"),
            "sending_fencing_version": claim.fencing_version,
        }),
    };
    store.succeed(claim, sent, Timestamp::now()).await.expect("补寄 Sent 证明收口");
    assert_eq!(
        allocation_state(pool, first.payout.allocation).await,
        ("spent".to_owned(), Some(resend))
    );

    let (_, gate) = authorize_cash(&store, &session, &blocked_claim).await;
    assert_matches!(gate, DeliveryFenceOutcome::Sending, "占用收口后第二笔现金投递恢复放行");
}

/// 同命令同参重放原结果且不重复记账；同命令异参拒绝。
#[tokio::test]
async fn postgres_unsent_release_replays_same_command_and_rejects_changed_request() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let failed = failed_payout(&store, &session, 1, not_started(), false).await;
    let command = release_command(failed.delivery, failed.fencing);
    let first = store.release_unsent(command.clone()).await.expect("首次释放");
    let replay = store.release_unsent(command.clone()).await.expect("同参重放");
    assert!(replay.replayed);
    assert_eq!(
        (replay.released_dispatch_no, replay.retired_fencing_version, replay.allocation_id),
        (first.released_dispatch_no, first.retired_fencing_version, first.allocation_id)
    );
    assert_eq!(release_entries(pool, failed.payout.allocation).await, 1, "重放不重复追加分录");
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM public.settlement_unsent_releases")
        .one(pool, "读取释放事实")
        .await;
    assert_eq!(facts, 1);

    let mut changed = command;
    changed.reason = "a different reason".to_owned();
    assert_matches!(
        store.release_unsent(changed).await,
        Err(ApplicationError::FulfillmentDependencyMismatch),
        "同命令异参拒绝"
    );
    assert_eq!(release_entries(pool, failed.payout.allocation).await, 1);
}

/// 两条不同命令并发释放同一投递：恰一条成功；旧投递的迟到回调不能再改动资金。
#[tokio::test]
async fn postgres_unsent_release_concurrent_commands_release_once() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let failed = failed_payout(&store, &session, 1, not_started(), false).await;
    let (left, right) = tokio::join!(
        store.release_unsent(release_command(failed.delivery, failed.fencing)),
        store.release_unsent(release_command(failed.delivery, failed.fencing)),
    );
    assert_eq!(
        usize::from(left.is_ok()) + usize::from(right.is_ok()),
        1,
        "恰一条释放成功：{left:?} / {right:?}"
    );
    assert_eq!(release_entries(pool, failed.payout.allocation).await, 1);
    assert_eq!(
        allocation_state(pool, failed.payout.allocation).await,
        ("available".to_owned(), None)
    );

    // 旧 claim 的迟到 Sent 回调带完整的 Sent 证明形状，走到数据库事务：投递已退役（fence 已提升、
    // 无租约），不能把已释放的占用记为支出。
    let late = DeliverySendResult {
        external_reference: "mooglemail:main:send:781003".to_owned(),
        result_metadata: json!({
            "operation": "send",
            "template": failed.claim.payload["template"],
            "external_reference_proven": true,
            "sent_verified": true,
            "proof": "sent_exact_payload_v1",
            "send_expectation": serde_json::to_value(failed.expectation.as_ref())
                .expect("冻结身份"),
            "sending_fencing_version": failed.claim.fencing_version,
        }),
    };
    assert!(
        store.succeed(failed.claim.clone(), late, Timestamp::now()).await.is_err(),
        "退役投递的迟到成功回调被拒绝"
    );
    assert_eq!(
        allocation_state(pool, failed.payout.allocation).await,
        ("available".to_owned(), None),
        "迟到回调不改变已释放的占用"
    );
    assert_eq!(delivery_state(pool, failed.delivery).await.0, "failed");
}

/// 旧投递的迟到资金回写（Sent、Unknown）由资金 owner 以冲突拒绝：释放后分配指针已清空，补寄重新
/// 预留同一分配后指针指向新投递，两种时点都不能改动新一轮的占用（不变量 6）。
#[tokio::test]
async fn postgres_unsent_release_late_funding_callbacks_of_retired_delivery_conflict() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let failed = failed_payout(&store, &session, 1, not_started(), false).await;
    store.release_unsent(release_command(failed.delivery, failed.fencing)).await.expect("释放");

    for outcome in [FundingDeliveryOutcome::Sent, FundingDeliveryOutcome::Unknown] {
        assert_matches!(
            store.test_finish_funded_delivery(UID, failed.delivery, outcome).await,
            Err(FundingError::Conflict),
            "释放后旧投递的迟到 {outcome:?} 回写"
        );
    }
    assert_eq!(
        allocation_state(pool, failed.payout.allocation).await,
        ("available".to_owned(), None),
        "迟到回写不改变已释放的占用"
    );

    let (resend, _resend_claim) = dispatch(&store, failed.payout.obligation).await;
    let (_, _, gate) = pass_cash_gate(&store, &session, resend).await;
    assert_matches!(gate, DeliveryFenceOutcome::Sending, "补寄重新预留同一分配");
    for outcome in [FundingDeliveryOutcome::Sent, FundingDeliveryOutcome::Unknown] {
        assert_matches!(
            store.test_finish_funded_delivery(UID, failed.delivery, outcome).await,
            Err(FundingError::Conflict),
            "补寄在途时旧投递的迟到 {outcome:?} 回写"
        );
    }
    assert_eq!(
        allocation_state(pool, failed.payout.allocation).await,
        ("in_flight".to_owned(), Some(resend)),
        "分配仍是新投递的在途占用"
    );
    assert_eq!(release_entries(pool, failed.payout.allocation).await, 1);
}
