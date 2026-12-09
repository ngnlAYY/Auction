//! 本人 v2 命令回执查询的离线路由测试：真实 Axum 守卫、严格 DTO 与内存账本。
//!
//! 核心规则：只认 Public 登录会话（未登录与只带受限权利 Cookie 一律 401 且端口零调用）；端口只收到
//! 会话用户，非本人与不存在同形 404；本人回执与原写响应的 `data` 逐字段相同；确定拒绝只给安全码。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use auction_application::consignment::{
    ConsignmentFuture, CustodyRelistStore, ManualRelistService, OwnedCommandReadV2, OwnedCommandV2,
    OwnedDepositDecision, PurchaseOutcome, RelistCommand, RelistReceipt,
};
use auction_domain::consignment::purchase::PurchaseRejection;
use auction_domain::consignment::{ListingPrice, ListingVersion};
use auction_domain::{CommandId, UserId};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request};
use axum::middleware;
use serde_json::{Value, json};
use uuid::Uuid;

use super::mount;
use crate::middleware::boundary::{HttpBoundary, enforce};
use crate::public::consignment::recovery;
use crate::public::consignment::tests::sessions::{
    TokenSessions, public_state, send_no_store, session_request,
};

const SELLER: Uuid = fixture_uuid(0xa1);
const OTHER: Uuid = fixture_uuid(0xc1);
const LISTING: Uuid = fixture_uuid(0x01);
const RELIST_COMMAND: Uuid = fixture_uuid(0x10);
const REJECTED_PURCHASE: Uuid = fixture_uuid(0x11);

const fn fixture_uuid(suffix: u128) -> Uuid {
    Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0000 + suffix)
}

/// 内存命令账本：重列写入与回执读取共用，按 actor 隔离；读调用记录会话用户与命令 ID。
#[derive(Default)]
struct Ledger {
    rows: Mutex<HashMap<Uuid, (Uuid, OwnedCommandV2)>>,
    reads: Mutex<Vec<(Uuid, Uuid)>>,
}

impl Ledger {
    fn with_rejected_purchase() -> Arc<Self> {
        let ledger = Self::default();
        ledger.rows.lock().expect("账本").insert(
            REJECTED_PURCHASE,
            (
                SELLER,
                OwnedCommandV2::Purchase(PurchaseOutcome::Rejected(
                    PurchaseRejection::PriceChanged,
                )),
            ),
        );
        Arc::new(ledger)
    }

    fn reads(&self) -> Vec<(Uuid, Uuid)> {
        self.reads.lock().expect("读记录").clone()
    }
}

impl CustodyRelistStore for Ledger {
    fn replay_relist(
        &self,
        _command: RelistCommand,
    ) -> ConsignmentFuture<'_, Option<RelistReceipt>> {
        Box::pin(async { Ok(None) })
    }

    fn relist(&self, command: RelistCommand) -> ConsignmentFuture<'_, RelistReceipt> {
        Box::pin(async move {
            let receipt = RelistReceipt::new(
                command.command_id,
                command.listing_id,
                ListingVersion::new(command.expected_version.value() + 1).expect("版本"),
                ListingPrice::new(101).expect("价格"),
                2,
            );
            self.rows.lock().expect("账本").insert(
                command.command_id.as_uuid(),
                (
                    command.seller_user_id.as_uuid(),
                    OwnedCommandV2::Relist(OwnedDepositDecision::Accepted(receipt.clone())),
                ),
            );
            Ok(receipt)
        })
    }
}

impl OwnedCommandReadV2 for Ledger {
    fn owned_command_v2(
        &self,
        actor_user_id: UserId,
        command_id: CommandId,
    ) -> ConsignmentFuture<'_, Option<OwnedCommandV2>> {
        Box::pin(async move {
            self.reads
                .lock()
                .expect("读记录")
                .push((actor_user_id.as_uuid(), command_id.as_uuid()));
            let rows = self.rows.lock().expect("账本");
            Ok(rows
                .get(&command_id.as_uuid())
                .filter(|(actor, _)| *actor == actor_user_id.as_uuid())
                .map(|(_, command)| command.clone()))
        })
    }

    fn has_anonymous_comment_v2(&self, _command_id: CommandId) -> ConsignmentFuture<'_, bool> {
        Box::pin(async move { Ok(false) })
    }
}

/// 同一账本同时挂重列写路由与回执读路由；寄售开关关闭，回执读取仍须可用。
fn router(ledger: &Arc<Ledger>) -> Router {
    let session = TokenSessions {
        username: "FixtureUser",
        users: vec![("seller", SELLER), ("other", OTHER)],
    };
    let state = public_state(Some(Arc::new(session)), 100)
        .with_recovery(true, Some(Arc::new(ManualRelistService::new(ledger.clone()))), None)
        .with_command_receipts(Some(ledger.clone()));
    mount(recovery::mount(Router::new()))
        .with_state(state)
        .layer(middleware::from_fn_with_state(HttpBoundary::default(), enforce))
}

fn get(command: Uuid, login: Option<(&str, Uuid)>, cookie: Option<&str>) -> Request<Body> {
    let uri = format!("/api/v2/me/consignment/commands/{command}");
    session_request(Method::GET, &uri, Value::Null, login, cookie)
}

/// 未登录与只带受限权利 Cookie 一律 401，读端口零调用（受限会话不能读本人回执）。
#[tokio::test]
async fn command_receipt_requires_a_public_login_even_with_a_rights_cookie() {
    let ledger = Ledger::with_rejected_purchase();
    let app = router(&ledger);
    let rights = format!("hv_right=fixture-right-session; hv_right_browser={}", "A".repeat(43));
    for cookie in [None, Some(rights.as_str())] {
        let (status, body) = send_no_store(&app, get(REJECTED_PURCHASE, None, cookie)).await;
        assert_eq!((status, body["code"].as_str()), (401, Some("unauthenticated")), "{cookie:?}");
    }
    assert!(ledger.reads().is_empty(), "未登录不得到达回执端口");
}

/// 非本人与不存在同形 404；端口收到的是会话用户，而不是命令原 actor。
#[tokio::test]
async fn foreign_and_missing_commands_share_one_not_found_shape() {
    let ledger = Ledger::with_rejected_purchase();
    let app = router(&ledger);
    let (foreign_status, foreign) =
        send_no_store(&app, get(REJECTED_PURCHASE, Some(("other", OTHER)), None)).await;
    let missing_command = fixture_uuid(0x77);
    let (missing_status, missing) =
        send_no_store(&app, get(missing_command, Some(("other", OTHER)), None)).await;
    assert_eq!((foreign_status, missing_status), (404, 404));
    assert_eq!(foreign["code"], "command_not_found");
    assert_eq!(foreign, missing, "同形：不泄露他人命令是否存在");
    assert_eq!(ledger.reads(), [(OTHER, REJECTED_PURCHASE), (OTHER, missing_command)]);
}

/// 本人回执与原写响应的 `data` 逐字段相同；账本没有该命令时为 404，只代表当次未见。
#[tokio::test]
async fn own_relist_receipt_equals_the_original_write_response() {
    let ledger = Arc::new(Ledger::default());
    let app = router(&ledger);
    let login = Some(("seller", SELLER));
    let (status, before) = send_no_store(&app, get(RELIST_COMMAND, login, None)).await;
    assert_eq!((status, before["code"].as_str()), (404, Some("command_not_found")));

    let uri = format!("/api/v2/consignment/listings/{LISTING}/relist");
    let body = json!({"command_id": RELIST_COMMAND, "expected_version": 5});
    let (status, written) =
        send_no_store(&app, session_request(Method::POST, &uri, body, login, None)).await;
    assert_eq!(status, 200, "{written}");
    let (status, read) = send_no_store(&app, get(RELIST_COMMAND, login, None)).await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["data"], written["data"], "回执必须与原写响应逐字段相同");
}

/// 已入账的确定拒绝只给安全码、命令 ID 与首次状态，不含目标、版本、价格或任何私有字段。
#[tokio::test]
async fn stored_rejection_carries_only_the_safe_code_and_first_status() {
    let app = router(&Ledger::with_rejected_purchase());
    let (status, body) =
        send_no_store(&app, get(REJECTED_PURCHASE, Some(("seller", SELLER)), None)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["data"],
        json!({
            "schema_version": 2,
            "operation": "purchase",
            "disposition": "rejected",
            "command_id": REJECTED_PURCHASE,
            "code": "price_changed",
            "http_status": 409,
        })
    );
}
