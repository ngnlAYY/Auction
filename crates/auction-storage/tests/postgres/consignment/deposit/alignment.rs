//! 跨层对齐回归：应用层构造回执、数据库约束落库、合同 DTO 严格解码同一份事实。

use auction_application::consignment::{
    ListingStateChange, ReleaseReceipt, ReservationReceipt, WithdrawDepositReceipt,
    WithdrawDisposition,
};
use auction_contracts::{
    ConsignmentDispositionV2, ConsignmentOperationV2, DepositReservationReceipt, ListingStateV2,
    QuarantineReleaseReceipt, WithdrawReceiptV2,
};
use auction_domain::consignment::ListingState;
use auction_domain::consignment::ListingVersion;
use auction_domain::consignment::deposit::ReleaseKind;
use auction_domain::{CommandId, ConsignmentListingId};
use auction_storage::TestDepositReceipt;
use auction_time::Timestamp;
use serde_json::Value;

use super::support::{
    ACCEPTED, ISSUED, LISTING, START, USER_1, execute, listing_awaiting_deposit, mail_session,
    parse_uuid, users_and_key,
};
use crate::support::TestDatabase;
use crate::support::disposition::consignment_payload;

const RECEIPT_COMMAND: &str = "d0000000-0000-4000-8000-000000000001";
const RECEIPT_RESERVATION: &str = "d0000000-0000-4000-8000-000000000002";
const DECISION: &str = "d0000000-0000-4000-8000-000000000003";
const WORK: &str = "d0000000-0000-4000-8000-000000000004";
const DELIVERY: &str = "d0000000-0000-4000-8000-000000000005";
const DELIVERY_COMMAND: &str = "d0000000-0000-4000-8000-000000000006";
const WITHDRAW_REQUESTED_COMMAND: &str = "d0000000-0000-4000-8000-00000000000b";
const WITHDRAW_CLOSED_COMMAND: &str = "d0000000-0000-4000-8000-00000000000c";
const INTENT: &str = "d0000000-0000-4000-8000-00000000000d";
const RELEASE_COMMAND: &str = "d0000000-0000-4000-8000-00000000000e";
const QUARANTINE: &str = "d0000000-0000-4000-8000-00000000000f";
const RELEASE: &str = "d0000000-0000-4000-8000-000000000010";
const RELEASE_DECISION: &str = "d0000000-0000-4000-8000-000000000011";

/// 应用层的回执必须同时通过数据库的 `c4_valid_v2_receipt` 与合同 DTO 的严格解码；寄售处置载荷的
/// 外壳由数据库的 `c4_delivery_consignment_payload_ck` 约束。
#[tokio::test]
async fn postgres_consignment_v2_receipt_and_disposition_payload_align_across_layers() {
    let (_database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    execute(pool, &users_and_key()).await.expect("写入用户与重放钥");
    execute(pool, &listing_awaiting_deposit()).await.expect("写入待寄挂单");
    execute(pool, &mail_session()).await.expect("写入邮件会话");

    let expires_at = Timestamp::parse_from_rfc3339("2026-01-01T12:00:00Z").expect("固定截止");
    let reservation = ReservationReceipt::issued(
        CommandId::from_uuid(parse_uuid(RECEIPT_COMMAND)),
        ConsignmentListingId::from_uuid(parse_uuid(LISTING)),
        ListingVersion::new(3).expect("正版本"),
        ListingState::AwaitingDeposit,
        parse_uuid(RECEIPT_RESERVATION),
        expires_at,
    );
    let reservation_body = TestDepositReceipt::Reservation(reservation).body();
    let decoded: DepositReservationReceipt =
        serde_json::from_value(reservation_body.clone()).expect("合同 DTO 严格解码预约回执");
    assert_eq!(decoded.schema_version, 2);
    assert_eq!(decoded.operation, ConsignmentOperationV2::IssueReservation);
    assert_eq!(decoded.disposition, ConsignmentDispositionV2::ReservationIssued);
    assert_eq!(decoded.state, ListingStateV2::AwaitingDeposit);

    execute(
        pool,
        &format!(
            "INSERT INTO public.consignment_commands
                (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
                 request_digest, target_kind, target_id, listing_id, result_status, result_code,
                 result_body, created_at)
             VALUES ('{RECEIPT_COMMAND}', 2, 'public_user', '{USER_1}', 'issue_reservation',
                     '{LISTING}', decode(repeat('d1', 32), 'hex'), 'listing', '{LISTING}',
                     '{LISTING}', 201, 'ok', '{reservation_body}', '{ISSUED}');
             INSERT INTO public.consignment_events
                (listing_id, state_version, command_id, actor_kind, event_kind, from_state,
                 to_state, reason_code, price, occurred_at)
             VALUES ('{LISTING}', 3, '{RECEIPT_COMMAND}', 'public_user', 'reservation_issued',
                     'awaiting_deposit', 'awaiting_deposit', NULL, 101, '{ISSUED}');
             UPDATE public.consignment_listings
             SET state_version=3, updated_at='{ISSUED}'
             WHERE id='{LISTING}';"
        ),
    )
    .await
    .expect("数据库接受应用层预约回执");

    let withdrawal_requested = WithdrawDepositReceipt::new(
        CommandId::from_uuid(parse_uuid(WITHDRAW_REQUESTED_COMMAND)),
        WithdrawDisposition::WithdrawalRequested,
        parse_uuid(LISTING),
        ListingVersion::new(4).expect("正版本"),
        ListingState::DepositAccepted,
        Some(parse_uuid(INTENT)),
    );
    withdrawal_requested.validate_shape().expect("应用层撤回意愿回执形状");
    let withdrawal_requested_body = TestDepositReceipt::Withdraw(withdrawal_requested).body();
    let decoded: WithdrawReceiptV2 = serde_json::from_value(withdrawal_requested_body.clone())
        .expect("合同 DTO 严格解码撤回意愿回执");
    match decoded {
        WithdrawReceiptV2::WithdrawalRequested {
            schema_version,
            operation,
            state,
            intent_id,
            ..
        } => {
            assert_eq!(schema_version, 2);
            assert_eq!(operation, ConsignmentOperationV2::Withdraw);
            assert_eq!(state, ListingStateV2::DepositAccepted);
            assert_eq!(intent_id, parse_uuid(INTENT));
        }
        other => panic!("撤回意愿回执不得解成其他处置：{other:?}"),
    }
    execute(
        pool,
        &format!(
            "INSERT INTO public.consignment_commands
                (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
                 request_digest, target_kind, target_id, listing_id, result_status, result_code,
                 result_body, created_at)
             VALUES ('{WITHDRAW_REQUESTED_COMMAND}', 2, 'public_user', '{USER_1}', 'withdraw',
                     '{LISTING}', decode(repeat('d5', 32), 'hex'), 'listing', '{LISTING}',
                     '{LISTING}', 202, 'ok', '{withdrawal_requested_body}', '{ISSUED}');"
        ),
    )
    .await
    .expect("数据库接受应用层撤回意愿回执");

    let withdrawal_closed = WithdrawDepositReceipt::new(
        CommandId::from_uuid(parse_uuid(WITHDRAW_CLOSED_COMMAND)),
        WithdrawDisposition::Closed,
        parse_uuid(LISTING),
        ListingVersion::new(4).expect("正版本"),
        ListingState::Closed,
        None,
    );
    withdrawal_closed.validate_shape().expect("应用层未代管撤回回执形状");
    let withdrawal_closed_body = TestDepositReceipt::Withdraw(withdrawal_closed).body();
    let decoded: WithdrawReceiptV2 =
        serde_json::from_value(withdrawal_closed_body.clone()).expect("合同 DTO 严格解码关闭回执");
    match decoded {
        WithdrawReceiptV2::Closed { schema_version, operation, state, .. } => {
            assert_eq!(schema_version, 2);
            assert_eq!(operation, ConsignmentOperationV2::Withdraw);
            assert_eq!(state, ListingStateV2::Closed);
        }
        other => panic!("关闭回执不得解成其他处置：{other:?}"),
    }
    execute(
        pool,
        &format!(
            "INSERT INTO public.consignment_commands
                (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
                 request_digest, target_kind, target_id, listing_id, result_status, result_code,
                 result_body, created_at)
             VALUES ('{WITHDRAW_CLOSED_COMMAND}', 2, 'public_user', '{USER_1}', 'withdraw',
                     '{LISTING}', decode(repeat('d6', 32), 'hex'), 'listing', '{LISTING}',
                     '{LISTING}', 200, 'ok', '{withdrawal_closed_body}', '{ISSUED}');
             INSERT INTO public.consignment_events
                (listing_id, state_version, command_id, actor_kind, event_kind, from_state,
                 to_state, reason_code, price, occurred_at)
             VALUES ('{LISTING}', 4, '{WITHDRAW_CLOSED_COMMAND}', 'public_user', 'closed',
                     'awaiting_deposit', 'closed', 'seller_cancelled', 101, '{ISSUED}');
             UPDATE public.consignment_listings
             SET state='closed', reason_code='seller_cancelled', state_version=4,
                 updated_at='{ISSUED}'
             WHERE id='{LISTING}';
             UPDATE public.consignment_deposit_reservations
             SET state='retired', retired_at='{ISSUED}', reason='cancelled',
                 last_command_id='{WITHDRAW_CLOSED_COMMAND}'
             WHERE id='{RECEIPT_RESERVATION}';"
        ),
    )
    .await
    .expect("数据库接受应用层关闭回执");

    let mut release = ReleaseReceipt::released(
        CommandId::from_uuid(parse_uuid(RELEASE_COMMAND)),
        parse_uuid(QUARANTINE),
        parse_uuid(RELEASE),
        parse_uuid(RELEASE_DECISION),
        ReleaseKind::Accept,
    );
    release.listing_changes = vec![ListingStateChange {
        listing_id: parse_uuid(LISTING),
        listing_version: 6,
        state: ListingState::DepositAccepted,
    }];
    release.validate_shape().expect("应用层解除隔离接受回执形状");
    let release_body = TestDepositReceipt::Release(release).body();
    let decoded: QuarantineReleaseReceipt =
        serde_json::from_value(release_body.clone()).expect("合同 DTO 严格解码解除隔离回执");
    match decoded {
        QuarantineReleaseReceipt::Accept {
            schema_version,
            operation,
            disposition,
            listing_changes,
            ..
        } => {
            assert_eq!(schema_version, 2);
            assert_eq!(operation, ConsignmentOperationV2::ReleaseQuarantine);
            assert_eq!(disposition, ConsignmentDispositionV2::QuarantineReleased);
            assert_eq!(listing_changes.len(), 1);
            assert_eq!(listing_changes[0].listing_id, parse_uuid(LISTING));
            assert_eq!(listing_changes[0].state, ListingStateV2::DepositAccepted);
            assert_eq!(listing_changes[0].listing_version.get(), 6);
        }
        _ => panic!("解除隔离接受回执必须解成 accept"),
    }
    execute(
        pool,
        &format!(
            "INSERT INTO public.consignment_commands
                (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
                 request_digest, target_kind, target_id, listing_id, result_status, result_code,
                 result_body, created_at)
             VALUES ('{RELEASE_COMMAND}', 2, 'admin', 'fake-admin', 'release_quarantine',
                     '{QUARANTINE}', decode(repeat('d7', 32), 'hex'), 'quarantine',
                     '{QUARANTINE}', NULL, 200, 'ok', '{release_body}', '{ACCEPTED}');"
        ),
    )
    .await
    .expect("数据库接受应用层解除隔离回执");

    let payload = consignment_payload(parse_uuid(DECISION), parse_uuid(WORK), "take");
    execute(
        pool,
        &format!(
            "INSERT INTO public.deliveries
                (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
                 status, fencing_version, attempt_count, created_at, updated_at)
             VALUES ('{DELIVERY}', '{DELIVERY_COMMAND}', decode(repeat('d2', 32), 'hex'),
                     'consignment_disposition', 'consignment:{DECISION}:{WORK}', 'FakeBot',
                     '{payload}'::jsonb, 'prepared', 1, 0, '{START}', '{START}');"
        ),
    )
    .await
    .expect("数据库接受处置载荷");

    let mut broken = payload;
    broken["decision_id"] = Value::String("not-a-uuid".to_owned());
    let error = execute(
        pool,
        &format!(
            "INSERT INTO public.deliveries
                (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
                 status, fencing_version, attempt_count, created_at, updated_at)
             VALUES ('d0000000-0000-4000-8000-000000000009',
                     'd0000000-0000-4000-8000-00000000000a',
                     decode(repeat('d4', 32), 'hex'), 'consignment_disposition',
                     'consignment:{DECISION}:{WORK}', 'FakeBot', '{broken}'::jsonb,
                     'prepared', 1, 0, '{START}', '{START}');"
        ),
    )
    .await
    .expect_err("非规范 decision_id 必须被数据库拒绝");
    let error = error.as_database_error().expect("期望服务端 SQLSTATE");
    assert_eq!(error.code().as_deref(), Some("23514"));
    assert_eq!(error.constraint(), Some("c4_delivery_consignment_payload_ck"));
}
