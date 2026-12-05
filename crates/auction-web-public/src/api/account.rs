//! Public 账户读取 DTO 与同源请求。
//! 这里只解码后端的安全账户 projection；代理上限、历史转换和 capability 仍以服务端返回的
//! 公开字段为准，浏览器不重建代理状态机。

use std::future::Future;
#[cfg(test)]
use std::pin::Pin;

use auction_time::Timestamp;
use auction_web_shared::TransportError;
use auction_web_shared::timer::TimeoutFuture;
use auction_web_shared::visibility::document_is_visible;
use gloo_net::http::{Request, Response};

use super::decoder;
use super::send_request;
use super::session::identity::SessionIdentityObservation;

pub(crate) use auction_contracts::{
    PublicMyBidsResponse as MyBidsPage, PublicOwnedBidResponse as OwnedBid,
    PublicOwnedProxyResponse as OwnedProxy,
};

const PUBLIC_QUERY_RETRY_DELAY_MILLIS: u64 = 1_000;
/// 服务端 429 给出的 Retry-After 超过该值时不重试：立刻把失败交给页面，由页面显示重试入口。
const RETRY_AFTER_MAX_MILLIS: u64 = 60_000;

/// 单次账户读取：失败时附带是否值得重读，以及服务端给出的等待时限；4xx 与解码失败是权威结论。
struct AccountAttempt<T> {
    result: Result<T, String>,
    transient: bool,
    /// 429 的 `Retry-After`（毫秒）；超过上限时由重试助手放弃重试。
    retry_after_millis: Option<u64>,
}

struct AccountFailure {
    code: String,
    transient: bool,
    retry_after_millis: Option<u64>,
}

impl<T> From<AccountFailure> for AccountAttempt<T> {
    fn from(failure: AccountFailure) -> Self {
        Self {
            result: Err(failure.code),
            transient: failure.transient,
            retry_after_millis: failure.retry_after_millis,
        }
    }
}

enum AccountResponse {
    Browser(Response),
    #[cfg(test)]
    Fixture(AccountResponseFixture),
}

#[cfg(test)]
pub(super) struct AccountResponseFixture {
    pub(super) status: u16,
    pub(super) retry_after: Option<&'static str>,
    pub(super) date: Option<&'static str>,
    pub(super) body: Option<&'static str>,
}

fn retry_visible() -> bool {
    #[cfg(test)]
    if let Some(visible) = crate::surface::PageReadFixture::<(), bool>::response(()) {
        return visible;
    }
    document_is_visible()
}

async fn wait_to_retry(delay_millis: u64) -> bool {
    if delay_millis > RETRY_AFTER_MAX_MILLIS || !retry_visible() {
        return false;
    }
    let delay = delay_millis as u32;
    #[cfg(test)]
    if let Some(wait) =
        crate::surface::PageReadFixture::<u32, Pin<Box<dyn Future<Output = ()>>>>::response(delay)
    {
        wait.await;
        return retry_visible();
    }
    TimeoutFuture::new(delay).await;
    retry_visible()
}

/// 至多重试一次的读取；仅在页面可见且错误为 429、>= 500 或非解码传输错时重试。
async fn read_once_with_retry<T, F, Fut>(read: F) -> Result<T, String>
where
    F: Fn() -> Fut,
    Fut: Future<Output = AccountAttempt<T>>,
{
    let first = read().await;
    if first.result.is_ok() || !first.transient {
        return first.result;
    }
    let delay_millis = first.retry_after_millis.unwrap_or(PUBLIC_QUERY_RETRY_DELAY_MILLIS);
    if !wait_to_retry(delay_millis).await {
        return first.result;
    }
    read().await.result
}

pub(crate) async fn fetch_my_bids(
    user_id: &str,
    bid_page: i64,
    proxy_page: i64,
) -> Result<MyBidsPage, String> {
    let url = format!("/api/v1/me/bids?bid_page={bid_page}&page_size=10&proxy_page={proxy_page}");
    read_once_with_retry(|| fetch_my_bids_once(&url, user_id)).await
}

async fn fetch_my_bids_once(url: &str, user_id: &str) -> AccountAttempt<MyBidsPage> {
    let response = match account_response(url, user_id).await {
        Ok(response) => response,
        Err(failure) => return failure.into(),
    };
    let result = match response {
        AccountResponse::Browser(response) => decoder::decode_my_bids(response).await,
        #[cfg(test)]
        AccountResponse::Fixture(fixture) => decoder::decode_my_bids_text(fixture.body),
    };
    AccountAttempt { result, transient: false, retry_after_millis: None }
}

pub(crate) async fn fetch_my_proxy(
    user_id: &str,
    lot_id: String,
) -> Result<Option<OwnedProxy>, String> {
    let url = format!("/api/v1/lots/{lot_id}/proxy-authorizations/mine");
    read_once_with_retry(|| fetch_my_proxy_once(&url, user_id, &lot_id)).await
}

async fn fetch_my_proxy_once(
    url: &str,
    user_id: &str,
    lot_id: &str,
) -> AccountAttempt<Option<OwnedProxy>> {
    let response = match account_response(url, user_id).await {
        Ok(response) => response,
        Err(failure) => return failure.into(),
    };
    let result = match response {
        AccountResponse::Browser(response) => decoder::decode_my_proxy(response, lot_id).await,
        #[cfg(test)]
        AccountResponse::Fixture(fixture) => decoder::decode_my_proxy_text(fixture.body, lot_id),
    }
    .map(|page| page.authorization);
    AccountAttempt { result, transient: false, retry_after_millis: None }
}

fn is_transient_http_status(status: u16) -> bool {
    status == 429 || status >= 500
}

fn retry_after_hint(status: u16, retry_after: Option<&str>, date: Option<&str>) -> Option<u64> {
    if status != 429 {
        return None;
    }
    let retry_after = retry_after?;
    if !retry_after.is_empty() && retry_after.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(retry_after.parse::<u64>().unwrap_or(u64::MAX).saturating_mul(1_000));
    }
    let deadline = Timestamp::parse_from_imf_fixdate(retry_after)?;
    let reference = date.and_then(Timestamp::parse_from_imf_fixdate).unwrap_or_else(Timestamp::now);
    Some(deadline.timestamp_millis().saturating_sub(reference.timestamp_millis()).max(0) as u64)
}

/// 响应不携带用户 UUID，必须由同一请求的 Cookie 与预期宿主身份校验绑定归属。
async fn account_response(url: &str, user_id: &str) -> Result<AccountResponse, AccountFailure> {
    let observation = SessionIdentityObservation::user_owner();
    #[cfg(test)]
    if let Some(reply) = crate::surface::PageReadFixture::<
        (String, String),
        Result<AccountResponseFixture, TransportError>,
    >::response((url.to_owned(), user_id.to_owned()))
    {
        let fixture = reply.map_err(|error| AccountFailure {
            code: error.code().to_owned(),
            transient: error != TransportError::Decode,
            retry_after_millis: None,
        })?;
        if !(200..300).contains(&fixture.status) {
            let status = fixture.status;
            let retry_after_millis = retry_after_hint(status, fixture.retry_after, fixture.date);
            let code = fixture
                .body
                .and_then(decoder::decode_error_body)
                .map_or_else(|| "invalid_response".to_owned(), |(code, _)| code);
            super::session::identity::observe_public_session_failure_observed(
                status,
                &code,
                Some(user_id),
                &observation,
            );
            return Err(AccountFailure {
                code,
                transient: is_transient_http_status(status),
                retry_after_millis,
            });
        }
        return Ok(AccountResponse::Fixture(fixture));
    }
    let response = send_request(|abort_signal| {
        Request::get(url)
            .abort_signal(abort_signal)
            .header(auction_contracts::PUBLIC_EXPECTED_USER_ID_HEADER, user_id)
            .build()
            .map_err(|_| TransportError::Network(None))
    })
    .await
    .map_err(|error| AccountFailure {
        code: error.code().to_owned(),
        transient: error != TransportError::Decode,
        retry_after_millis: None,
    })?;
    if !response.ok() {
        let status = response.status();
        let headers = response.headers();
        let retry_after = headers.get("Retry-After");
        let date = retry_after.as_ref().and_then(|_| headers.get("Date"));
        let retry_after_millis = retry_after_hint(status, retry_after.as_deref(), date.as_deref());
        let code = decoder::decode_error_code(response).await;
        super::session::identity::observe_public_session_failure_observed(
            status,
            &code,
            Some(user_id),
            &observation,
        );
        return Err(AccountFailure {
            code,
            transient: is_transient_http_status(status),
            retry_after_millis,
        });
    }
    Ok(AccountResponse::Browser(response))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::future::Future;
    use std::pin::Pin;
    use std::rc::Rc;

    use dioxus::dioxus_core::NoOpMutations;
    use dioxus::prelude::*;

    use super::{AccountResponseFixture, fetch_my_bids, fetch_my_proxy};
    use crate::api::TransportError;
    use crate::surface::PageReadFixture;

    const USER_ID: &str = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f1a2b";
    const LOT_ID: &str = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f1a2c";
    const EMPTY_BIDS_BODY: &str = r#"{"code":"ok","message":"ok","data":{"bids":[],"proxies":[],"bid_total":0,"proxy_total":0,"page":1,"bid_page":1,"proxy_page":1,"page_size":10}}"#;
    const EMPTY_PROXY_BODY: &str = r#"{"code":"ok","message":"ok","data":{"authorization":null}}"#;
    const ERROR_BODY: &str = r#"{"code":"rate_limited","message":"too fast","data":null}"#;

    type OutcomeSlot = Rc<RefCell<Option<Result<String, String>>>>;

    fn run_account_fixture(
        visible: Rc<Cell<bool>>,
        visible_on_wake: bool,
        replies: Vec<Result<AccountResponseFixture, TransportError>>,
        use_proxy: bool,
    ) -> (Result<String, String>, usize, Vec<u32>) {
        let queue = Rc::new(RefCell::new(VecDeque::from(replies)));
        let calls = Rc::new(Cell::new(0));
        let delays = Rc::new(RefCell::new(Vec::<u32>::new()));
        let outcome: OutcomeSlot = Rc::new(RefCell::new(None));

        let wire = PageReadFixture::new({
            let queue = Rc::clone(&queue);
            let calls = Rc::clone(&calls);
            move |(url, user_id): (String, String)| {
                assert_eq!(user_id, USER_ID);
                if use_proxy {
                    assert_eq!(url, format!("/api/v1/lots/{LOT_ID}/proxy-authorizations/mine"));
                } else {
                    assert_eq!(url, "/api/v1/me/bids?bid_page=1&page_size=10&proxy_page=1");
                }
                calls.set(calls.get() + 1);
                queue.borrow_mut().pop_front().expect("账户测试预置响应不足")
            }
        });
        let visibility = PageReadFixture::new({
            let visible = Rc::clone(&visible);
            move |()| visible.get()
        });
        let timer = PageReadFixture::new({
            let delays = Rc::clone(&delays);
            let visible = Rc::clone(&visible);
            move |delay: u32| -> Pin<Box<dyn Future<Output = ()>>> {
                delays.borrow_mut().push(delay);
                visible.set(visible_on_wake);
                Box::pin(std::future::ready(()))
            }
        });

        let outcome_slot = Rc::clone(&outcome);
        let mut dom = VirtualDom::new_with_props(
            |props: (bool, OutcomeSlot)| {
                let (use_proxy, outcome_slot) = props;
                use_future(move || {
                    let outcome_slot = Rc::clone(&outcome_slot);
                    async move {
                        let result = if use_proxy {
                            fetch_my_proxy(USER_ID, LOT_ID.to_owned())
                                .await
                                .map(|proxy| format!("{}", proxy.is_some()))
                        } else {
                            fetch_my_bids(USER_ID, 1, 1).await.map(|page| page.page.to_string())
                        };
                        *outcome_slot.borrow_mut() = Some(result);
                    }
                });
                rsx! {}
            },
            (use_proxy, outcome_slot),
        )
        .with_root_context(wire)
        .with_root_context(visibility)
        .with_root_context(timer);
        dom.rebuild_in_place();
        for _ in 0..8 {
            dom.process_events();
            dom.render_immediate(&mut NoOpMutations);
        }
        let result = outcome.borrow_mut().take().expect("账户异步读取应已完成");
        let recorded_delays = delays.borrow().clone();
        (result, calls.get(), recorded_delays)
    }

    fn status_reply(
        status: u16,
        retry_after: Option<&'static str>,
        date: Option<&'static str>,
        body: &'static str,
    ) -> Result<AccountResponseFixture, TransportError> {
        Ok(AccountResponseFixture { status, retry_after, date, body: Some(body) })
    }

    #[test]
    fn retries_once_for_visible_transient_failures_and_respects_retry_after() {
        for use_proxy in [false, true] {
            let success_body = if use_proxy { EMPTY_PROXY_BODY } else { EMPTY_BIDS_BODY };
            // 429 遵守 Retry-After 秒数与 HTTP 日期，500/503 与非解码传输错使用默认 1000ms 退避。
            for (first, expected_delay) in [
                (status_reply(429, Some("4"), None, ERROR_BODY), 4_000),
                (
                    status_reply(
                        429,
                        Some("Wed, 18 Nov 2026 12:00:07 GMT"),
                        Some("Wed, 18 Nov 2026 12:00:00 GMT"),
                        ERROR_BODY,
                    ),
                    7_000,
                ),
                (status_reply(429, Some("invalid"), None, ERROR_BODY), 1_000),
                (
                    status_reply(
                        500,
                        None,
                        None,
                        r#"{"code":"internal","message":"err","data":null}"#,
                    ),
                    1_000,
                ),
                (
                    status_reply(
                        503,
                        Some("9"),
                        None,
                        r#"{"code":"unavailable","message":"err","data":null}"#,
                    ),
                    1_000,
                ),
                (Err(TransportError::Network(None)), 1_000),
                (Err(TransportError::Timeout), 1_000),
            ] {
                let (result, calls, delays) = run_account_fixture(
                    Rc::new(Cell::new(true)),
                    true,
                    vec![first, status_reply(200, None, None, success_body)],
                    use_proxy,
                );
                assert!(result.is_ok(), "use_proxy={use_proxy}: {result:?}");
                assert_eq!(calls, 2);
                assert_eq!(delays, [expected_delay]);
            }
        }
    }

    #[test]
    fn never_retries_client_errors_decode_errors_excessive_retry_after_or_hidden_pages() {
        for use_proxy in [false, true] {
            for (visible, visible_on_wake, first, expected_code, expected_delays) in [
                (
                    true,
                    true,
                    status_reply(
                        401,
                        None,
                        None,
                        r#"{"code":"unauthorized","message":"no","data":null}"#,
                    ),
                    "unauthorized",
                    vec![],
                ),
                (
                    true,
                    true,
                    status_reply(
                        403,
                        None,
                        None,
                        r#"{"code":"forbidden","message":"no","data":null}"#,
                    ),
                    "forbidden",
                    vec![],
                ),
                (
                    true,
                    true,
                    status_reply(
                        404,
                        None,
                        None,
                        r#"{"code":"not_found","message":"no","data":null}"#,
                    ),
                    "not_found",
                    vec![],
                ),
                (
                    true,
                    true,
                    status_reply(
                        409,
                        None,
                        None,
                        r#"{"code":"session_changed","message":"no","data":null}"#,
                    ),
                    "session_changed",
                    vec![],
                ),
                (
                    true,
                    true,
                    status_reply(
                        422,
                        None,
                        None,
                        r#"{"code":"validation_error","message":"no","data":null}"#,
                    ),
                    "validation_error",
                    vec![],
                ),
                (true, true, Err(TransportError::Decode), "invalid_response", vec![]),
                (
                    true,
                    true,
                    status_reply(
                        200,
                        None,
                        None,
                        r#"{"code":"ok","message":"ok","data":{"unexpected":true}}"#,
                    ),
                    "invalid_response",
                    vec![],
                ),
                (
                    true,
                    true,
                    status_reply(429, Some("61"), None, ERROR_BODY),
                    "rate_limited",
                    vec![],
                ),
                (
                    false,
                    false,
                    status_reply(
                        503,
                        None,
                        None,
                        r#"{"code":"unavailable","message":"err","data":null}"#,
                    ),
                    "unavailable",
                    vec![],
                ),
                (
                    true,
                    false,
                    status_reply(429, Some("4"), None, ERROR_BODY),
                    "rate_limited",
                    vec![4_000],
                ),
            ] {
                let (result, calls, delays) = run_account_fixture(
                    Rc::new(Cell::new(visible)),
                    visible_on_wake,
                    vec![first],
                    use_proxy,
                );
                assert_eq!(result, Err(expected_code.to_owned()), "use_proxy={use_proxy}");
                assert_eq!(calls, 1);
                assert_eq!(delays, expected_delays);
            }
        }
    }
}
