//! 下架路由的认证、写守卫顺序，读取会话守卫的不续期语义，以及拒绝时的零业务调用。

use axum::body::Body;
use axum::http::{HeaderValue, Method, StatusCode, header};

use super::fixture::headers;
use super::fixture::{Fixture, LIST_PATH, REASON, SessionCall, body, delist_path, failure, send};
use crate::admin::ADMIN_CSRF_HEADER;
use crate::admin::consignment::AdminConsignmentState as _;
use crate::session::authenticated_admin_session;

#[tokio::test]
async fn all_routes_reject_missing_and_expired_session_before_business() {
    for enabled in [true, false] {
        let fixture = Fixture::new(enabled);
        for cookie in [
            "auction_admin_csrf=csrf-placeholder",
            "auction_admin_session=expired-placeholder; auction_admin_csrf=csrf-placeholder",
        ] {
            for payload_ok in [true, false] {
                let mut request_headers = headers();
                request_headers.insert(header::COOKIE, HeaderValue::from_static(cookie));
                let request_body = if payload_ok {
                    Body::from(body(REASON).to_string())
                } else {
                    request_headers.remove(header::CONTENT_TYPE);
                    Body::empty()
                };
                let reply = send(
                    fixture.router(),
                    Method::POST,
                    &delist_path(),
                    request_headers,
                    request_body,
                )
                .await;
                let error = failure(reply, StatusCode::UNAUTHORIZED, "unauthenticated").await;
                assert!(!error.to_string().contains(REASON));
            }
        }
        assert_eq!(
            fixture.sessions.0.lock().unwrap().as_slice(),
            &[SessionCall::Touch, SessionCall::Touch],
        );
        fixture.assert_no_business_calls();
    }
}

/// v1 读路由删除后，Admin 读取（含 v2 挂单读取）仍共用这一会话守卫：只校验会话 Cookie，
/// 不要求 CSRF 请求头，也不续期。
#[tokio::test]
async fn reads_need_session_cookies_without_requiring_csrf_header_or_renewing() {
    let fixture = Fixture::new(true);
    for _ in 0..2 {
        let mut request_headers = headers();
        request_headers.remove(ADMIN_CSRF_HEADER);
        assert!(authenticated_admin_session(fixture.admin_state(), &request_headers).await.is_ok());
    }
    assert_eq!(
        fixture.sessions.0.lock().unwrap().as_slice(),
        &[SessionCall::Read, SessionCall::Read]
    );
    assert!(fixture.command.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn delist_origin_then_csrf_then_session_precede_path_query_and_body() {
    for enabled in [true, false] {
        let fixture = Fixture::new(enabled);
        let path = format!("{LIST_PATH}/bad-id/delist?unknown=1");
        let mut bad_origin = headers();
        bad_origin
            .insert(header::ORIGIN, HeaderValue::from_static("https://other.example.invalid"));
        bad_origin.remove(ADMIN_CSRF_HEADER);
        bad_origin.remove(header::COOKIE);
        bad_origin.remove(header::CONTENT_TYPE);
        let reply = send(fixture.router(), Method::POST, &path, bad_origin, Body::empty()).await;
        failure(reply, StatusCode::FORBIDDEN, "origin_forbidden").await;

        for csrf in [None, Some("other-placeholder")] {
            let mut invalid_csrf = headers();
            invalid_csrf.insert(
                header::COOKIE,
                HeaderValue::from_static("auction_admin_csrf=csrf-placeholder"),
            );
            invalid_csrf.remove(header::CONTENT_TYPE);
            if let Some(value) = csrf {
                invalid_csrf.insert(ADMIN_CSRF_HEADER, HeaderValue::from_static(value));
            } else {
                invalid_csrf.remove(ADMIN_CSRF_HEADER);
            }
            let reply =
                send(fixture.router(), Method::POST, &path, invalid_csrf, Body::empty()).await;
            failure(reply, StatusCode::FORBIDDEN, "csrf_invalid").await;
        }
        assert!(fixture.sessions.0.lock().unwrap().is_empty());
        fixture.assert_no_business_calls();
    }
}

#[tokio::test]
async fn delist_rate_limit_wins_over_untrusted_origin_and_other_invalid_input() {
    let fixture = Fixture::with_limit(false, 1);
    let mut request_headers = headers();
    request_headers
        .insert(header::ORIGIN, HeaderValue::from_static("https://other.example.invalid"));
    request_headers.remove(ADMIN_CSRF_HEADER);
    request_headers.remove(header::COOKIE);
    let path = delist_path();
    let first =
        send(fixture.router(), Method::POST, &path, request_headers.clone(), Body::empty()).await;
    failure(first, StatusCode::FORBIDDEN, "origin_forbidden").await;
    let second = send(
        fixture.router(),
        Method::POST,
        &path,
        request_headers,
        Body::from(body(REASON).to_string()),
    )
    .await;
    assert!(second.headers().get(header::RETRY_AFTER).is_some());
    failure(second, StatusCode::TOO_MANY_REQUESTS, "rate_limited").await;
    assert!(fixture.sessions.0.lock().unwrap().is_empty());
    fixture.assert_no_business_calls();
}
