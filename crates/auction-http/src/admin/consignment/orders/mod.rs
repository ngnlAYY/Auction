//! Admin 订单列表、详情与证据分页处理器。
//!
//! 认证沿用既有 Admin 会话守卫；读取不受寄售开关影响。Admin 同时看到买卖双方与完整金额，响应只含
//! ID、阶段码、金额、摘要与时刻，不含预约码、装备 key 与原信正文（不变量 7）。读写路由都由
//! `server/surfaces.rs` 的 Admin 路由表经 `mount` 与 `mount_writes` 接入。
//!
//! 子模块 `recheck` 与 `resolve` 提供两个 Admin 写命令（`mount_writes`），`evidence_recovery` 映射恢复段证据。

use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    AdminOrder, AdminOrderQuery, AdminOrderRead, ConsignmentError, ListingBusinessRejection,
    ListingPageWindow, ListingReadPage, OrderAdminService, OrderEvidence,
};
use auction_application::core::diagnostics::SafeErrorKind;
use auction_contracts::{
    AdminOrderV2, ListingPage, OrderEvidenceItemV2, OrderEvidencePageV2, OrderKindV2,
    ReturnEvidenceV2,
};
use auction_domain::UserId;
use auction_domain::World;
use auction_domain::consignment::{OrderKind, OrderState};
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Uri};
use axum::middleware;
use axum::response::Response;

use super::AdminConsignmentState;
use super::boundary::{deposit_error as error, ok};
use super::input::{decimal, filter};
use crate::diagnostics;
use crate::errors::Reject;
use crate::errors::consignment::{invalid_query, unavailable};
use crate::mapping::wire_code;
use crate::middleware::method_strict::{get, post};
use crate::middleware::response_cache;
use crate::query::{parse_canonical_uuid, parse_query};
use crate::session::authenticated_admin_session;

mod evidence_recovery;
mod recheck;
mod resolve;
#[cfg(test)]
mod tests;

const READ_TIMEOUT: Duration = Duration::from_secs(2);
const LIST_KEYS: [&str; 4] = ["world", "state", "page", "page_size"];
const EVIDENCE_KEYS: [&str; 3] = ["page", "page_size", "include"];

/// 全部订单态，用于把查询串里的线协议码解码回领域类型。
const ORDER_STATES: [OrderState; 8] = [
    OrderState::AwaitingPayment,
    OrderState::AwaitingHandoff,
    OrderState::AwaitingPayout,
    OrderState::Refunding,
    OrderState::Withdrawing,
    OrderState::Completed,
    OrderState::Cancelled,
    OrderState::Reconcile,
];

/// Admin 订单读取的已装配能力。
#[derive(Clone, Default)]
pub struct AdminOrderCapabilities {
    /// 订单列表、详情与证据读端口；缺失时返回 503。
    pub read: Option<Arc<dyn AdminOrderRead>>,
}

/// Admin 订单路由需要的会话状态与订单读能力。
pub(crate) trait AdminOrderReadState: AdminConsignmentState {
    /// 当前装配为此进程提供的订单读能力。
    fn orders(&self) -> &AdminOrderCapabilities;
}

/// Admin 订单写命令（recheck 与 resolve）的已装配能力。
#[derive(Clone, Default)]
pub struct AdminOrderWriteCapabilities {
    /// 订单复核与处置用例；缺失时返回 503。
    pub admin: Option<Arc<OrderAdminService>>,
}

/// Admin 订单写路由需要的会话状态与订单写能力。
pub(crate) trait AdminOrderWriteState: AdminConsignmentState {
    /// 当前装配为此进程提供的订单写能力。
    fn order_writes(&self) -> &AdminOrderWriteCapabilities;
}

/// 向 Admin 路由器追加 recheck 与 resolve 两条写路径；认证、Origin、CSRF 与正文上限沿用既有 Admin 边界。
pub(crate) fn mount_writes<S: AdminOrderWriteState>(router: Router<S>) -> Router<S> {
    let routes = Router::new()
        .route(
            "/api/v2/admin/consignment/orders/{contract_id}/recheck",
            post(recheck::recheck::<S>),
        )
        .route(
            "/api/v2/admin/consignment/orders/{contract_id}/resolve",
            post(resolve::resolve::<S>),
        )
        .route_layer(middleware::from_fn(response_cache::no_store));
    router.merge(routes)
}

/// 向 Admin 路由器追加三条订单读取路径。
pub(crate) fn mount<S: AdminOrderReadState>(router: Router<S>) -> Router<S> {
    let routes = Router::new()
        .route("/api/v2/admin/consignment/orders", get(list::<S>))
        .route("/api/v2/admin/consignment/orders/{contract_id}", get(detail::<S>))
        .route("/api/v2/admin/consignment/orders/{contract_id}/evidence", get(evidence::<S>))
        .route_layer(middleware::from_fn(response_cache::no_store));
    router.merge(routes)
}

fn window(
    query: &std::collections::BTreeMap<&str, String>,
) -> Result<ListingPageWindow, ConsignmentError> {
    let optional = |key| query.get(key).map(String::as_str);
    ListingPageWindow::new(
        optional("page").map(decimal).transpose()?,
        optional("page_size").map(decimal).transpose()?,
    )
}

fn list_query(uri: &Uri) -> Result<AdminOrderQuery, ConsignmentError> {
    let query = parse_query(uri, &LIST_KEYS).map_err(invalid_query)?;
    let state = query
        .get("state")
        .map(|raw| {
            ORDER_STATES
                .into_iter()
                .find(|state| state.as_str() == raw)
                .ok_or(ConsignmentError::InvalidQuery)
        })
        .transpose()?;
    Ok(AdminOrderQuery {
        window: window(&query)?,
        world: filter::<World>(query.get("world").map(String::as_str))?,
        state,
    })
}

fn contract_target<'a>(
    uri: &Uri,
    path: Result<Path<String>, PathRejection>,
    allowed: &[&'a str],
) -> Result<(uuid::Uuid, std::collections::BTreeMap<&'a str, String>), ConsignmentError> {
    if uri.path().contains('%') {
        return Err(ConsignmentError::InvalidListingId);
    }
    let Ok(Path(value)) = path else {
        return Err(ConsignmentError::InvalidListingId);
    };
    let contract_id = parse_canonical_uuid(&value).ok_or(ConsignmentError::InvalidListingId)?;
    let query = parse_query(uri, allowed).map_err(invalid_query)?;
    Ok((contract_id, query))
}

/// 订单只读查询统一限时；读取失败与超时只记安全类别，一律按依赖不可用返回。
async fn timed_read<T, E>(
    read: impl Future<Output = Result<T, E>>,
    error_phase: &'static str,
    timeout_phase: &'static str,
) -> Result<T, ConsignmentError> {
    match tokio::time::timeout(READ_TIMEOUT, read).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(failure)) => {
            diagnostics::warn_plain(
                "admin_consignment",
                error_phase,
                diagnostics::repository_kind(&failure),
            );
            Err(ConsignmentError::Unavailable)
        }
        Err(elapsed) => {
            diagnostics::warn_plain(
                "admin_consignment",
                timeout_phase,
                diagnostics::timeout_kind(&elapsed),
            );
            Err(ConsignmentError::Unavailable)
        }
    }
}

/// 查询全部订单；寄售开关不阻断认证后的查询。
pub(super) async fn list<S: AdminOrderReadState>(
    State(state): State<S>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Reject> {
    authenticated_admin_session(state.admin_state(), &headers).await?;
    let query = list_query(&uri).map_err(|failure| error(&headers, failure))?;
    let port = state
        .orders()
        .read
        .as_deref()
        .ok_or_else(|| error(&headers, ConsignmentError::Unavailable))?;
    let result =
        timed_read(port.list_admin_orders(query), "orders_list_error", "orders_list_timeout")
            .await
            .and_then(|page| order_page(page, query.window));
    Ok(result
        .and_then(|page| ok("订单列表已加载", page))
        .unwrap_or_else(|failure| error(&headers, failure)))
}

/// 订单详情；不存在统一 404。
pub(super) async fn detail<S: AdminOrderReadState>(
    State(state): State<S>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Reject> {
    authenticated_admin_session(state.admin_state(), &headers).await?;
    let contract_id =
        contract_target(&uri, path, &[]).map_err(|failure| error(&headers, failure))?.0;
    let port = state
        .orders()
        .read
        .as_deref()
        .ok_or_else(|| error(&headers, ConsignmentError::Unavailable))?;
    let result =
        timed_read(port.admin_order(contract_id), "order_detail_error", "order_detail_timeout")
            .await
            .and_then(|order| match order {
                Some(order) if order.core.contract_id == contract_id => order_dto(&order),
                Some(_) => {
                    diagnostics::warn_plain(
                        "admin_consignment",
                        "order_detail_mismatch",
                        SafeErrorKind::DEPENDENCY_MISMATCH,
                    );
                    Err(ConsignmentError::Unavailable)
                }
                None => Err(ListingBusinessRejection::ListingNotFound.into()),
            });
    Ok(result
        .and_then(|order| ok("订单详情已加载", order))
        .unwrap_or_else(|failure| error(&headers, failure)))
}

/// 证据的附加投影：只有精确的 `include=return_evidence` 才输出退件条目的腿与依据 ID；已发布的缺省
/// 响应保持字段闭集，已打开的旧页面照常解码。其他取值一律拒绝，不静默退回缺省投影。
fn includes_return_evidence(
    query: &std::collections::BTreeMap<&str, String>,
) -> Result<bool, ConsignmentError> {
    match query.get("include").map(String::as_str) {
        None => Ok(false),
        Some("return_evidence") => Ok(true),
        Some(_) => Err(ConsignmentError::InvalidQuery),
    }
}

/// 订单证据分页；订单不存在统一 404。
pub(super) async fn evidence<S: AdminOrderReadState>(
    State(state): State<S>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Reject> {
    authenticated_admin_session(state.admin_state(), &headers).await?;
    let (contract_id, query) =
        contract_target(&uri, path, &EVIDENCE_KEYS).map_err(|failure| error(&headers, failure))?;
    let window = window(&query).map_err(|failure| error(&headers, failure))?;
    let return_evidence =
        includes_return_evidence(&query).map_err(|failure| error(&headers, failure))?;
    let port = state
        .orders()
        .read
        .as_deref()
        .ok_or_else(|| error(&headers, ConsignmentError::Unavailable))?;
    let result = timed_read(
        port.order_evidence(contract_id, window),
        "order_evidence_error",
        "order_evidence_timeout",
    )
    .await
    .and_then(|page| page.ok_or_else(|| ListingBusinessRejection::ListingNotFound.into()))
    .and_then(|page| evidence_page(page, window, return_evidence));
    Ok(result
        .and_then(|page| ok("订单证据已加载", page))
        .unwrap_or_else(|failure| error(&headers, failure)))
}

fn page_of<T, U>(
    page: ListingReadPage<T>,
    requested: ListingPageWindow,
    map: impl FnMut(T) -> Result<U, ConsignmentError>,
) -> Result<ListingPage<U>, ConsignmentError> {
    if page.window != requested {
        return Err(ConsignmentError::Unavailable);
    }
    Ok(ListingPage {
        items: page.items.into_iter().map(map).collect::<Result<_, _>>()?,
        total: i64::try_from(page.total).map_err(unavailable)?,
        page: i64::from(requested.page()),
        page_size: i64::from(requested.page_size()),
    })
}

fn order_page(
    page: ListingReadPage<AdminOrder>,
    requested: ListingPageWindow,
) -> Result<ListingPage<AdminOrderV2>, ConsignmentError> {
    page_of(page, requested, |order| order_dto(&order))
}

fn evidence_page(
    page: ListingReadPage<OrderEvidence>,
    requested: ListingPageWindow,
    return_evidence: bool,
) -> Result<OrderEvidencePageV2, ConsignmentError> {
    page_of(page, requested, |item| evidence_dto(item, return_evidence))
}

fn order_dto(order: &AdminOrder) -> Result<AdminOrderV2, ConsignmentError> {
    let core = &order.core;
    let stages = core.stages;
    Ok(AdminOrderV2 {
        contract_id: core.contract_id,
        kind: match core.kind {
            OrderKind::Sale => OrderKindV2::Sale,
            OrderKind::Withdrawal => OrderKindV2::Withdrawal,
        },
        listing_id: core.listing_id,
        equipment_id: core.equipment_id,
        world: wire_code(core.world.as_str())?,
        order_state: wire_code(stages.order_state.as_str())?,
        delivery_stage: wire_code(stages.delivery.as_str())?,
        payment_stage: wire_code(stages.payment.as_str())?,
        payout_stage: wire_code(stages.payout.as_str())?,
        refund_stage: wire_code(stages.refund.as_str())?,
        version: i64::try_from(core.version).map_err(unavailable)?,
        price: core
            .price
            .map(|price| {
                auction_contracts::ListingPrice::new(price.value())
                    .ok_or(ConsignmentError::Unavailable)
            })
            .transpose()?,
        deadline_at: core.deadline_at,
        fee: core.fee,
        seller_amount: core.seller_amount,
        buyer_user_id: order.buyer_user_id.map(UserId::as_uuid),
        buyer_name: order.buyer_name.clone(),
        seller_user_id: order.seller_user_id.as_uuid(),
        seller_name: order.seller_name.clone(),
        updated_at: core.updated_at,
    })
}

fn positive(value: u64) -> Result<i64, ConsignmentError> {
    i64::try_from(value).map_err(unavailable)
}

fn evidence_dto(
    item: OrderEvidence,
    include_return_evidence: bool,
) -> Result<OrderEvidenceItemV2, ConsignmentError> {
    Ok(match item {
        OrderEvidence::Round { round_id, round_number, leg, delivery_stage, created_at } => {
            OrderEvidenceItemV2::Round {
                round_id,
                round_number: i64::from(round_number),
                leg: wire_code(leg)?,
                delivery_stage: wire_code(delivery_stage)?,
                created_at,
            }
        }
        OrderEvidence::Attempt { attempt_id, round_id, fence, write_started, delivery_stage } => {
            OrderEvidenceItemV2::Attempt {
                attempt_id,
                round_id,
                fence: positive(fence)?,
                write_started,
                delivery_stage: wire_code(delivery_stage)?,
            }
        }
        OrderEvidence::ReturnTake {
            intake_id,
            work_id,
            original_round_id,
            fence,
            state,
            leg,
            consumption_id,
            disposition_id,
        } => OrderEvidenceItemV2::ReturnTake {
            intake_id,
            work_id,
            original_round_id,
            fence: fence.map(positive).transpose()?,
            state: wire_code(state)?,
            return_evidence: if include_return_evidence {
                Some(ReturnEvidenceV2 { leg: wire_code(leg)?, consumption_id, disposition_id })
            } else {
                None
            },
        },
        OrderEvidence::Observation {
            observation_id,
            category,
            conclusion,
            digest,
            observed_at,
        } => OrderEvidenceItemV2::Observation {
            observation_id,
            category: wire_code(category)?,
            conclusion: wire_code(conclusion)?,
            digest,
            observed_at,
        },
        OrderEvidence::CashUse { purpose, state, amount } => OrderEvidenceItemV2::CashUse {
            purpose: wire_code(purpose)?,
            state: wire_code(state)?,
            amount,
        },
        OrderEvidence::Blocker { blocker, since, resolved } => {
            OrderEvidenceItemV2::Blocker { blocker: wire_code(blocker)?, since, resolved }
        }
        recovery @ (OrderEvidence::Closure { .. }
        | OrderEvidence::Resolution { .. }
        | OrderEvidence::Recheck { .. }) => evidence_recovery::recovery_dto(recovery)?,
    })
}
