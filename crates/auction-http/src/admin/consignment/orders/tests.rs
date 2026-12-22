//! Admin 订单 recheck / resolve 处理器的进程内 HTTP 测试：认证先于业务、动作闭集、回执按处置分形、
//! 确定拒绝的状态码、回执与请求不符按结果未知失败关闭；证据读取的附加投影只在显式请求时输出。端口是内存假实现，不连数据库。

use std::sync::{Arc, Mutex};

use auction_application::consignment::{
    AdminOrder, AdminOrderQuery, AdminOrderRead, ConsignmentError, ConsignmentFuture,
    DepositBusinessRejection, ListingPageWindow, ListingReadPage, OrderAdminService,
    OrderAdminStore, OrderEvidence, OrderResolveAction, OrderResolveReceipt, RecheckOrderCommand,
    RecheckOrderReceipt, ResolveOrderCommand,
};
use auction_domain::CommandId;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{mount, mount_writes};
use crate::admin::consignment::tests::sessions::{
    admin_request, json_body, placeholder_state, send,
};

const CONTRACT: Uuid = fixture_uuid(0x10);
const EVIDENCE: Uuid = fixture_uuid(0x13);
const COMMAND: Uuid = fixture_uuid(0x20);

const fn fixture_uuid(suffix: u128) -> Uuid {
    Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0000 + suffix)
}

/// 假端口的行为：成功、确定拒绝，或回执与请求不符。
#[derive(Clone, Copy)]
enum Mode {
    Succeed,
    Reject(DepositBusinessRejection),
    WrongCommand,
}

struct FakeOrders {
    calls: Mutex<usize>,
    mode: Mutex<Mode>,
}

impl FakeOrders {
    fn new(mode: Mode) -> Self {
        Self { calls: Mutex::new(0), mode: Mutex::new(mode) }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().expect("端口状态")
    }

    fn set(&self, mode: Mode) {
        *self.mode.lock().expect("端口状态") = mode;
    }

    fn receipt_command(&self, command: CommandId) -> Result<CommandId, ConsignmentError> {
        *self.calls.lock().expect("端口状态") += 1;
        match *self.mode.lock().expect("端口状态") {
            Mode::Succeed => Ok(command),
            Mode::Reject(rejection) => Err(ConsignmentError::Deposit(rejection)),
            Mode::WrongCommand => Ok(CommandId::from_uuid(fixture_uuid(0x2f))),
        }
    }
}

impl OrderAdminStore for FakeOrders {
    fn recheck_order(
        &self,
        command: RecheckOrderCommand,
    ) -> ConsignmentFuture<'_, RecheckOrderReceipt> {
        let result =
            self.receipt_command(command.command_id).map(|command_id| RecheckOrderReceipt {
                command_id,
                contract_id: command.contract_id,
                contract_version: command.expected_version,
                work_id: fixture_uuid(0x40),
            });
        Box::pin(async move { result })
    }

    fn resolve_order(
        &self,
        command: ResolveOrderCommand,
    ) -> ConsignmentFuture<'_, OrderResolveReceipt> {
        let result = self.receipt_command(command.command_id).map(|command_id| {
            if command.action == OrderResolveAction::RedispatchOriginal {
                OrderResolveReceipt::RedispatchQueued {
                    command_id,
                    contract_id: command.contract_id,
                    contract_version: command.expected_version,
                    dispatch_id: fixture_uuid(0x41),
                }
            } else {
                OrderResolveReceipt::ResolutionRecorded {
                    command_id,
                    contract_id: command.contract_id,
                    contract_version: command.expected_version + 1,
                    action: command.action,
                    resolution_id: fixture_uuid(0x42),
                }
            }
        });
        Box::pin(async move { result })
    }
}

fn setup(port: &Arc<FakeOrders>) -> Router {
    let service = Arc::new(OrderAdminService::new(port.clone()));
    mount_writes(Router::new()).with_state(placeholder_state().with_order_writes(Some(service)))
}

fn path(operation: &str) -> String {
    format!("/api/v2/admin/consignment/orders/{CONTRACT}/{operation}")
}

fn resolve_body(action: &str) -> Value {
    json!({
        "command_id": COMMAND, "expected_version": 3,
        "action": action, "evidence_id": EVIDENCE,
    })
}

fn post(operation: &str, body: &Value, authenticated: bool) -> Request<Body> {
    admin_request(Method::POST, &path(operation), Body::from(body.to_string()), authenticated)
}

fn sorted_keys(reply: &Value) -> Vec<&str> {
    let mut keys: Vec<_> =
        reply["data"].as_object().expect("回执对象").keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

/// 非 Admin 得 401，且从不触达端口（认证先于业务）。
#[tokio::test]
async fn unauthenticated_order_writes_never_reach_the_port() {
    let port = Arc::new(FakeOrders::new(Mode::Succeed));
    let app = setup(&port);
    for (operation, body) in [
        ("recheck", json!({ "command_id": COMMAND, "expected_version": 3 })),
        ("resolve", resolve_body("refund_lost")),
    ] {
        let reply =
            json_body(send(&app, post(operation, &body, false)).await, StatusCode::UNAUTHORIZED)
                .await;
        assert_eq!(reply["code"], "unauthenticated", "{operation}");
    }
    assert_eq!(port.calls(), 0);
}

/// 动作是闭集：未知动作与金额 / 收件人字段整体拒绝且不触达端口；闭集动作按处置分形——
/// 处置记录 200 带动作与 resolution_id，补寄 202 只带 dispatch_id、不带动作。
#[tokio::test]
async fn resolve_accepts_only_the_closed_action_set_and_maps_receipts_by_disposition() {
    let port = Arc::new(FakeOrders::new(Mode::Succeed));
    let app = setup(&port);
    for bad in ["refund", "REFUND_LOST", "refund_all", "payout"] {
        let reply = send(&app, post("resolve", &resolve_body(bad), true)).await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
    for extra in ["amount", "recipient"] {
        let mut body = resolve_body("refund_lost");
        body[extra] = json!(1);
        let reply = send(&app, post("resolve", &body, true)).await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST, "{extra}");
    }
    assert_eq!(port.calls(), 0);

    let recorded = json_body(
        send(&app, post("resolve", &resolve_body("refund_lost"), true)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        sorted_keys(&recorded),
        [
            "action",
            "command_id",
            "contract_id",
            "contract_version",
            "disposition",
            "operation",
            "resolution_id",
            "schema_version",
        ]
    );
    assert_eq!(recorded["data"]["disposition"], "resolution_recorded");
    assert_eq!(recorded["data"]["contract_version"], 4);

    let queued = json_body(
        send(&app, post("resolve", &resolve_body("redispatch_original"), true)).await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(
        sorted_keys(&queued),
        [
            "command_id",
            "contract_id",
            "contract_version",
            "dispatch_id",
            "disposition",
            "operation",
            "schema_version",
        ]
    );
    assert_eq!(queued["data"]["disposition"], "redispatch_queued");
}

/// 确定拒绝的码与状态：相反付款 409、动作不允许 403、版本落后 409；recheck 202 回执只含合同、版本与工作 ID。
#[tokio::test]
async fn rejections_keep_their_codes_and_recheck_returns_the_queued_work() {
    let port =
        Arc::new(FakeOrders::new(Mode::Reject(DepositBusinessRejection::OppositePaymentOpen)));
    let app = setup(&port);
    let error = json_body(
        send(&app, post("resolve", &resolve_body("refund_lost"), true)).await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(error["code"], "opposite_payment_open");
    port.set(Mode::Reject(DepositBusinessRejection::ActionNotAllowed));
    let error = json_body(
        send(&app, post("resolve", &resolve_body("cancel_unpaid"), true)).await,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(error["code"], "action_not_allowed");
    port.set(Mode::Reject(DepositBusinessRejection::StaleVersion));
    let recheck = json!({ "command_id": COMMAND, "expected_version": 3 });
    let error =
        json_body(send(&app, post("recheck", &recheck, true)).await, StatusCode::CONFLICT).await;
    assert_eq!(error["code"], "stale_version");

    port.set(Mode::Succeed);
    let queued =
        json_body(send(&app, post("recheck", &recheck, true)).await, StatusCode::ACCEPTED).await;
    assert_eq!(
        sorted_keys(&queued),
        [
            "command_id",
            "contract_id",
            "contract_version",
            "disposition",
            "operation",
            "schema_version",
            "work_id",
        ]
    );
    assert_eq!(queued["data"]["disposition"], "recheck_queued");
}

/// 回执的命令 ID 与请求不符：写结果无法确认，按结果未知失败关闭，只能原样重试。
#[tokio::test]
async fn a_receipt_for_another_command_is_an_unknown_outcome() {
    let port = Arc::new(FakeOrders::new(Mode::WrongCommand));
    let app = setup(&port);
    let error = json_body(
        send(&app, post("resolve", &resolve_body("refund_lost"), true)).await,
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert_eq!(error["code"], "outcome_unknown");
}

/// 只提供证据读取的假端口：固定一条已消费并处置的原件腿退件接管。
struct FakeEvidence;

impl AdminOrderRead for FakeEvidence {
    fn list_admin_orders(
        &self,
        _query: AdminOrderQuery,
    ) -> ConsignmentFuture<'_, ListingReadPage<AdminOrder>> {
        Box::pin(async { Err(ConsignmentError::Unavailable) })
    }

    fn admin_order(&self, _contract_id: Uuid) -> ConsignmentFuture<'_, Option<AdminOrder>> {
        Box::pin(async { Ok(None) })
    }

    fn order_evidence(
        &self,
        _contract_id: Uuid,
        window: ListingPageWindow,
    ) -> ConsignmentFuture<'_, Option<ListingReadPage<OrderEvidence>>> {
        let item = OrderEvidence::ReturnTake {
            intake_id: fixture_uuid(0x50),
            work_id: fixture_uuid(0x51),
            original_round_id: fixture_uuid(0x52),
            fence: Some(1),
            state: "consumed",
            leg: "original",
            consumption_id: Some(fixture_uuid(0x53)),
            disposition_id: Some(fixture_uuid(0x54)),
        };
        Box::pin(async move { Ok(Some(ListingReadPage { items: vec![item], total: 1, window })) })
    }
}

/// 已发布的缺省证据响应保持原字段集合（旧页面按闭集解码）；只有精确的 `include=return_evidence`
/// 附带资产腿与依据 ID，其他取值与重复出现为 400 `invalid_query`。
#[tokio::test]
async fn return_evidence_is_projected_only_on_explicit_request() {
    let app = mount(Router::new())
        .with_state(placeholder_state().with_orders(Some(Arc::new(FakeEvidence))));
    let get = |query: &str| {
        let uri = format!("{}{query}", path("evidence"));
        admin_request(Method::GET, &uri, Body::empty(), true)
    };
    let mut published = json!({
        "kind": "return_take",
        "intake_id": fixture_uuid(0x50),
        "work_id": fixture_uuid(0x51),
        "original_round_id": fixture_uuid(0x52),
        "fence": 1,
        "state": "consumed",
    });
    let reply = json_body(send(&app, get("?page=1")).await, StatusCode::OK).await;
    assert_eq!(reply["data"]["items"], json!([published]));

    published["return_evidence"] = json!({
        "leg": "original",
        "consumption_id": fixture_uuid(0x53),
        "disposition_id": fixture_uuid(0x54),
    });
    let reply = json_body(send(&app, get("?include=return_evidence")).await, StatusCode::OK).await;
    assert_eq!(reply["data"]["items"], json!([published]));

    for query in [
        "?include=",
        "?include=RETURN_EVIDENCE",
        "?include=return_evidence,leg",
        "?include=return_evidence&include=return_evidence",
    ] {
        let reply = json_body(send(&app, get(query)).await, StatusCode::BAD_REQUEST).await;
        assert_eq!(reply["code"], "invalid_query", "{query}");
    }
}
