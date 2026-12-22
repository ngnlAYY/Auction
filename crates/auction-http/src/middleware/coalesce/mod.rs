//! 公开目录读取按 URI 合并在途计算：同一 `path?query` 的并发 GET 排队，只有实际计算者持有匿名
//! 读并发许可。
//!
//! 零缓存时效：跟随者只复用**在它到达之后才开始**的计算结果，读到的数据不早于自行查询。同一
//! URI 的一轮并发因此固定至多两次计算。只共享正文大小已知且不超过上限的 2xx；失败各自执行
//! （跟随者放开队列后并行计算，仍受读闸门约束）。领头请求被取消时不写入任何结果，下一个跟随者
//! 自行计算。条件请求与 ETag 在本层之外按请求处理，来源限流也在本层之外对每个请求生效。
//!
//! 不变量：挂载本层的路由，响应只由路径与查询决定，**不得读取请求头、Cookie 或来源地址**。
//! 已逐一核对公开目录组的处理器只提取 `State`、`Path` 与 `Uri`：`list_worlds`、
//! `registration::get`、`feedback::policy`、`rules::get`、`rules::get_about`、`blacklist::list`、
//! `compensation::{pool, movements, lots}`、`list_auctions`、`list_auctions_v2`、`current_auction`、
//! `auction_summary`、`list_lots`、`lot_detail`、`list_bid_log`、`fulfillment::list`、
//! `list_price_history`。向该组新增路由前须同样核对。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use axum::{
    body::{Body, Bytes, HttpBody, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, uri::PathAndQuery},
    middleware::Next,
    response::Response,
};

use super::read_gate;
use super::response_cache::{MAX_ETAG_BODY_BYTES, unreadable_body};
use super::security::AnonymousReadGate;

/// 一次成功计算的可复制副本。
#[derive(Clone)]
struct Shared {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Shared {
    fn response(self) -> Response {
        let mut response = Response::new(Body::from(self.body));
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers;
        response
    }
}

/// 最近一次完成的计算；`shared` 为 `None` 表示结果不可共享。
struct Outcome {
    started: Instant,
    shared: Option<Shared>,
}

type Slot = Arc<tokio::sync::Mutex<Option<Outcome>>>;

/// 在途槽位与当前持有它的请求数；归零即从表中删除，不留常驻结果。
#[derive(Default)]
struct Entry {
    slot: Slot,
    holders: usize,
}

/// 公开目录路由组共用的在途计算表与读闸门句柄。
#[derive(Clone)]
pub(crate) struct ReadFlights {
    gate: AnonymousReadGate,
    table: Arc<Mutex<HashMap<String, Entry>>>,
}

impl ReadFlights {
    pub(crate) fn new(gate: AnonymousReadGate) -> Self {
        Self { gate, table: Arc::default() }
    }

    fn table(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        // 临界区只有表项增删与计数，中途不会留下半成品，中毒后继续使用是安全的。
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn join(&self, key: String) -> Flight<'_> {
        let slot = {
            let mut table = self.table();
            let entry = table.entry(key.clone()).or_default();
            entry.holders += 1;
            Arc::clone(&entry.slot)
        };
        Flight { flights: self, key, slot }
    }
}

/// 一个请求对槽位的持有；随请求完成或取消释放。
struct Flight<'a> {
    flights: &'a ReadFlights,
    key: String,
    slot: Slot,
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut table = self.flights.table();
        if let Some(entry) = table.get_mut(&self.key) {
            entry.holders -= 1;
            if entry.holders == 0 {
                table.remove(&self.key);
            }
        }
    }
}

/// 复用在本请求到达之后开始的计算结果；没有可复用结果时取得读许可自行计算。
pub(crate) async fn enforce(
    State(flights): State<ReadFlights>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() != Method::GET {
        return gated(&flights.gate, request, next).await;
    }
    let arrived = Instant::now();
    let uri = request.uri();
    let key = uri.path_and_query().map_or_else(|| uri.path(), PathAndQuery::as_str).to_owned();
    let flight = flights.join(key);
    // tokio 互斥按到达顺序放行：领头者完成后，排在最前的迟到者开始下一轮，其后的请求复用它。
    let mut last = flight.slot.lock().await;
    let reusable =
        last.as_ref().filter(|last| last.started > arrived).map(|last| last.shared.clone());
    match reusable {
        Some(Some(shared)) => return shared.response(),
        Some(None) => {
            drop(last);
            return gated(&flights.gate, request, next).await;
        }
        None => {}
    }
    // 声明在队列锁之后，因而先于它归还：下一位领头者放行时许可已经空出。
    let _permit = match read_gate::acquire(&flights.gate) {
        Ok(permit) => permit,
        Err(busy) => return *busy,
    };
    let started = Instant::now();
    let (response, shared) = capture(next.run(request).await).await;
    *last = Some(Outcome { started, shared });
    response
}

async fn gated(gate: &AnonymousReadGate, request: Request, next: Next) -> Response {
    match read_gate::acquire(gate) {
        Ok(_permit) => next.run(request).await,
        Err(busy) => *busy,
    }
}

/// 可共享的响应缓冲一次正文并留下副本；其余原样返回。
async fn capture(response: Response) -> (Response, Option<Shared>) {
    let size = response.body().size_hint().exact();
    if !response.status().is_success()
        || size.is_none_or(|bytes| bytes > MAX_ETAG_BODY_BYTES as u64)
    {
        return (response, None);
    }
    let (parts, body) = response.into_parts();
    let Ok(body) = to_bytes(body, MAX_ETAG_BODY_BYTES).await else {
        return (unreadable_body(), None);
    };
    let shared =
        Shared { status: parts.status, headers: parts.headers.clone(), body: body.clone() };
    (Response::from_parts(parts, Body::from(body)), Some(shared))
}

#[cfg(test)]
mod tests;
