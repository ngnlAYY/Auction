//! 释放准入的反例：每类不满足的事实各自给出阻断码，执行被拒绝且资金、投递都不变。

use std::assert_matches;

use auction_application::core::ApplicationError;
use auction_application::delivery::DeliveryUnsentReleasePort;
use auction_storage::DatabaseStore;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    FailedPayout, allocation_state, delivery_state, fail_current_dispatch, failed_payout,
    not_started, release_command, release_entries, seed_mail_session, seed_strict_account,
};
use crate::consignment::contracts::fixture::OBLIGATION_2;
use crate::consignment::ledger136::fixture::seed_purchased;
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 预览恰好给出指定阻断码，执行被拒绝，占用仍是指向原投递的原状态。
async fn assert_blocked(
    store: &DatabaseStore,
    failed: &FailedPayout,
    blockers: &[&str],
    allocation_state_name: &str,
) {
    let pool = store.postgres_pool();
    let (status, fencing) = delivery_state(pool, failed.delivery).await;
    let preview = store.preview_unsent_release(failed.delivery).await.expect("释放预览");
    assert!(!preview.eligible);
    assert_eq!(preview.blockers, blockers, "阻断码");
    assert_matches!(
        store.release_unsent(release_command(failed.delivery, fencing)).await,
        Err(ApplicationError::FulfillmentDependencyMismatch),
        "不满足准入的释放被拒绝"
    );
    assert_eq!(delivery_state(pool, failed.delivery).await, (status, fencing), "投递不变");
    assert_eq!(
        allocation_state(pool, failed.payout.allocation).await,
        (allocation_state_name.to_owned(), Some(failed.delivery)),
        "占用不变"
    );
    assert_eq!(release_entries(pool, failed.payout.allocation).await, 0);
}

/// 按给定失败形态造一笔货款，再由维护账号追加一处不满足准入的事实。
async fn blocked_case(
    result_metadata: Value,
    outcome_unknown: bool,
    tamper: &[&'static str],
) -> (TestDatabase, DatabaseStore, FailedPayout) {
    let (database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let failed = failed_payout(&store, &session, 1, result_metadata, outcome_unknown).await;
    for statement in tamper {
        sqlx::query(*statement)
            .bind(failed.delivery)
            .run(owner.postgres_pool(), "追加不满足准入的事实")
            .await;
    }
    (database, store, failed)
}

/// 结果未知转人工核对的投递没有系统未外写证明。
#[tokio::test]
async fn postgres_unsent_release_rejects_unknown_outcome_delivery() {
    let (_database, store, failed) = blocked_case(not_started(), true, &[]).await;
    assert_eq!(delivery_state(store.postgres_pool(), failed.delivery).await.0, "manual_reconcile");
    assert_blocked(&store, &failed, &["requires_system_unsent_proof"], "unknown").await;
}

/// 缺少 write_started 键按“可能已寄出”处理。
#[tokio::test]
async fn postgres_unsent_release_rejects_missing_write_started_key() {
    let (_database, store, failed) = blocked_case(json!({"operation": "send"}), false, &[]).await;
    assert_blocked(&store, &failed, &["requires_system_unsent_proof"], "unknown").await;
}

/// write_started 为真的确定失败同样不在范围内。
#[tokio::test]
async fn postgres_unsent_release_rejects_started_write() {
    let (_database, store, failed) =
        blocked_case(json!({"operation": "send", "write_started": true}), false, &[]).await;
    assert_blocked(&store, &failed, &["requires_system_unsent_proof"], "unknown").await;
}

/// 已有 Sent 观察的投递可能已寄出。
#[tokio::test]
async fn postgres_unsent_release_rejects_sent_observation() {
    let (_database, store, failed) = blocked_case(
        not_started(),
        false,
        &[r#"UPDATE public.deliveries
               SET result_metadata = result_metadata
                   || '{"mailbox_sweep": {"mid": "781004", "kind": "sent_match"}}'::jsonb
               WHERE id = $1"#],
    )
    .await;
    assert_blocked(&store, &failed, &["sent_evidence_present"], "unknown").await;
}

/// 带退信编号的投递走退件案件，不走释放。
#[tokio::test]
async fn postgres_unsent_release_rejects_returned_mail_reference() {
    let (_database, store, failed) = blocked_case(
        not_started(),
        false,
        &[r#"UPDATE public.deliveries
               SET result_metadata = result_metadata || '{"returned_mail_id": "781005"}'::jsonb
               WHERE id = $1"#],
    )
    .await;
    assert_blocked(&store, &failed, &["remote_reference_present"], "unknown").await;
}

/// 分配不是 unknown 占用（已记支出）时不释放。
#[tokio::test]
async fn postgres_unsent_release_rejects_spent_allocation() {
    let (_database, store, failed) = blocked_case(
        not_started(),
        false,
        &["UPDATE public.settlement_funding_allocations SET state = 'spent'
             WHERE delivery_id = $1"],
    )
    .await;
    assert_blocked(&store, &failed, &["requires_exact_unknown_reservation"], "spent").await;
}

/// 付款载体不在本命令范围内。维护账号把行改成生产写入的载体形状：义务 winner_payment_carrier_cod
/// （isekai、carrier_credit=1）、main 世界 1C 加 COD 的 settlement_payment_carrier 载荷、carrier 用途的
/// 1C 分配；义务种类与 COD 判定都在数据库路径上生效。
#[tokio::test]
async fn postgres_unsent_release_rejects_payment_carrier_delivery() {
    let (_database, store, failed) = blocked_case(
        not_started(),
        false,
        &[
            r#"UPDATE public.deliveries
               SET payload = payload
                   || '{"template": "settlement_payment_carrier", "credits": 1, "cod": 101}'::jsonb
               WHERE id = $1"#,
            "UPDATE public.settlement_funding_allocations SET purpose = 'carrier', amount = 1
             WHERE delivery_id = $1",
            "UPDATE public.settlement_obligations AS o
             SET obligation_kind = 'winner_payment_carrier_cod', world_id = 'isekai',
                 carrier_credit = 1, amount = 100, recipient_game_identity = NULL,
                 recipient_user_id = (SELECT p.recipient_user_id
                                      FROM public.settlement_obligations AS p
                                      WHERE p.id = o.prerequisite_obligation_id),
                 prerequisite_obligation_id = NULL
             WHERE o.id = (SELECT d.origin_id::uuid FROM public.deliveries AS d WHERE d.id = $1)",
        ],
    )
    .await;
    let shape: (String, i64, i64) = sqlx::query_as(
        "SELECT o.obligation_kind, (d.payload ->> 'credits')::bigint, (d.payload ->> 'cod')::bigint
         FROM public.deliveries AS d
         JOIN public.settlement_obligations AS o ON o.id::text = d.origin_id
         WHERE d.id = $1",
    )
    .bind(failed.delivery)
    .one(store.postgres_pool(), "读取载体形状")
    .await;
    assert_eq!(shape, ("winner_payment_carrier_cod".to_owned(), 1, 101));
    assert_blocked(
        &store,
        &failed,
        &["unsupported_delivery_scope", "requires_exact_unknown_reservation"],
        "unknown",
    )
    .await;
}

/// 退件案件授权的补寄不在范围内：案件只凭它授权的那条派发的 Sent 证明收口，释放会让案件永久停在
/// resend_pending。首寄按生产端口走到确定失败后，由维护账号补上“首寄被退回、领回、案件授权派发 2”
/// 的持久事实（退件证据、resend_pending 案件、占用返还、履约换号）；派发 2 的历史行、现金门与未外写
/// 失败全部走生产端口。
#[tokio::test]
async fn postgres_unsent_release_rejects_return_authorized_resend() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let first = failed_payout(&store, &session, 1, not_started(), false).await;
    let return_mail_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest,
             received_at, status, decision_code, processed_at, created_at)
         VALUES ($1, 'main:bot', '781006', 'main', 'delivery', decode(repeat('55', 32), 'hex'),
                 now(), 'accepted', 'settlement_recovery_returned', now(), now())",
    )
    .bind(return_mail_id)
    .run(owner.postgres_pool(), "写入退件邮件")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_return_evidence
            (return_mail_id, match_state, reason_code, obligation_id, delivery_id,
             previous_execution_state, recorded_at)
         VALUES ($1, 'fulfillment_terminal', 'returned_assets_match', $2, $3, 'failed', now())",
    )
    .bind(return_mail_id)
    .bind(first.payout.obligation)
    .bind(first.delivery)
    .run(owner.postgres_pool(), "写入退件证据")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_return_cases
            (return_mail_id, world_id, obligation_id, delivery_id, dispatch_no, status,
             reason_code, plan, resend_limit, resend_dispatch_no, created_at, updated_at)
         VALUES ($1, 'main', $2, $3, 1, 'resend_pending', 'returned_assets_match', 'resend',
                 3, 2, now(), now())",
    )
    .bind(return_mail_id)
    .bind(first.payout.obligation)
    .bind(first.delivery)
    .run(owner.postgres_pool(), "写入授权补寄的退件案件")
    .await;
    sqlx::query(
        "UPDATE public.settlement_funding_allocations
         SET state = 'available', delivery_id = NULL, state_version = state_version + 1
         WHERE id = $1",
    )
    .bind(first.payout.allocation)
    .run(owner.postgres_pool(), "占用随退件返还")
    .await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'pending', dispatch_no = 2, delivery_id = NULL,
             prepare_command_id = NULL, prepare_request_digest = NULL,
             activate_command_id = NULL, activate_request_digest = NULL,
             last_error_code = NULL, completed_at = NULL, claim_token = NULL,
             claimed_at = NULL, claim_expires_at = NULL, next_attempt_at = NULL,
             retry_count = 0, state_version = state_version + 1
         WHERE obligation_id = $1",
    )
    .bind(first.payout.obligation)
    .run(owner.postgres_pool(), "履约换到案件授权的派发 2")
    .await;

    let obligation = first.payout.obligation;
    let second = fail_current_dispatch(&store, &session, first.payout, not_started(), false).await;
    let authorized_by: Option<Uuid> = sqlx::query_scalar(
        "SELECT authorized_by FROM public.settlement_fulfillment_dispatches
         WHERE obligation_id = $1 AND dispatch_no = 2 AND delivery_id = $2",
    )
    .bind(obligation)
    .bind(second.delivery)
    .one(pool, "读取补寄派发")
    .await;
    assert_eq!(authorized_by, Some(return_mail_id), "派发 2 由退件案件授权");
    assert_blocked(&store, &second, &["return_resend_dispatch"], "unknown").await;
    let case_status: String = sqlx::query_scalar(
        "SELECT status FROM public.settlement_return_cases WHERE return_mail_id = $1",
    )
    .bind(return_mail_id)
    .one(pool, "读取案件")
    .await;
    assert_eq!(case_status, "resend_pending", "案件仍指向未被退役的派发 2");
}

/// 寄售合同义务不在本命令范围内（寄售派发轮有自己的状态机）。用寄售夹具按真实写序造出已购的 main
/// 合同图，再由维护账号给它的卖方货款义务登记一条形状完全在范围内的未外写失败投递：阻断只能来自
/// 义务的 contract_id。
#[tokio::test]
async fn postgres_unsent_release_rejects_consignment_contract_obligation() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    seed_purchased(owner.postgres_pool()).await;
    let obligation = Uuid::parse_str(OBLIGATION_2).expect("夹具义务 ID");
    let delivery = Uuid::new_v4();
    sqlx::query(
        r#"INSERT INTO public.deliveries
              (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
               fencing_version, attempt_count, failure_code, result_metadata, completed_at)
           SELECT $1, $2, decode(repeat('c3', 32), 'hex'), 'settlement', o.id::text,
                  o.recipient_game_identity,
                  jsonb_build_object('schema_version', 1, 'operation', 'send', 'world', 'main',
                      'template', 'settlement_seller_payout', 'credits', o.amount, 'cod', 0,
                      'equipment_secret_refs', '[]'::jsonb),
                  'failed', 1, 1, 'transport_error',
                  '{"operation": "send", "write_started": false, "outcome_unknown": false}'::jsonb,
                  now()
           FROM public.settlement_obligations AS o
           WHERE o.id = $3 AND o.obligation_kind = 'seller_payout' AND o.contract_id IS NOT NULL"#,
    )
    .bind(delivery)
    .bind(Uuid::new_v4())
    .bind(obligation)
    .run(owner.postgres_pool(), "登记寄售卖款的未外写失败投递")
    .await;

    let pool = store.postgres_pool();
    let preview = store.preview_unsent_release(delivery).await.expect("释放预览");
    assert!(!preview.eligible);
    assert_eq!(preview.obligation_id, Some(obligation));
    assert_eq!(
        preview.blockers,
        [
            "unsupported_delivery_scope",
            "requires_exact_unknown_reservation",
            "fulfillment_not_current_dispatch",
            "requires_funding_account",
        ],
        "寄售义务被范围判定拦下；系统未外写证明本身成立"
    );
    let (status, fencing) = delivery_state(pool, delivery).await;
    assert_matches!(
        store.release_unsent(release_command(delivery, fencing)).await,
        Err(ApplicationError::FulfillmentDependencyMismatch),
        "寄售义务的释放被拒绝"
    );
    assert_eq!(delivery_state(pool, delivery).await, (status, fencing), "投递不变");
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM public.settlement_unsent_releases")
        .one(pool, "读取释放事实")
        .await;
    assert_eq!(facts, 0);
}

/// 非 main 世界的现金载荷不在本命令范围内。
#[tokio::test]
async fn postgres_unsent_release_rejects_non_main_world_payload() {
    let (_database, store, failed) = blocked_case(
        not_started(),
        false,
        &[r#"UPDATE public.deliveries
               SET payload = jsonb_set(payload, '{world}', '"isekai"'::jsonb) WHERE id = $1"#],
    )
    .await;
    assert_blocked(&store, &failed, &["unsupported_delivery_scope"], "unknown").await;
}

/// 过期 fence 的命令以版本失配拒绝，不落任何事实。
#[tokio::test]
async fn postgres_unsent_release_rejects_stale_fencing_version() {
    let (_database, store, failed) = blocked_case(not_started(), false, &[]).await;
    let pool = store.postgres_pool();
    let result = store.release_unsent(release_command(failed.delivery, failed.fencing + 1)).await;
    assert!(result.is_err(), "过期版本被拒绝：{result:?}");
    assert_eq!(
        allocation_state(pool, failed.payout.allocation).await,
        ("unknown".to_owned(), Some(failed.delivery))
    );
    assert_eq!(release_entries(pool, failed.payout.allocation).await, 0);
}
