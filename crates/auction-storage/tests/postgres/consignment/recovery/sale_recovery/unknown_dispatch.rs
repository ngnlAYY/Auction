//! 撤回与重列的“未知派发”判据：只有已起写（有 `delivery_send_attempts`）而没有 Sent 绑定的派发才算未知。
//!
//! 保护的不变量：4（外部结果未知不放行相反外写）、6（失败关闭）。确定没有起写的失败派发
//! 一定没有发出，不阻断撤回与重列。已起写后被作废（系统证明未写信）而尚未重发的原件派发只换来重发资格，
//! 不算原件在库，同样阻断。

use auction_application::consignment::{
    ConsignmentError, CustodyControlStore, CustodyRelistStore, DepositBusinessRejection,
    RelistCommand, WithdrawDepositCommand,
};
use auction_application::core::RequestHash;
use auction_domain::consignment::ListingVersion;

use super::super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, OBLIGATION_3};
use super::super::super::deposit::support::{LISTING, succeeds};
use super::super::super::ledger136::fixture::{
    PAY_ATTEMPT, PAY_DELIVERY, PAY_ROUND, PURCHASED_AT, REFUND_ATTEMPT, REFUND_DELIVERY,
    REFUND_ROUND, round_sql,
};
use super::{Closure, World, closure_sql, command_id, id, seller, unknown_refund_sql};
use crate::support::query_ext::FetchExt;

/// 买家退款腿：投递已失败、从未起写（没有 `delivery_send_attempts` 与资产腿尝试），也没有 Sent 绑定。
fn failed_unstarted_refund_sql() -> String {
    let command = format!("c71{}", &REFUND_DELIVERY[3..]);
    format!(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, failure_code, result_metadata, fencing_version, attempt_count,
             completed_at, created_at, updated_at)
         VALUES ('{REFUND_DELIVERY}', '{command}', decode(repeat('c1', 32), 'hex'), 'settlement',
                 '{OBLIGATION_3}', 'FakeSellerTwo', '{{}}'::jsonb, 'failed', 'invalid_payload',
                 '{{\"stage\":\"preflight_blocked\",\"write_started\":false,\"outcome_unknown\":false,\"failure_code\":\"invalid_payload\"}}'::jsonb,
                 0, 0, '{PURCHASED_AT}', '{PURCHASED_AT}', '{PURCHASED_AT}');"
    ) + round_only(&round_sql(REFUND_ROUND, REFUND_DELIVERY, OBLIGATION_3, REFUND_ATTEMPT, "cash_refund"))
}

/// 只保留派发轮语句：资产腿尝试行以发送尝试为外键，从未起写的派发不会有它。
fn round_only(sql: &str) -> &str {
    sql.split("INSERT INTO public.consignment_dispatch_attempts").next().unwrap_or(sql)
}

/// 已起写（有发送尝试）、没有 Sent 绑定，投递随后记为 failed 但没有可证明未写出的证据。
fn failed_started_refund_sql() -> String {
    unknown_refund_sql()
        + &format!(
            "UPDATE public.deliveries SET status = 'failed', failure_code = 'gateway_outcome_unknown',
                 completed_at = '{PURCHASED_AT}'
             WHERE id = '{REFUND_DELIVERY}';"
        )
}

fn withdraw(seed: u128, hash: u8) -> WithdrawDepositCommand {
    WithdrawDepositCommand {
        command_id: command_id(seed),
        seller_user_id: seller(),
        listing_id: id(LISTING),
        expected_version: ListingVersion::new(6).expect("版本"),
        request_hash: RequestHash::new([hash; 32]),
        request_id: None,
    }
}

fn relist(seed: u128, hash: u8) -> RelistCommand {
    RelistCommand {
        command_id: command_id(seed),
        seller_user_id: seller(),
        listing_id: id(LISTING),
        expected_version: ListingVersion::new(6).expect("版本"),
        request_hash: RequestHash::new([hash; 32]),
        request_id: None,
    }
}

/// 正例：失败但从未起写的退款派发不阻断撤回，也不阻断重列。
#[tokio::test]
async fn postgres_failed_unstarted_dispatch_does_not_block_withdrawal_or_relist() {
    let withdrawing = World::sold(Closure::CancelledUnpaid).await;
    succeeds(&withdrawing.owner, &failed_unstarted_refund_sql()).await;
    let receipt = withdrawing.deposit.request_withdrawal(withdraw(1, 0x61)).await;
    assert!(receipt.is_ok(), "{receipt:?}");

    let relisting = World::sold(Closure::CancelledUnpaid).await;
    succeeds(&relisting.owner, &failed_unstarted_refund_sql()).await;
    let receipt = relisting.deposit.relist(relist(2, 0x62)).await;
    assert!(receipt.is_ok(), "{receipt:?}");
}

/// 反例：已起写而没有终局证据（无 Sent 绑定），即使投递已记 failed，撤回与重列仍被拒，零痕迹。
#[tokio::test]
async fn postgres_failed_started_dispatch_without_evidence_still_blocks_withdrawal_and_relist() {
    let withdrawing = World::sold(Closure::CancelledUnpaid).await;
    succeeds(&withdrawing.owner, &failed_started_refund_sql()).await;
    let before = (withdrawing.position().await, withdrawing.listing().await);
    let refused = withdrawing.deposit.request_withdrawal(withdraw(3, 0x63)).await;
    assert!(
        matches!(
            refused,
            Err(ConsignmentError::Deposit(DepositBusinessRejection::CustodyUnproven))
        ),
        "{refused:?}"
    );
    assert_eq!((withdrawing.position().await, withdrawing.listing().await), before);
    assert_eq!(withdrawing.generations().await.len(), 1);

    let relisting = World::sold(Closure::CancelledUnpaid).await;
    succeeds(&relisting.owner, &failed_started_refund_sql()).await;
    let before = (relisting.position().await, relisting.listing().await);
    let refused = relisting.deposit.relist(relist(4, 0x64)).await;
    assert!(
        matches!(refused, Err(ConsignmentError::Deposit(DepositBusinessRejection::EquipmentBusy))),
        "{refused:?}"
    );
    assert_eq!((relisting.position().await, relisting.listing().await), before);
    assert_eq!(relisting.generations().await.len(), 1);
}

/// 原件腿的首派已起写、随后被系统作废（零写证明）、尚未重发：与生产写序同形——投递在该 fence 的 `sending`
/// 上插入作废事实（库内守卫要求），再退回 `pending`。
fn voided_original_sql() -> String {
    let command = format!("c71{}", &PAY_DELIVERY[3..]);
    format!(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, fencing_version, attempt_count, lease_token, lease_expires_at, claimed_at,
             created_at, updated_at)
         VALUES ('{PAY_DELIVERY}', '{command}', decode(repeat('c1', 32), 'hex'), 'settlement',
                 '{OBLIGATION_1}', 'FakeSellerTwo', '{{}}'::jsonb, 'sending', 1, 1,
                 gen_random_uuid(), clock_timestamp() + interval '5 minutes', '{PURCHASED_AT}',
                 '{PURCHASED_AT}', '{PURCHASED_AT}');
         INSERT INTO public.delivery_send_attempts
            (delivery_id, fencing_version, command_id, request_digest, world_id, sending_at,
             expectation)
         VALUES ('{PAY_DELIVERY}', 1, '{command}', decode(repeat('c2', 32), 'hex'), 'main',
                 '{PURCHASED_AT}',
                 jsonb_build_object('world_id', 'main', 'recipient', 'FakeSellerTwo',
                     'subject', 'fake', 'body_digest',
                     (SELECT jsonb_agg(0) FROM generate_series(1, 32)), 'credits', 0,
                     'cod', 0, 'equipment_ids', '[]'::jsonb, 'credential', 'null'::jsonb));"
    ) + &round_sql(PAY_ROUND, PAY_DELIVERY, OBLIGATION_1, PAY_ATTEMPT, "original")
        + &format!(
            "INSERT INTO public.consignment_dispatch_voids
                (attempt_id, delivery_id, fence, basis, basis_code, actor_type, actor_id, reason,
                 command_id, request_digest, voided_at)
             VALUES ('{PAY_ATTEMPT}', '{PAY_DELIVERY}', 1, 'executor_no_write',
                     'compose_preflight_unproven', 'worker', 'consignment-dispatch', NULL,
                     gen_random_uuid(), decode(repeat('ab', 32), 'hex'), '{PURCHASED_AT}');
             UPDATE public.deliveries
             SET status = 'pending', lease_token = NULL, lease_expires_at = NULL
             WHERE id = '{PAY_DELIVERY}';"
        )
}

/// 反例（不变量 4、6）：原件腿的起写被作废而尚未重发，只换来同一封信的重发资格——库内“原件在库”判定仍为
/// 假，Sale 即使随后封闭，撤回与重列仍被拒，零痕迹。作废不是“原件在库”的证明。
#[tokio::test]
async fn postgres_voided_unresent_original_dispatch_still_blocks_withdrawal_and_relist() {
    for relisting in [false, true] {
        let world = World::sold(Closure::None).await;
        // 原件派发在封闭之前发生：已封闭的 Sale 不得再登记原件尝试。
        succeeds(&world.owner, &voided_original_sql()).await;
        succeeds(&world.owner, &closure_sql("cancelled_unpaid")).await;
        let (voids, original_back): (i64, bool) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM public.consignment_dispatch_voids),
                    public.c7_sale_original_back($1)",
        )
        .bind(id(CONTRACT))
        .one(&world.owner, "作废与原件在库判定")
        .await;
        assert_eq!((voids, original_back), (1, false));

        let before = (world.position().await, world.listing().await);
        // 两条命令都停在“当前代的 Sale 原件不在库”：没有可再售的上代，也不能追加撤回代。
        if relisting {
            let refused = world.deposit.relist(relist(6, 0x66)).await;
            assert!(
                matches!(
                    refused,
                    Err(ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed))
                ),
                "{refused:?}"
            );
        } else {
            let refused = world.deposit.request_withdrawal(withdraw(5, 0x65)).await;
            assert!(
                matches!(
                    refused,
                    Err(ConsignmentError::Deposit(DepositBusinessRejection::EquipmentCommitted))
                ),
                "{refused:?}"
            );
        }
        assert_eq!((world.position().await, world.listing().await), before);
        assert_eq!(world.generations().await.len(), 1);
    }
}
