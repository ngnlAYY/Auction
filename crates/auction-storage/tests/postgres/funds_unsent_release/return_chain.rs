//! 退件案件授权的补寄被释放后的收口：案件沿释放链以链尾派发的可信 Sent 证明结束；链尾未得证、
//! 结果未知或得证的派发不在本案链上时保持待补寄。
//!
//! “某一派发被退回、领回、案件授权下一派发”的持久事实（退件邮件、证据、resend_pending 案件、占用
//! 返还、履约换号）由维护账号用 SQL 补上；各次派发的历史行、现金门、失败终态、释放、Sent 收口与
//! 案件收口全部走生产端口（运行账号）。

use std::assert_matches;

use auction_application::delivery::{
    DeliveryFenceOutcome, DeliverySendResult, DeliveryTransportError, DeliveryUnsentReleasePort,
    DeliveryWorkStore, UnsentReleaseResult,
};
use auction_application::settlement::{
    SettlementFulfillmentStore, SettlementReturnAdminPort, SettlementReturnWorkStore,
};
use auction_domain::SettlementReturnCaseStatus;
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    FailedPayout, MailSession, Payout, allocation_state, dispatch, fail_current_dispatch,
    failed_payout, not_started, pass_cash_gate, release_command, seed_mail_session,
    seed_strict_account,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 把一条已失败的派发记为“被退回并领回”，由新案件授权下一派发编号；返回案件 ID。
async fn open_resend_case(
    owner: &PgPool,
    returned: &FailedPayout,
    returned_dispatch_no: i32,
    external_mail_id: &str,
) -> Uuid {
    let return_mail_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest,
             received_at, status, decision_code, processed_at, created_at)
         VALUES ($1, 'main:bot', $2, 'main', 'delivery', sha256($2::bytea),
                 now(), 'accepted', 'settlement_recovery_returned', now(), now())",
    )
    .bind(return_mail_id)
    .bind(external_mail_id)
    .run(owner, "写入退件邮件")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_return_evidence
            (return_mail_id, match_state, reason_code, obligation_id, delivery_id,
             previous_execution_state, recorded_at)
         VALUES ($1, 'fulfillment_terminal', 'returned_assets_match', $2, $3, 'failed', now())",
    )
    .bind(return_mail_id)
    .bind(returned.payout.obligation)
    .bind(returned.delivery)
    .run(owner, "写入退件证据")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_return_cases
            (return_mail_id, world_id, obligation_id, delivery_id, dispatch_no, status,
             reason_code, plan, resend_limit, resend_dispatch_no, created_at, updated_at)
         VALUES ($1, 'main', $2, $3, $4, 'resend_pending', 'returned_assets_match', 'resend',
                 3, $4 + 1, now(), now())",
    )
    .bind(return_mail_id)
    .bind(returned.payout.obligation)
    .bind(returned.delivery)
    .bind(returned_dispatch_no)
    .run(owner, "写入授权补寄的退件案件")
    .await;
    sqlx::query(
        "UPDATE public.settlement_funding_allocations
         SET state = 'available', delivery_id = NULL, state_version = state_version + 1
         WHERE id = $1",
    )
    .bind(returned.payout.allocation)
    .run(owner, "占用随退件返还")
    .await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'pending', dispatch_no = $2 + 1, delivery_id = NULL,
             prepare_command_id = NULL, prepare_request_digest = NULL,
             activate_command_id = NULL, activate_request_digest = NULL,
             last_error_code = NULL, completed_at = NULL, claim_token = NULL,
             claimed_at = NULL, claim_expires_at = NULL, next_attempt_at = NULL,
             retry_count = 0, state_version = state_version + 1
         WHERE obligation_id = $1",
    )
    .bind(returned.payout.obligation)
    .bind(returned_dispatch_no)
    .run(owner, "履约换到案件授权的派发")
    .await;
    return_mail_id
}

/// 首寄失败并被退回，案件授权派发 2；派发 2 经生产端口过现金门后以未外写确定失败。
async fn failed_return_resend(
    owner: &PgPool,
    store: &DatabaseStore,
    session: &MailSession,
    sequence: i64,
    external_mail_id: &str,
) -> (Uuid, FailedPayout) {
    let first = failed_payout(store, session, sequence, not_started(), false).await;
    let case = open_resend_case(owner, &first, 1, external_mail_id).await;
    let second = fail_current_dispatch(store, session, first.payout, not_started(), false).await;
    (case, second)
}

fn same_payout(failed: &FailedPayout) -> Payout {
    Payout { obligation: failed.payout.obligation, allocation: failed.payout.allocation }
}

async fn release(store: &DatabaseStore, failed: &FailedPayout) -> UnsentReleaseResult {
    let preview = store.preview_unsent_release(failed.delivery).await.expect("释放预览");
    assert!(preview.eligible, "阻断项：{:?}", preview.blockers);
    store.release_unsent(release_command(failed.delivery, failed.fencing)).await.expect("释放")
}

/// 当前派发经生产端口寄出并以完整的 Sent 证明收口；返回新投递。
async fn send_proven(
    store: &DatabaseStore,
    session: &MailSession,
    obligation: Uuid,
    external_mail_id: &str,
) -> Uuid {
    let (delivery, _fulfillment_claim) = dispatch(store, obligation).await;
    let (claim, expectation, gate) = pass_cash_gate(store, session, delivery).await;
    assert_matches!(gate, DeliveryFenceOutcome::Sending, "补寄重新预留资金并进入 sending");
    let sent = DeliverySendResult {
        external_reference: format!("mooglemail:main:send:{external_mail_id}"),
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
    delivery
}

async fn case_state(pool: &PgPool, case: Uuid) -> (String, i64, bool) {
    sqlx::query_as(
        "SELECT status, case_version, closed_at IS NOT NULL
         FROM public.settlement_return_cases WHERE return_mail_id = $1",
    )
    .bind(case)
    .one(pool, "读取案件")
    .await
}

async fn resent_events(pool: &PgPool, case: Uuid) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT details FROM public.settlement_return_events
         WHERE return_mail_id = $1 AND event_kind = 'resent' ORDER BY case_version",
    )
    .bind(case)
    .all(pool, "读取收口事件")
    .await
}

async fn complete(store: &DatabaseStore) -> Option<(Uuid, SettlementReturnCaseStatus)> {
    store
        .complete_due_return_resend(Timestamp::now())
        .await
        .expect("补寄收口")
        .map(|progress| (progress.return_mail_id, progress.status))
}

/// 退件案件授权的派发 2 确未外写而失败：释放不再被阻断；派发 3 由释放事实授权，寄出并得证后原案件
/// 转 resent、占用收口为 spent、待办不再计该案；重放不重复收口，已得证的派发不能再被释放。
#[tokio::test]
async fn postgres_unsent_release_of_return_resend_closes_case_on_successor_proof() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let (case, second) =
        failed_return_resend(owner.postgres_pool(), &store, &session, 1, "781006").await;
    let obligation = second.payout.obligation;
    let authorized_by: Option<Uuid> = sqlx::query_scalar(
        "SELECT authorized_by FROM public.settlement_fulfillment_dispatches
         WHERE obligation_id = $1 AND dispatch_no = 2 AND delivery_id = $2",
    )
    .bind(obligation)
    .bind(second.delivery)
    .one(pool, "读取补寄派发")
    .await;
    assert_eq!(authorized_by, Some(case), "派发 2 由退件案件授权");
    assert_eq!(complete(&store).await, None, "派发 2 确定失败，没有证明");

    let released = release(&store, &second).await;
    assert_eq!(released.released_dispatch_no, 3);
    assert_eq!(
        allocation_state(pool, second.payout.allocation).await,
        ("available".to_owned(), None),
        "占用恢复为可用"
    );
    assert_eq!(complete(&store).await, None, "链尾派发尚未准备");
    assert_eq!(case_state(pool, case).await, ("resend_pending".to_owned(), 1, false));
    assert_eq!(store.open_settlement_return_count().await.expect("待办计数"), 1);

    let third = send_proven(&store, &session, obligation, "781007").await;
    let dispatch_row: (Option<Uuid>, Option<Uuid>) = sqlx::query_as(
        "SELECT authorized_by, authorized_by_release
         FROM public.settlement_fulfillment_dispatches
         WHERE obligation_id = $1 AND dispatch_no = 3 AND delivery_id = $2",
    )
    .bind(obligation)
    .bind(third)
    .one(pool, "读取链尾派发")
    .await;
    assert_eq!(dispatch_row, (None, Some(released.command_id)), "派发 3 由释放事实授权");
    assert_eq!(
        allocation_state(pool, second.payout.allocation).await,
        ("spent".to_owned(), Some(third)),
        "占用以链尾派发收口为支出"
    );

    assert_eq!(complete(&store).await, Some((case, SettlementReturnCaseStatus::Resent)));
    assert_eq!(case_state(pool, case).await, ("resent".to_owned(), 2, true));
    assert_eq!(
        resent_events(pool, case).await,
        [json!({"dispatch_no": 3, "delivery_id": third})],
        "事件记录实际得证的派发"
    );
    assert_eq!(store.open_settlement_return_count().await.expect("待办计数"), 0);
    let detail = store.settlement_return_detail(case).await.expect("案件详情仍可读取");
    assert_eq!(detail.resend_dispatch_no, Some(2), "案件授权的编号不改写");
    assert_eq!(
        detail
            .dispatches
            .iter()
            .map(|dispatch| (dispatch.dispatch_no, dispatch.authorized_by))
            .collect::<Vec<_>>(),
        [(1, None), (2, Some(case)), (3, None)]
    );

    // 重放：案件已结案，不再产生事件或推进版本。
    assert_eq!(complete(&store).await, None);
    assert_eq!(case_state(pool, case).await, ("resent".to_owned(), 2, true));
    assert_eq!(resent_events(pool, case).await.len(), 1);
    // 已得证的链尾不满足释放准入，案件结束后链不会再变长。
    let after = store.preview_unsent_release(third).await.expect("释放预览");
    assert!(!after.eligible, "已寄出的派发不能释放");
    assert!(
        after.blockers.iter().any(|blocker| blocker == "requires_system_unsent_proof"),
        "阻断项：{:?}",
        after.blockers
    );
}

/// 连续两次释放：派发 2、3 都确未外写而失败，链尾派发 4 得证后原案件转 resent。
#[tokio::test]
async fn postgres_unsent_release_chain_of_two_closes_case_on_tail_proof() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let (case, second) =
        failed_return_resend(owner.postgres_pool(), &store, &session, 1, "781016").await;
    let obligation = second.payout.obligation;
    assert_eq!(release(&store, &second).await.released_dispatch_no, 3);
    let third =
        fail_current_dispatch(&store, &session, same_payout(&second), not_started(), false).await;
    assert_eq!(complete(&store).await, None, "派发 3 确定失败，没有证明");
    assert_eq!(release(&store, &third).await.released_dispatch_no, 4);
    assert_eq!(complete(&store).await, None, "链尾派发 4 尚未准备");

    let fourth = send_proven(&store, &session, obligation, "781017").await;
    assert_eq!(complete(&store).await, Some((case, SettlementReturnCaseStatus::Resent)));
    assert_eq!(resent_events(pool, case).await, [json!({"dispatch_no": 4, "delivery_id": fourth})]);
    assert_eq!(
        allocation_state(pool, second.payout.allocation).await,
        ("spent".to_owned(), Some(fourth))
    );
    assert_eq!(complete(&store).await, None);
}

/// 释放后链尾在途时案件保持待补寄；链尾结果未知时同样保持，且结果未知的派发不能再释放。
#[tokio::test]
async fn postgres_unsent_release_chain_with_unproven_tail_keeps_case_pending() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let (case, second) =
        failed_return_resend(owner.postgres_pool(), &store, &session, 1, "781026").await;
    release(&store, &second).await;

    let (third, fulfillment_claim) = dispatch(&store, second.payout.obligation).await;
    let (claim, _, gate) = pass_cash_gate(&store, &session, third).await;
    assert_matches!(gate, DeliveryFenceOutcome::Sending);
    assert_eq!(complete(&store).await, None, "链尾在途，没有证明");
    assert_eq!(case_state(pool, case).await.0, "resend_pending");

    DeliveryWorkStore::fail(
        &store,
        claim,
        DeliveryTransportError {
            failure_code: "transport_timeout".to_owned(),
            safe_detail: "response lost after the write started".to_owned(),
            outcome_unknown: true,
            external_reference: None,
            result_metadata: json!({"operation": "send", "write_started": true}),
        },
        Timestamp::now(),
    )
    .await
    .expect("结果未知写入");
    SettlementFulfillmentStore::manual_reconcile(
        &store,
        fulfillment_claim,
        "fulfillment_outcome_unknown".to_owned(),
    )
    .await
    .expect("履约转人工核对");
    assert_eq!(
        allocation_state(pool, second.payout.allocation).await,
        ("unknown".to_owned(), Some(third))
    );
    assert_eq!(complete(&store).await, None, "链尾结果未知，不能收口");
    assert_eq!(case_state(pool, case).await, ("resend_pending".to_owned(), 1, false));
    assert!(resent_events(pool, case).await.is_empty());
    let preview = store.preview_unsent_release(third).await.expect("释放预览");
    assert_eq!(preview.blockers, ["requires_system_unsent_proof"], "结果未知的链尾不能释放");
}

/// 反例：得证的派发不在本案的释放链上时不能收口本案。同一义务上，案件 A 授权的派发 2 没有被
/// 释放，之后的派发 3 由案件 C 授权并经释放换到派发 4 得证——只有 C 结束；另一义务上案件 D 的链尾
/// 尚未寄出，也不因别的义务得证而结束。
#[tokio::test]
async fn postgres_unsent_release_chain_proof_closes_only_its_own_case() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    // 另一义务：案件 D 授权的派发 2 已释放，链尾派发 3 尚未准备。
    let (case_d, other) =
        failed_return_resend(owner.postgres_pool(), &store, &session, 2, "781036").await;
    release(&store, &other).await;

    let (case_a, second) =
        failed_return_resend(owner.postgres_pool(), &store, &session, 1, "781037").await;
    let obligation = second.payout.obligation;
    // 派发 2 未经释放即被另一案件 C 绑定并授权派发 3：派发 3 及其后继不在 A 的链上。
    let case_c = open_resend_case(owner.postgres_pool(), &second, 2, "781038").await;
    let third =
        fail_current_dispatch(&store, &session, same_payout(&second), not_started(), false).await;
    let authorized_by: Option<Uuid> = sqlx::query_scalar(
        "SELECT authorized_by FROM public.settlement_fulfillment_dispatches
         WHERE obligation_id = $1 AND dispatch_no = 3",
    )
    .bind(obligation)
    .one(pool, "读取派发 3")
    .await;
    assert_eq!(authorized_by, Some(case_c));
    assert_eq!(release(&store, &third).await.released_dispatch_no, 4);
    let fourth = send_proven(&store, &session, obligation, "781039").await;

    assert_eq!(complete(&store).await, Some((case_c, SettlementReturnCaseStatus::Resent)));
    assert_eq!(
        resent_events(pool, case_c).await,
        [json!({"dispatch_no": 4, "delivery_id": fourth})]
    );
    assert_eq!(complete(&store).await, None, "同一义务与别的义务上的其他案件都不收口");
    assert_eq!(case_state(pool, case_a).await, ("resend_pending".to_owned(), 1, false));
    assert_eq!(case_state(pool, case_d).await, ("resend_pending".to_owned(), 1, false));
    assert!(resent_events(pool, case_a).await.is_empty());
    assert!(resent_events(pool, case_d).await.is_empty());
}

/// 两条路径并发收口同一案件：恰一次成功，只追加一条事件。
#[tokio::test]
async fn postgres_unsent_release_chain_concurrent_completion_closes_once() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let (case, second) =
        failed_return_resend(owner.postgres_pool(), &store, &session, 1, "781046").await;
    release(&store, &second).await;
    send_proven(&store, &session, second.payout.obligation, "781047").await;

    let (left, right) = tokio::join!(
        store.complete_due_return_resend(Timestamp::now()),
        store.complete_due_return_resend(Timestamp::now()),
    );
    let closed = [left.expect("并发收口"), right.expect("并发收口")];
    assert_eq!(closed.iter().flatten().count(), 1, "恰一次收口：{closed:?}");
    assert_eq!(case_state(pool, case).await, ("resent".to_owned(), 2, true));
    assert_eq!(resent_events(pool, case).await.len(), 1);
    assert_eq!(complete(&store).await, None);
}
