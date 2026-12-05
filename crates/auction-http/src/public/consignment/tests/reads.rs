//! 寄售状态与本人原命令回执的路由级契约和校验顺序。

use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    ConsignmentError, ListingBusinessRejection, ListingClosed, ListingPriceDisposition,
    ListingPriceReceipt, ListingRegistered, OwnedListingCommandReceipt, OwnedListingDecision,
    StoredListingDecision,
};
use auction_contracts::PUBLIC_EXPECTED_USER_ID_HEADER;
use auction_domain::consignment::{FeeBps, ListingState};
use auction_domain::{CommandId, UserId};
use axum::http::{HeaderValue, header};

use crate::middleware::boundary::HttpBoundary;
use crate::public::consignment::ConsignmentCapabilities;
use crate::public::consignment::tests::fixtures::{
    Backend, COMMANDS, Call, EXPIRED_COOKIE, LISTING, OTHER_SELLER, SELLER, STATUS, Session,
    configured, fixture_uuid, get, login, price, router, router_with_boundary, send, setup,
    version,
};
use crate::server::contract_fixtures::{assert_wire, wire_fixture};

#[tokio::test]
async fn status_reports_configured_fee_in_both_switch_states() {
    let backend = Arc::new(Backend::default());
    for enabled in [false, true] {
        let mut state = setup(enabled, &backend);
        state.capabilities.fee_bps = FeeBps::new(615).expect("配置费率");
        let reply = send(&router(state), get(STATUS)).await;
        reply.assert(200, "ok");
        assert_eq!(reply.body["data"]["fee_bps"], 615);
    }
    let mut skeleton = setup(false, &backend);
    skeleton.capabilities = ConsignmentCapabilities::default();
    send(&router(skeleton), get(STATUS)).await.assert(200, "ok");
}

#[tokio::test(start_paused = true)]
async fn status_degrades_when_registration_availability_stalls() {
    let backend = Arc::new(Backend { availability_stalls: true, ..Backend::default() });
    // 虚拟时间下路由的一秒预算先到期；若该预算失效，外层边界会先返回 504。
    let boundary = HttpBoundary::new(Duration::from_millis(1250), &[], false).expect("请求边界");
    let app = router_with_boundary(setup(true, &backend), boundary);
    let reply = send(&app, get(STATUS)).await;
    reply.assert(200, "ok");
    assert_wire("public/consignment-status-unavailable", reply.body);
    assert_eq!(backend.take_calls(), vec![Call::Availability]);

    let boundary = HttpBoundary::new(Duration::from_millis(10), &[], false).expect("请求边界");
    let app = router_with_boundary(setup(true, &backend), boundary);
    send(&app, get(STATUS)).await.assert(504, "timeout");
    assert_eq!(backend.take_calls(), vec![Call::Availability]);
}

#[tokio::test]
async fn empty_query_routes_and_canonical_paths_are_checked_before_dependency() {
    let backend = Arc::new(Backend::default());
    for enabled in [false, true] {
        let app = router(setup(enabled, &backend));
        for path in [STATUS.to_owned(), format!("{COMMANDS}/{}", fixture_uuid(0x65))] {
            let mut req = get(&format!("{path}?unexpected=1"));
            login(&mut req, SELLER);
            send(&app, req).await.assert(400, "invalid_query");
        }
        for raw in [
            "bad-id",
            "00000000-0000-0000-0000-000000000000",
            "00000000-0000-4000-8000-0000000000FA",
            "000000000000400080000000000000fa",
            "%FF",
        ] {
            let mut req = get(&format!("{COMMANDS}/{raw}"));
            login(&mut req, SELLER);
            send(&app, req).await.assert(400, "invalid_command_id");
        }
        assert!(backend.take_calls().is_empty());
    }
}

#[tokio::test]
async fn owned_identity_precedes_query_and_path_and_missing_is_indistinguishable() {
    for enabled in [false, true] {
        let session = Arc::new(Session::default());
        let command_id = CommandId::from_uuid(fixture_uuid(0x65));
        let backend = Arc::new(Backend {
            command: Some(OwnedListingCommandReceipt {
                command_id,
                decision: OwnedListingDecision::Register(StoredListingDecision::Accepted(
                    ListingRegistered::new(LISTING, price(101)).expect("登记回执"),
                )),
            }),
            ..Backend::default()
        });
        let app = router(configured(enabled, &backend, Some(session.clone()), 100));
        // 身份在路径校验之前：非法命令 ID 也先得到 401/400/409 的身份结论。
        let uri = format!("{COMMANDS}/invalid");
        send(&app, get(&uri)).await.assert(401, "unauthenticated");
        assert_eq!(session.take_calls(), 0);
        let mut expired = get(&uri);
        expired.headers_mut().insert(header::COOKIE, HeaderValue::from_static(EXPIRED_COOKIE));
        send(&app, expired).await.assert(401, "unauthenticated");
        assert_eq!(session.take_calls(), 1);
        for (expected, status, code) in [
            ("invalid".to_owned(), 400, "invalid_expected_user_id"),
            (OTHER_SELLER.to_string(), 409, "session_changed"),
        ] {
            let mut req = get(&uri);
            login(&mut req, SELLER);
            req.headers_mut().insert(
                PUBLIC_EXPECTED_USER_ID_HEADER,
                HeaderValue::from_str(&expected).expect("请求头"),
            );
            send(&app, req).await.assert(status, code);
            assert_eq!(session.take_calls(), 1);
        }
        let mut duplicate = get(&uri);
        login(&mut duplicate, SELLER);
        duplicate
            .headers_mut()
            .append(PUBLIC_EXPECTED_USER_ID_HEADER, HeaderValue::from_static("duplicate"));
        send(&app, duplicate).await.assert(400, "invalid_expected_user_id");
        assert_eq!(session.take_calls(), 1);
        assert!(backend.take_calls().is_empty());

        let mut other = get(&format!("{COMMANDS}/{}", command_id.as_uuid()));
        login(&mut other, OTHER_SELLER);
        let other = send(&app, other).await;
        let mut unknown = get(&format!("{COMMANDS}/{}", fixture_uuid(92)));
        login(&mut unknown, SELLER);
        let unknown = send(&app, unknown).await;
        other.assert(404, "command_not_found");
        unknown.assert(404, "command_not_found");
        assert_eq!(other.body, unknown.body);
    }
}

#[tokio::test]
async fn stored_command_returns_the_original_status_under_get_200() {
    for (command_uuid, decision, fixture) in [
        (
            fixture_uuid(0x65),
            StoredListingDecision::Accepted(
                ListingRegistered::new(LISTING, price(101)).expect("登记回执"),
            ),
            "public/consignment-command-result",
        ),
        (
            fixture_uuid(0x6a),
            StoredListingDecision::Rejected(ListingBusinessRejection::FeeChanged),
            "public/consignment-command-rejected",
        ),
    ] {
        let command_id = CommandId::from_uuid(command_uuid);
        let backend = Arc::new(Backend {
            command: Some(OwnedListingCommandReceipt {
                command_id,
                decision: OwnedListingDecision::Register(decision),
            }),
            ..Backend::default()
        });
        for enabled in [false, true] {
            let mut req = get(&format!("{COMMANDS}/{command_uuid}"));
            login(&mut req, SELLER);
            let reply = send(&router(setup(enabled, &backend)), req).await;
            reply.assert(200, "ok");
            assert_wire(fixture, reply.body);
            assert_eq!(
                backend.take_calls(),
                vec![Call::OwnedCommand(UserId::from_uuid(SELLER), command_id)]
            );
        }
    }
}

#[tokio::test]
async fn stored_command_recovers_reprice_and_withdraw_in_both_switch_states() {
    for (command_uuid, decision, fixture) in [
        (
            fixture_uuid(0x66),
            OwnedListingDecision::Reprice(StoredListingDecision::Accepted(
                ListingPriceReceipt::new(
                    LISTING,
                    version(2),
                    ListingState::Resolving,
                    price(102),
                    ListingPriceDisposition::Repriced,
                )
                .expect("改价回执"),
            )),
            "public/consignment-reprice-receipt",
        ),
        (
            fixture_uuid(0x68),
            OwnedListingDecision::Withdraw(StoredListingDecision::Accepted(
                ListingClosed::new(LISTING, version(3), Some(price(102))).expect("取消回执"),
            )),
            "public/consignment-withdraw-receipt",
        ),
    ] {
        let command_id = CommandId::from_uuid(command_uuid);
        let backend = Arc::new(Backend {
            command: Some(OwnedListingCommandReceipt { command_id, decision }),
            ..Backend::default()
        });
        for enabled in [true, false] {
            let mut req = get(&format!("{COMMANDS}/{command_uuid}"));
            login(&mut req, SELLER);
            let reply = send(&router(setup(enabled, &backend)), req).await;
            reply.assert(200, "ok");
            assert_eq!(
                reply.body["data"],
                serde_json::json!({
                    "http_status": 200,
                    "code": "ok",
                    "receipt": wire_fixture(fixture)["data"],
                })
            );
            assert_eq!(
                backend.take_calls(),
                vec![Call::OwnedCommand(UserId::from_uuid(SELLER), command_id)]
            );
        }
    }
}

#[tokio::test]
async fn stored_command_rejects_receipt_for_another_command_id() {
    let command_uuid = fixture_uuid(0x65);
    let other_command = fixture_uuid(0x66);
    let backend = Arc::new(Backend {
        command: Some(OwnedListingCommandReceipt {
            command_id: CommandId::from_uuid(other_command),
            decision: OwnedListingDecision::Register(StoredListingDecision::Accepted(
                ListingRegistered::new(LISTING, price(101)).expect("登记回执"),
            )),
        }),
        return_wrong_command_id: true,
        ..Backend::default()
    });
    for enabled in [true, false] {
        let mut req = get(&format!("{COMMANDS}/{command_uuid}"));
        login(&mut req, SELLER);
        let reply = send(&router(setup(enabled, &backend)), req).await;
        reply.assert(503, "consignment_unavailable");
        assert!(!reply.body.to_string().contains(&other_command.to_string()));
        assert_eq!(
            backend.take_calls(),
            vec![Call::OwnedCommand(UserId::from_uuid(SELLER), CommandId::from_uuid(command_uuid))]
        );
    }
}

#[tokio::test]
async fn private_dependency_failure_is_503_in_both_switch_states() {
    let backend = Arc::new(Backend::default());
    let failed =
        Arc::new(Backend { read_error: Some(ConsignmentError::Unavailable), ..Backend::default() });
    for enabled in [false, true] {
        let mut state = setup(enabled, &backend);
        state.capabilities.owned_read = None;
        let no_port = router(state);
        let failed_port = router(setup(enabled, &failed));
        let no_session = router(configured(enabled, &backend, None, 100));
        let uri = format!("{COMMANDS}/{LISTING}");
        for (app, code) in [
            (&no_port, "consignment_unavailable"),
            (&failed_port, "consignment_unavailable"),
            (&no_session, "storage_unavailable"),
        ] {
            let mut req = get(&uri);
            login(&mut req, SELLER);
            send(app, req).await.assert(503, code);
        }
        assert!(backend.take_calls().is_empty());
        assert_eq!(failed.take_calls().len(), 1);
    }
}
