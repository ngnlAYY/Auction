use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    middleware,
    routing::get,
};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tower::ServiceExt;

use super::ReadFlights;
use crate::middleware::security::{AnonymousReadGate, HttpSecurityOptions, PublicHttpSecurity};

/// 处理器替身：记录进入次数，每次放行一个许可才返回。
struct Probe {
    calls: AtomicUsize,
    release: Semaphore,
    status: StatusCode,
}

impl Probe {
    fn new(status: StatusCode) -> Arc<Self> {
        Arc::new(Self { calls: AtomicUsize::new(0), release: Semaphore::new(0), status })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

async fn serve(probe: Arc<Probe>) -> (StatusCode, String) {
    let call = probe.calls.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(permit) = probe.release.acquire().await {
        permit.forget();
    }
    (probe.status, call.to_string())
}

/// 单个读许可：跟随者若占用许可，下列并发用例就会出现 `429`。
fn gate() -> AnonymousReadGate {
    PublicHttpSecurity::new(HttpSecurityOptions {
        cookie_secure: false,
        origins_enabled: false,
        allowed_origins: &[],
        login_limit: 10,
        mutation_limit: 60,
        anonymous_read_limit: 100,
        anonymous_read_concurrency: 1,
        rate_limit_window: Duration::from_secs(60),
        request_timeout: Duration::from_secs(15),
        trusted_proxy_cidrs: &[],
        trusted_unix_proxy: false,
    })
    .expect("valid security options")
    .anonymous_read_gate()
}

fn app(flights: &ReadFlights, probe: &Arc<Probe>) -> Router {
    let probe = Arc::clone(probe);
    Router::new()
        .route("/read", get(move || serve(Arc::clone(&probe))))
        .route_layer(middleware::from_fn_with_state(flights.clone(), super::enforce))
}

fn send(app: &Router) -> JoinHandle<(StatusCode, String)> {
    let app = app.clone();
    tokio::spawn(async move {
        let request = Request::builder().uri("/read").body(Body::empty()).expect("request");
        let response = app.oneshot(request).await.expect("response");
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.expect("body");
        (status, String::from_utf8_lossy(&body).into_owned())
    })
}

/// 让出执行权直到条件成立；单线程测试运行时下各任务按固定顺序推进。
async fn until(condition: impl Fn() -> bool) {
    for _ in 0..1000 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("condition not reached");
}

fn holders(flights: &ReadFlights) -> usize {
    flights.table().get("/read").map_or(0, |entry| entry.holders)
}

/// 依次发出领头请求与两个跟随者，返回时领头者在处理器内、跟随者在队列中。
async fn queued(
    app: &Router,
    flights: &ReadFlights,
    probe: &Probe,
) -> [JoinHandle<(StatusCode, String)>; 3] {
    let first = send(app);
    until(|| probe.calls() == 1).await;
    let second = send(app);
    until(|| holders(flights) == 2).await;
    let third = send(app);
    until(|| holders(flights) == 3).await;
    [first, second, third]
}

/// 迟到者不复用开始得更早的结果，只合并到它们到达之后开始的下一轮；槽位随后删除。
#[tokio::test]
async fn followers_share_only_a_computation_started_after_they_arrived() {
    let flights = ReadFlights::new(gate());
    let probe = Probe::new(StatusCode::OK);
    let app = app(&flights, &probe);
    let [first, second, third] = queued(&app, &flights, &probe).await;

    probe.release.add_permits(1);
    until(|| probe.calls() == 2).await;
    probe.release.add_permits(1);

    assert_eq!(first.await.expect("first"), (StatusCode::OK, "1".to_owned()));
    assert_eq!(second.await.expect("second"), (StatusCode::OK, "2".to_owned()));
    assert_eq!(third.await.expect("third"), (StatusCode::OK, "2".to_owned()));
    assert_eq!(probe.calls(), 2);
    assert!(flights.table().is_empty());
}

/// 领头请求被取消不留下结果，跟随者自行计算。
#[tokio::test]
async fn cancelled_leader_leaves_followers_to_compute() {
    let flights = ReadFlights::new(gate());
    let probe = Probe::new(StatusCode::OK);
    let app = app(&flights, &probe);
    let [first, second, third] = queued(&app, &flights, &probe).await;

    first.abort();
    assert!(first.await.expect_err("aborted").is_cancelled());
    until(|| probe.calls() == 2).await;
    probe.release.add_permits(1);

    assert_eq!(second.await.expect("second"), (StatusCode::OK, "2".to_owned()));
    assert_eq!(third.await.expect("third"), (StatusCode::OK, "2".to_owned()));
    assert!(flights.table().is_empty());
}

#[tokio::test]
async fn failures_are_not_shared() {
    let flights = ReadFlights::new(gate());
    let probe = Probe::new(StatusCode::SERVICE_UNAVAILABLE);
    let app = app(&flights, &probe);
    let [first, second, third] = queued(&app, &flights, &probe).await;

    probe.release.add_permits(1);
    until(|| probe.calls() == 2).await;
    probe.release.add_permits(1);
    // 第二个跟随者放开队列后自行计算。
    until(|| probe.calls() == 3).await;
    probe.release.add_permits(1);

    for (flight, body) in [(first, "1"), (second, "2"), (third, "3")] {
        assert_eq!(
            flight.await.expect("flight"),
            (StatusCode::SERVICE_UNAVAILABLE, body.to_owned())
        );
    }
    assert!(flights.table().is_empty());
}

#[tokio::test]
async fn saturated_read_gate_rejects_the_computing_request() {
    let gate = gate();
    let held = gate.try_acquire().expect("held permit");
    let flights = ReadFlights::new(gate);
    let probe = Probe::new(StatusCode::OK);

    let (status, body) = send(&app(&flights, &probe)).await.expect("response");
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body.contains("read_busy"));
    assert_eq!(probe.calls(), 0);
    assert!(flights.table().is_empty());
    drop(held);
}
