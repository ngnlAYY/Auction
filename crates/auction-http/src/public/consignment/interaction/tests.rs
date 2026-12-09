//! Public 寄售备注编辑、留言、砍价与通知偏好 HTTP 路由的离线闭环测试。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use auction_application::consignment::{
    AcceptOfferCommand, AcceptOfferReceipt, CommentActor, CommentAuthorRole, ConsignmentFuture,
    ConsignmentInteractionService, ConsignmentNotificationPreferenceError,
    ConsignmentNotificationPreferencePort, ConsignmentNotificationPreferenceRecord,
    CreateCommentCommand, CreateCommentOutcome, CreateCommentReceipt, CreateCommentRejection,
    CreateOfferCommand, CreateOfferReceipt, ListingBusinessRejection, ListingComment,
    ListingCommentStore, ListingDetailsStore, ListingOffer, ListingOfferStore, MyOffersSummary,
    OfferDecisionOutcome, OfferTransitionReceipt, OwnedCommandReadV2, OwnedCommandV2,
    RejectOfferCommand, SetConsignmentNotificationPreferenceCommand, UpdateListingDetailsCommand,
    UpdateListingDetailsOutcome, UpdateListingDetailsReceipt, WithdrawOfferCommand,
};
use auction_application::runtime_switches::{RuntimeSwitchRole, RuntimeSwitches};
use auction_contracts::{OwnedCommandReceiptV2, PUBLIC_EXPECTED_USER_ID_HEADER};
use auction_domain::consignment::{
    ConsignmentMmNotificationPreference, ListingMode, ListingPrice, ListingState, ListingVersion,
    OfferRejection, OfferState,
};
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use axum::Router;
use axum::body::Body;
use axum::http::Method;
use axum::middleware;
use serde_json::{Value, json};
use uuid::Uuid;

use super::mount;
use crate::middleware::boundary::{HttpBoundary, enforce};
use crate::public::consignment::command_receipts;
use crate::public::consignment::tests::sessions::{
    TokenSessions, public_state, public_state_with_comment_limit, send_no_store, session_request,
};

const fn fixture_uuid(tail: u128) -> Uuid {
    Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0000 | tail)
}

const SELLER: Uuid = fixture_uuid(0xa1);
const BUYER: Uuid = fixture_uuid(0xb1);
const LISTING: Uuid = fixture_uuid(0x01);
const OFFER: Uuid = fixture_uuid(0x31);

#[derive(Default)]
struct Backend {
    commands: Mutex<HashMap<Uuid, (Uuid, OwnedCommandV2)>>,
    anonymous_comments: Mutex<HashSet<Uuid>>,
    comments: Mutex<Vec<ListingComment>>,
    pref_version: Mutex<i64>,
    pref: Mutex<ConsignmentMmNotificationPreference>,
}

impl Backend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            commands: Mutex::default(),
            anonymous_comments: Mutex::default(),
            comments: Mutex::default(),
            pref_version: Mutex::new(1),
            pref: Mutex::new(ConsignmentMmNotificationPreference::default()),
        })
    }
}

fn time() -> Timestamp {
    Timestamp::parse_from_rfc3339("2026-12-01T10:00:00Z").expect("时间")
}

impl ListingDetailsStore for Backend {
    fn update_details(
        &self,
        command: UpdateListingDetailsCommand,
    ) -> ConsignmentFuture<'_, UpdateListingDetailsOutcome> {
        Box::pin(async move {
            let receipt = UpdateListingDetailsReceipt {
                command_id: command.command_id,
                listing_id: command.listing_id,
                listing_version: ListingVersion::new(command.expected_version.value() + 1)
                    .expect("版本"),
                state: ListingState::Available,
                changed: true,
                seller_note: command.seller_note.as_ref().map(|note| note.as_str().to_owned()),
                allow_offers: command.allow_offers,
            };
            self.commands.lock().expect("命令").insert(
                command.command_id.as_uuid(),
                (
                    command.seller_user_id.as_uuid(),
                    OwnedCommandV2::UpdateDetails(Ok(receipt.clone())),
                ),
            );
            Ok(UpdateListingDetailsOutcome::Accepted(receipt))
        })
    }
}

impl ListingCommentStore for Backend {
    fn list_comments(
        &self,
        listing_id: Uuid,
        _viewer_user_id: Option<UserId>,
    ) -> ConsignmentFuture<'_, Option<Vec<ListingComment>>> {
        Box::pin(async move {
            if listing_id != LISTING {
                return Ok(None);
            }
            Ok(Some(self.comments.lock().expect("留言列表").clone()))
        })
    }

    fn create_comment(
        &self,
        command: CreateCommentCommand,
    ) -> ConsignmentFuture<'_, CreateCommentOutcome> {
        Box::pin(async move {
            if command.listing_id != LISTING {
                return Ok(CreateCommentOutcome::Rejected(CreateCommentRejection::ListingNotFound));
            }
            let comment_id = fixture_uuid(
                0x2100 + u128::try_from(self.comments.lock().expect("留言列表").len()).unwrap_or(0),
            );
            let (
                thread_id,
                buyer_user_id,
                buyer_name,
                buyer_verified,
                author_user_id,
                author_name,
                author_verified,
                author_role,
            ) = match &command.actor {
                CommentActor::Authenticated(user_id) if user_id.as_uuid() == SELLER => {
                    let Some(target_thread) = command.target_thread_id else {
                        return Ok(CreateCommentOutcome::Rejected(
                            CreateCommentRejection::CommentNotAllowed,
                        ));
                    };
                    let existing = self
                        .comments
                        .lock()
                        .expect("留言列表")
                        .iter()
                        .find(|item| item.thread_id == target_thread)
                        .cloned();
                    let Some(target) = existing else {
                        return Ok(CreateCommentOutcome::Rejected(
                            CreateCommentRejection::CommentNotAllowed,
                        ));
                    };
                    (
                        target_thread,
                        target.buyer_user_id,
                        target.buyer_name,
                        target.buyer_verified,
                        Some(*user_id),
                        Some("Seller".to_owned()),
                        true,
                        CommentAuthorRole::Seller,
                    )
                }
                CommentActor::Authenticated(user_id) => {
                    if command.target_thread_id.is_some() {
                        return Ok(CreateCommentOutcome::Rejected(
                            CreateCommentRejection::CommentNotAllowed,
                        ));
                    }
                    (
                        user_id.as_uuid(),
                        Some(*user_id),
                        Some("Buyer".to_owned()),
                        true,
                        Some(*user_id),
                        Some("Buyer".to_owned()),
                        true,
                        CommentAuthorRole::Buyer,
                    )
                }
                CommentActor::Anonymous { guest_name } => {
                    if command.target_thread_id.is_some() {
                        return Ok(CreateCommentOutcome::Rejected(
                            CreateCommentRejection::CommentNotAllowed,
                        ));
                    }
                    let name = guest_name.as_ref().map(|item| item.as_str().to_owned());
                    (
                        comment_id,
                        None,
                        name.clone(),
                        false,
                        None,
                        name,
                        false,
                        CommentAuthorRole::Buyer,
                    )
                }
            };
            self.comments.lock().expect("留言列表").push(ListingComment {
                comment_id,
                listing_id: command.listing_id,
                thread_id,
                buyer_user_id,
                buyer_name,
                buyer_verified,
                author_user_id,
                author_name,
                author_verified,
                author_role,
                body: command.body.as_str().to_owned(),
                created_at: time(),
            });
            let receipt = CreateCommentReceipt {
                command_id: command.command_id,
                listing_id: command.listing_id,
                comment_id,
                thread_id,
                buyer_user_id,
                author_role,
                created_at: time(),
            };
            match command.actor {
                CommentActor::Authenticated(user_id) => {
                    self.commands.lock().expect("命令").insert(
                        command.command_id.as_uuid(),
                        (
                            user_id.as_uuid(),
                            OwnedCommandV2::CreateComment(CreateCommentOutcome::Accepted(
                                receipt.clone(),
                            )),
                        ),
                    );
                }
                CommentActor::Anonymous { .. } => {
                    self.anonymous_comments
                        .lock()
                        .expect("匿名留言账本")
                        .insert(command.command_id.as_uuid());
                }
            }
            Ok(CreateCommentOutcome::Accepted(receipt))
        })
    }
}

impl ListingOfferStore for Backend {
    fn list_offers_on_listing(
        &self,
        listing_id: Uuid,
        _viewer_user_id: UserId,
    ) -> ConsignmentFuture<'_, Option<Vec<ListingOffer>>> {
        Box::pin(async move {
            if listing_id != LISTING {
                return Ok(None);
            }
            Ok(Some(vec![sample_offer()]))
        })
    }

    fn list_my_offers(&self, _user_id: UserId) -> ConsignmentFuture<'_, MyOffersSummary> {
        Box::pin(
            async move { Ok(MyOffersSummary { received: vec![sample_offer()], sent: Vec::new() }) },
        )
    }

    fn create_offer(
        &self,
        command: CreateOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<CreateOfferReceipt>> {
        Box::pin(async move {
            if let Some((_, OwnedCommandV2::CreateOffer(outcome))) =
                self.commands.lock().expect("命令").get(&command.command_id.as_uuid()).cloned()
            {
                return Ok(outcome);
            }
            if command.buyer_user_id.as_uuid() == SELLER {
                let rej = OfferDecisionOutcome::Rejected(OfferRejection::SelfOffer);
                self.commands.lock().expect("命令").insert(
                    command.command_id.as_uuid(),
                    (command.buyer_user_id.as_uuid(), OwnedCommandV2::CreateOffer(rej.clone())),
                );
                return Ok(rej);
            }
            let receipt = CreateOfferReceipt {
                command_id: command.command_id,
                listing_id: command.listing_id,
                offer_id: OFFER,
                offered_price: command.offered_price,
                expires_at: time() + auction_time::Duration::hours(72),
            };
            let outcome = OfferDecisionOutcome::Accepted(receipt);
            self.commands.lock().expect("命令").insert(
                command.command_id.as_uuid(),
                (command.buyer_user_id.as_uuid(), OwnedCommandV2::CreateOffer(outcome.clone())),
            );
            Ok(outcome)
        })
    }

    fn withdraw_offer(
        &self,
        command: WithdrawOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<OfferTransitionReceipt>> {
        Box::pin(async move {
            let receipt = OfferTransitionReceipt {
                command_id: command.command_id,
                offer_id: command.offer_id,
                listing_id: LISTING,
                state: OfferState::Withdrawn,
            };
            let outcome = OfferDecisionOutcome::Accepted(receipt);
            self.commands.lock().expect("命令").insert(
                command.command_id.as_uuid(),
                (command.buyer_user_id.as_uuid(), OwnedCommandV2::WithdrawOffer(outcome.clone())),
            );
            Ok(outcome)
        })
    }

    fn reject_offer(
        &self,
        command: RejectOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<OfferTransitionReceipt>> {
        Box::pin(async move {
            let receipt = OfferTransitionReceipt {
                command_id: command.command_id,
                offer_id: command.offer_id,
                listing_id: LISTING,
                state: OfferState::Rejected,
            };
            Ok(OfferDecisionOutcome::Accepted(receipt))
        })
    }

    fn accept_offer(
        &self,
        command: AcceptOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<AcceptOfferReceipt>> {
        Box::pin(async move {
            let receipt = AcceptOfferReceipt::Direct {
                command_id: command.command_id,
                offer_id: command.offer_id,
                listing_id: LISTING,
                offered_price: ListingPrice::new(850).expect("价格"),
            };
            let outcome = OfferDecisionOutcome::Accepted(receipt);
            self.commands.lock().expect("命令").insert(
                command.command_id.as_uuid(),
                (command.seller_user_id.as_uuid(), OwnedCommandV2::AcceptOffer(outcome.clone())),
            );
            Ok(outcome)
        })
    }
}

impl ConsignmentNotificationPreferencePort for Backend {
    fn get_notification_preference(
        &self,
        user_id: UserId,
    ) -> ConsignmentFuture<'_, Option<ConsignmentNotificationPreferenceRecord>> {
        Box::pin(async move {
            Ok(Some(ConsignmentNotificationPreferenceRecord {
                user_id,
                preference: *self.pref.lock().expect("偏好"),
                version: *self.pref_version.lock().expect("版本"),
            }))
        })
    }

    fn set_notification_preference(
        &self,
        command: SetConsignmentNotificationPreferenceCommand,
    ) -> ConsignmentFuture<
        '_,
        Result<ConsignmentNotificationPreferenceRecord, ConsignmentNotificationPreferenceError>,
    > {
        Box::pin(async move {
            let mut version = self.pref_version.lock().expect("版本");
            if command.expected_version != *version {
                return Ok(Err(ConsignmentNotificationPreferenceError::VersionConflict));
            }
            *version += 1;
            let mut pref = self.pref.lock().expect("偏好");
            *pref = command.preference;
            Ok(Ok(ConsignmentNotificationPreferenceRecord {
                user_id: command.user_id,
                preference: *pref,
                version: *version,
            }))
        })
    }
}

impl OwnedCommandReadV2 for Backend {
    fn owned_command_v2(
        &self,
        actor_user_id: UserId,
        command_id: CommandId,
    ) -> ConsignmentFuture<'_, Option<OwnedCommandV2>> {
        Box::pin(async move {
            Ok(self
                .commands
                .lock()
                .expect("命令")
                .get(&command_id.as_uuid())
                .filter(|(owner, _)| *owner == actor_user_id.as_uuid())
                .map(|(_, outcome)| outcome.clone()))
        })
    }

    fn has_anonymous_comment_v2(&self, command_id: CommandId) -> ConsignmentFuture<'_, bool> {
        Box::pin(async move {
            Ok(self
                .anonymous_comments
                .lock()
                .expect("匿名留言账本")
                .contains(&command_id.as_uuid()))
        })
    }
}

fn sample_offer() -> ListingOffer {
    ListingOffer {
        offer_id: OFFER,
        listing_id: LISTING,
        world_id: "main".to_owned(),
        external_equipment_id: "42".to_owned(),
        equipment_name: "Oak Staff".to_owned(),
        listing_mode: ListingMode::Direct,
        listing_price: ListingPrice::new(1000).expect("标价"),
        buyer_user_id: UserId::from_uuid(BUYER),
        buyer_name: "Buyer".to_owned(),
        seller_user_id: UserId::from_uuid(SELLER),
        seller_name: "Seller".to_owned(),
        offered_price: ListingPrice::new(850).expect("议价"),
        note: Some("诚心购买".to_owned()),
        state: OfferState::Pending,
        decision_note: None,
        cancel_reason: None,
        contract_id: None,
        expires_at: time() + auction_time::Duration::hours(72),
        created_at: time(),
        decided_at: None,
    }
}

fn app(backend: &Arc<Backend>, enabled: bool, global_mm_enabled: bool) -> Router {
    let sessions = Arc::new(TokenSessions {
        username: "Actor",
        users: vec![("seller", SELLER), ("buyer", BUYER)],
    });
    let switches = RuntimeSwitches::new(RuntimeSwitchRole::Public, Default::default(), false)
        .with_consignment_mm_notifications_baseline(global_mm_enabled);
    let service = Arc::new(ConsignmentInteractionService::new(
        backend.clone(),
        backend.clone(),
        backend.clone(),
        backend.clone(),
    ));
    let state = public_state(Some(sessions), 20)
        .with_runtime_switch_snapshot(switches)
        .with_command_receipts(Some(backend.clone()))
        .with_interaction(enabled, Some(service));
    let gate = state.anonymous_read_gate();
    command_receipts::mount(mount(Router::new(), gate))
        .layer(middleware::from_fn_with_state(HttpBoundary::default(), enforce))
        .with_state(state)
}

#[tokio::test]
async fn details_comments_and_command_receipts_work_end_to_end() {
    let backend = Backend::new();
    let router = app(&backend, true, false);
    let details_cmd = fixture_uuid(0x501);
    let comment_cmd = fixture_uuid(0x502);

    let (status, body) = send_no_store(
        &router,
        session_request(
            Method::PATCH,
            &format!("/api/v2/consignment/listings/{LISTING}/details"),
            json!({
                "command_id": details_cmd,
                "expected_version": 1,
                "allow_offers": true,
                "note": "可刀\n支持面交"
            }),
            Some(("seller", SELLER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["data"]["disposition"], "details_updated");
    assert_eq!(body["data"]["allow_offers"], true);

    let (status, comment_body) = send_no_store(
        &router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({
                "command_id": comment_cmd,
                "body": "最低能多少出？"
            }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(comment_body["data"]["disposition"], "comment_created");

    let (status, list_body) = send_no_store(
        &router,
        session_request(
            Method::GET,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            Value::Null,
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(list_body["data"]["comments"].as_array().map(Vec::len), Some(1));

    // 本人 command receipt 查询返回的 JSON 必须能直接解码为 OwnedCommandReceiptV2 且与原回执完全一致。
    let mut receipt_req = axum::http::Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v2/me/consignment/commands/{comment_cmd}"))
        .header("cookie", "auction_public_session=buyer")
        .header("x-auction-expected-user-id", BUYER.to_string())
        .body(Body::empty())
        .expect("请求");
    receipt_req
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from(([192, 0, 2, 1], 1000))));
    let (status, receipt_body) = send_no_store(&router, receipt_req).await;
    assert_eq!(status, 200);
    assert_eq!(receipt_body["data"], comment_body["data"]);
    assert!(serde_json::from_value::<OwnedCommandReceiptV2>(receipt_body["data"].clone()).is_ok());
}

#[tokio::test]
async fn offers_enforce_soft_disable_while_replaying_existing_commands() {
    let backend = Backend::new();
    let enabled_router = app(&backend, true, false);
    let offer_cmd = fixture_uuid(0x503);
    let fresh_cmd = fixture_uuid(0x504);

    let (status, created_body) = send_no_store(
        &enabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/offers"),
            json!({
                "command_id": offer_cmd,
                "offered_price": 850,
                "note": "诚心收"
            }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(created_body["data"]["disposition"], "offer_created");

    let disabled_router = app(&backend, false, false);
    // 已入账命令在软关闭后仍允许重放原 201 回执（不变量 1）。
    let (status, replayed_body) = send_no_store(
        &disabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/offers"),
            json!({
                "command_id": offer_cmd,
                "offered_price": 850,
                "note": "诚心收"
            }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(replayed_body["data"], created_body["data"]);

    // 软关闭后的新命令在入口被拒绝为 404 consignment_disabled。
    let (status, blocked_body) = send_no_store(
        &disabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/offers"),
            json!({
                "command_id": fresh_cmd,
                "offered_price": 800
            }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(blocked_body["code"], "consignment_disabled");

    // 软关闭仍允许卖家查看、拒绝，及买家撤回待决砍价。
    let (status, my_offers_body) = send_no_store(
        &disabled_router,
        session_request(
            Method::GET,
            "/api/v2/me/consignment/offers",
            Value::Null,
            Some(("seller", SELLER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(my_offers_body["data"]["received"].as_array().map(Vec::len), Some(1));

    let (status, withdrawn_body) = send_no_store(
        &disabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/offers/{OFFER}/withdraw"),
            json!({ "command_id": fixture_uuid(0x505) }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(withdrawn_body["data"]["disposition"], "offer_withdrawn");
}

#[tokio::test]
async fn notification_preference_reports_global_switch_and_enforces_cas() {
    let backend = Backend::new();
    let router = app(&backend, true, true);
    let (status, initial_body) = send_no_store(
        &router,
        session_request(
            Method::GET,
            "/api/v2/me/consignment/notification-preference",
            Value::Null,
            Some(("seller", SELLER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(initial_body["data"]["global_enabled"], true);
    assert_eq!(initial_body["data"]["offers"], false);
    assert_eq!(initial_body["data"]["version"], 1);

    let (status, saved_body) = send_no_store(
        &router,
        session_request(
            Method::PUT,
            "/api/v2/me/consignment/notification-preference",
            json!({
                "command_id": fixture_uuid(0x601),
                "expected_version": 1,
                "offers": true,
                "comments": true,
                "sales": false
            }),
            Some(("seller", SELLER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(saved_body["data"]["offers"], true);
    assert_eq!(saved_body["data"]["comments"], true);
    assert_eq!(saved_body["data"]["sales"], false);
    assert_eq!(saved_body["data"]["version"], 2);

    let (status, stale_body) = send_no_store(
        &router,
        session_request(
            Method::PUT,
            "/api/v2/me/consignment/notification-preference",
            json!({
                "command_id": fixture_uuid(0x602),
                "expected_version": 1,
                "offers": false,
                "comments": false,
                "sales": false
            }),
            Some(("seller", SELLER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(stale_body["code"], "version_conflict");
}

#[test]
fn listing_business_rejection_variants_stay_covered_for_commands() {
    assert_eq!(ListingBusinessRejection::ListingNotFound.status(), 404);
    assert_eq!(ListingBusinessRejection::StaleVersion.status(), 409);
}

#[tokio::test]
async fn anonymous_comments_support_public_read_guest_post_and_seller_reply() {
    let backend = Backend::new();
    let router = app(&backend, true, false);

    // 1. 携带失效或预期账号头时写留言必须失败关闭（401），不能静默降级为游客。
    let mut stale_req = session_request(
        Method::POST,
        &format!("/api/v2/consignment/listings/{LISTING}/comments"),
        json!({
            "command_id": fixture_uuid(0x701),
            "body": "未认证预期头",
            "guest_name": "Guest"
        }),
        None,
        None,
    );
    stale_req
        .headers_mut()
        .insert(PUBLIC_EXPECTED_USER_ID_HEADER, BUYER.to_string().parse().expect("头值"));
    let (status, _) = send_no_store(&router, stale_req).await;
    assert_eq!(status, 401);

    // 2. 已登录用户不能传入 guest_name。
    let (status, _) = send_no_store(
        &router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({
                "command_id": fixture_uuid(0x702),
                "body": "实名传游客名应被拒绝",
                "guest_name": "FakeGuest"
            }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 400);

    // 3. 匿名游客可不填称呼或带可选称呼发表留言，且同路径匿名 GET 公开可见并受读闸门保护。
    let (status, guest_anon) = send_no_store(
        &router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({
                "command_id": fixture_uuid(0x703),
                "body": "匿名不留名咨询"
            }),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert!(guest_anon["data"]["buyer_user_id"].is_null());
    let anon_thread = guest_anon["data"]["thread_id"].as_str().expect("匿名线程 ID");

    let (status, guest_named) = send_no_store(
        &router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({
                "command_id": fixture_uuid(0x704),
                "body": "游客带称呼咨询",
                "guest_name": "VisitorOne"
            }),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);
    let named_thread = guest_named["data"]["thread_id"].as_str().expect("命名游客线程 ID");

    // 4. 卖家可按 target_thread_id 回复匿名线程，匿名访客读取可见全部公开问答与未验证标记。
    let (status, reply_body) = send_no_store(
        &router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({
                "command_id": fixture_uuid(0x705),
                "body": "欢迎拍下，今晚可发",
                "target_thread_id": named_thread
            }),
            Some(("seller", SELLER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(reply_body["data"]["thread_id"].as_str(), Some(named_thread));
    assert_eq!(reply_body["data"]["author_role"], "seller");

    let (status, list_body) = send_no_store(
        &router,
        session_request(
            Method::GET,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            Value::Null,
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200);
    let items = list_body["data"]["comments"].as_array().expect("留言数组");
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["thread_id"].as_str(), Some(anon_thread));
    assert!(items[0]["buyer_name"].is_null());
    assert_eq!(items[0]["buyer_verified"], false);
    assert_eq!(items[1]["buyer_name"], "VisitorOne");
    assert_eq!(items[1]["buyer_verified"], false);
    assert_eq!(items[2]["author_role"], "seller");
    assert_eq!(items[2]["author_verified"], true);
}

fn app_with_comment_limit(backend: &Arc<Backend>, enabled: bool, comment_limit: u32) -> Router {
    let sessions = Arc::new(TokenSessions {
        username: "Actor",
        users: vec![("seller", SELLER), ("buyer", BUYER)],
    });
    let switches = RuntimeSwitches::new(RuntimeSwitchRole::Public, Default::default(), false);
    let service = Arc::new(ConsignmentInteractionService::new(
        backend.clone(),
        backend.clone(),
        backend.clone(),
        backend.clone(),
    ));
    let state = public_state_with_comment_limit(Some(sessions), 20, comment_limit)
        .with_runtime_switch_snapshot(switches)
        .with_command_receipts(Some(backend.clone()))
        .with_interaction(enabled, Some(service));
    let gate = state.anonymous_read_gate();
    command_receipts::mount(mount(Router::new(), gate))
        .layer(middleware::from_fn_with_state(HttpBoundary::default(), enforce))
        .with_state(state)
}

#[tokio::test]
async fn soft_closed_consignment_blocks_new_comments_and_replays_recorded_commands() {
    let backend = Backend::new();
    let enabled_router = app(&backend, true, false);
    let buyer_cmd = fixture_uuid(0x801);
    let guest_cmd = fixture_uuid(0x802);

    let (status, _) = send_no_store(
        &enabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": buyer_cmd, "body": "已登录首条留言" }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);

    let (status, _) = send_no_store(
        &enabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": guest_cmd, "body": "匿名访客首条留言" }),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);

    // 软关闭后新留言（含登录玩家与匿名访客）一律 404 consignment_disabled，已入账命令重放继续放行。
    let disabled_router = app(&backend, false, false);
    let (status, buyer_new_err) = send_no_store(
        &disabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": fixture_uuid(0x803), "body": "软关闭后实名新留言" }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(buyer_new_err["code"], "consignment_disabled");

    let (status, guest_new_err) = send_no_store(
        &disabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": fixture_uuid(0x804), "body": "软关闭后匿名新留言" }),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(guest_new_err["code"], "consignment_disabled");

    let (status, _) = send_no_store(
        &disabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": buyer_cmd, "body": "已登录首条留言" }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);

    let (status, _) = send_no_store(
        &disabled_router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": guest_cmd, "body": "匿名访客首条留言" }),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);
}

#[tokio::test]
async fn anonymous_comment_quota_limits_new_guests_without_blocking_replays_or_logins() {
    let backend = Backend::new();
    let router = app_with_comment_limit(&backend, true, 2);
    let guest_one = fixture_uuid(0x811);
    let guest_two = fixture_uuid(0x812);

    for (cmd_id, text) in [(guest_one, "游客第一条"), (guest_two, "游客第二条")] {
        let (status, _) = send_no_store(
            &router,
            session_request(
                Method::POST,
                &format!("/api/v2/consignment/listings/{LISTING}/comments"),
                json!({ "command_id": cmd_id, "body": text }),
                None,
                None,
            ),
        )
        .await;
        assert_eq!(status, 201);
    }

    // 第 3 条新匿名留言触达独立配额上限，返回 429 rate_limited。
    let (status, err_body) = send_no_store(
        &router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": fixture_uuid(0x813), "body": "游客超限第三条" }),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 429);
    assert_eq!(err_body["code"], "rate_limited");

    // 同来源重试已入账匿名 command_id 不扣独立配额，照常成功。
    let (status, _) = send_no_store(
        &router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": guest_one, "body": "游客第一条" }),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);

    // 同 IP 的已登录买家不受匿名留言独立配额影响。
    let (status, _) = send_no_store(
        &router,
        session_request(
            Method::POST,
            &format!("/api/v2/consignment/listings/{LISTING}/comments"),
            json!({ "command_id": fixture_uuid(0x814), "body": "实名买家正常留言" }),
            Some(("buyer", BUYER)),
            None,
        ),
    )
    .await;
    assert_eq!(status, 201);
}
