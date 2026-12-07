//! 寄售备注编辑、留言、砍价、个人 MM 通知偏好与全局开关契约的往返与严格拒绝测试。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use auction_contracts::{
    AcceptOfferResponse, AdminConsignmentMmNotificationsRequest,
    AdminConsignmentMmNotificationsResponse, ApiResponse,
    ConsignmentNotificationPreferenceResponse, CreateCommentRequest, CreateOfferRequest,
    ListingCommentsResponse, ListingOffersResponse, ListingSummaryV2, MyOffersResponse,
    OfferActionRequest, OfferTransitionResponse, OwnedCommandOperationV2, OwnedCommandReceiptV2,
    OwnedCommandRejectionCodeV2, OwnedListingV2, RegisterDirectListing, RegisterListing,
    RejectOfferRequest, RuntimeSwitchListResponse, UpdateConsignmentNotificationPreferenceRequest,
    UpdateListingDetailsRequest,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

fn fixture_uuid(tail: u128) -> Uuid {
    // RFC 4122 UUIDv4 形态，供契约测试构造合法 command_id / target_id。
    Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0000 | tail)
}

fn round_trip_value<T: DeserializeOwned + Serialize + PartialEq + std::fmt::Debug>(wire: Value) {
    let decoded: T = serde_json::from_value(wire.clone()).expect("契约 JSON 应可解码");
    let reencoded = serde_json::to_value(&decoded).expect("契约 DTO 应可重编码");
    let decoded_again: T = serde_json::from_value(reencoded.clone()).expect("重编码应可再次解码");
    assert_eq!(decoded, decoded_again);
    assert_eq!(reencoded, wire);
}

#[test]
fn interaction_write_requests_enforce_v4_command_id_and_optional_fields() {
    let cmd = fixture_uuid(0x101);
    let thread_id = fixture_uuid(0x102);

    let register: RegisterListing = serde_json::from_value(json!({
        "command_id": cmd,
        "mode": "direct",
        "equipment_url": "https://hentaiverse.org/equip/42/0000000000",
        "price": 1200,
        "expected_fee_bps": 0,
        "note": "line1\nline2",
        "allow_offers": true
    }))
    .unwrap();
    assert_eq!(register.note.as_deref(), Some("line1\nline2"));
    assert_eq!(register.allow_offers, Some(true));

    let direct: RegisterDirectListing = serde_json::from_value(json!({
        "command_id": cmd,
        "seller_game_name": "SellerOne",
        "equipment_url": "https://hentaiverse.org/equip/42/0000000000",
        "price": 1200
    }))
    .unwrap();
    assert_eq!(direct.note, None);

    round_trip_value::<UpdateListingDetailsRequest>(json!({
        "command_id": cmd,
        "expected_version": 2,
        "allow_offers": true,
        "note": "可小刀"
    }));
    round_trip_value::<CreateCommentRequest>(json!({
        "command_id": cmd,
        "body": "请问底价多少？",
        "target_thread_id": thread_id
    }));
    round_trip_value::<CreateCommentRequest>(json!({
        "command_id": cmd,
        "body": "免登录游客咨询",
        "guest_name": "GuestOne"
    }));
    round_trip_value::<CreateOfferRequest>(json!({
        "command_id": cmd,
        "offered_price": 900,
        "note": "诚心收"
    }));
    round_trip_value::<OfferActionRequest>(json!({
        "command_id": cmd
    }));
    round_trip_value::<RejectOfferRequest>(json!({
        "command_id": cmd,
        "decision_note": "暂不低于 1000"
    }));
    round_trip_value::<UpdateConsignmentNotificationPreferenceRequest>(json!({
        "command_id": cmd,
        "expected_version": 1,
        "offers": true,
        "comments": false,
        "sales": true
    }));

    // 非 UUIDv4 命令 ID 必须在 DTO 层拒绝，不能退化到下游返回 503。
    let non_v4 = "00000000-0000-1000-8000-000000000101";
    for bad in [
        serde_json::from_value::<UpdateListingDetailsRequest>(json!({
            "command_id": non_v4, "expected_version": 1, "allow_offers": true
        }))
        .is_err(),
        serde_json::from_value::<CreateCommentRequest>(json!({
            "command_id": non_v4, "body": "hello"
        }))
        .is_err(),
        serde_json::from_value::<CreateOfferRequest>(json!({
            "command_id": non_v4, "offered_price": 100
        }))
        .is_err(),
        serde_json::from_value::<OfferActionRequest>(json!({
            "command_id": non_v4
        }))
        .is_err(),
        serde_json::from_value::<RejectOfferRequest>(json!({
            "command_id": non_v4
        }))
        .is_err(),
        serde_json::from_value::<UpdateConsignmentNotificationPreferenceRequest>(json!({
            "command_id": non_v4, "expected_version": 1, "offers": true, "comments": false, "sales": false
        }))
        .is_err(),
    ] {
        assert!(bad);
    }
}

#[test]
fn interaction_receipts_offers_comments_and_command_v2_round_trip() {
    let cmd = fixture_uuid(0x201);
    let listing_id = fixture_uuid(0x202);
    let comment_id = fixture_uuid(0x203);
    let offer_id = fixture_uuid(0x204);
    let contract_id = fixture_uuid(0x205);
    let equipment_id = fixture_uuid(0x206);
    let buyer_id = fixture_uuid(0x207);
    let seller_id = fixture_uuid(0x208);

    // 1) UpdateDetails / OfferTransition 验证一致性。
    assert!(
        serde_json::from_value::<OwnedCommandReceiptV2>(json!({
            "schema_version": 2,
            "operation": "update_details",
            "disposition": "details_updated",
            "command_id": cmd,
            "listing_id": listing_id,
            "listing_version": 3,
            "state": "available",
            "changed": false,
            "note": null,
            "allow_offers": true
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<OfferTransitionResponse>(json!({
            "schema_version": 2,
            "operation": "withdraw_offer",
            "disposition": "offer_rejected",
            "command_id": cmd,
            "offer_id": offer_id,
            "listing_id": listing_id,
            "state": "withdrawn"
        }))
        .is_err()
    );

    let receipt_cases = vec![
        json!({
            "schema_version": 2,
            "operation": "update_details",
            "disposition": "details_updated",
            "command_id": cmd,
            "listing_id": listing_id,
            "listing_version": 3,
            "state": "available",
            "changed": true,
            "note": "附言第1行\n附言第2行",
            "allow_offers": true
        }),
        json!({
            "schema_version": 2,
            "operation": "create_comment",
            "disposition": "comment_created",
            "command_id": cmd,
            "listing_id": listing_id,
            "comment_id": comment_id,
            "thread_id": buyer_id,
            "buyer_user_id": buyer_id,
            "author_role": "buyer",
            "created_at": "2026-12-01T10:00:00Z"
        }),
        json!({
            "schema_version": 2,
            "operation": "create_comment",
            "disposition": "comment_created",
            "command_id": cmd,
            "listing_id": listing_id,
            "comment_id": comment_id,
            "thread_id": comment_id,
            "buyer_user_id": null,
            "author_role": "buyer",
            "created_at": "2026-12-01T10:00:00Z"
        }),
        json!({
            "schema_version": 2,
            "operation": "create_offer",
            "disposition": "offer_created",
            "command_id": cmd,
            "listing_id": listing_id,
            "offer_id": offer_id,
            "offered_price": 850,
            "expires_at": "2026-12-04T10:00:00Z"
        }),
        json!({
            "schema_version": 2,
            "operation": "withdraw_offer",
            "disposition": "offer_withdrawn",
            "command_id": cmd,
            "offer_id": offer_id,
            "listing_id": listing_id,
            "state": "withdrawn"
        }),
        json!({
            "schema_version": 2,
            "operation": "accept_offer",
            "disposition": "offer_accepted",
            "command_id": cmd,
            "offer_id": offer_id,
            "listing_id": listing_id,
            "listing_version": 4,
            "state": "sale_pending",
            "contract_id": contract_id,
            "contract_version": 1,
            "equipment_id": equipment_id,
            "world": "main",
            "price": 850,
            "order_state": "awaiting_payment"
        }),
        json!({
            "schema_version": 2,
            "operation": "accept_offer",
            "disposition": "offer_accepted_direct",
            "command_id": cmd,
            "offer_id": offer_id,
            "listing_id": listing_id,
            "state": "accepted",
            "offered_price": 850
        }),
    ];
    for case in receipt_cases {
        round_trip_value::<OwnedCommandReceiptV2>(case);
    }

    round_trip_value::<AcceptOfferResponse>(json!({
        "schema_version": 2,
        "operation": "accept_offer",
        "disposition": "offer_accepted_direct",
        "command_id": cmd,
        "offer_id": offer_id,
        "listing_id": listing_id,
        "state": "accepted",
        "offered_price": 850
    }));

    // 验证全量新增拒绝码与操作枚举皆在 OwnedCommandReceiptV2::Rejected 中可解码。
    for code in [
        "listing_not_found",
        "anonymous_listing_unsupported",
        "comment_not_allowed",
        "offer_not_found",
        "offers_disabled",
        "self_offer",
        "price_not_lower",
        "offer_already_open",
        "offer_not_pending",
        "offer_expired",
    ] {
        assert!(serde_json::from_value::<OwnedCommandRejectionCodeV2>(json!(code)).is_ok());
    }
    for op in [
        "update_details",
        "create_comment",
        "create_offer",
        "withdraw_offer",
        "reject_offer",
        "accept_offer",
    ] {
        assert!(serde_json::from_value::<OwnedCommandOperationV2>(json!(op)).is_ok());
    }

    let offer_item = json!({
        "offer_id": offer_id,
        "listing_id": listing_id,
        "world_id": "main",
        "external_equipment_id": "42",
        "equipment_name": "Oak Staff",
        "listing_mode": "consigned",
        "listing_price": 1000,
        "buyer_user_id": buyer_id,
        "buyer_name": "Buyer",
        "seller_user_id": seller_id,
        "seller_name": "Seller",
        "offered_price": 850,
        "note": "诚心要",
        "state": "pending",
        "decision_note": null,
        "cancel_reason": null,
        "contract_id": null,
        "expires_at": "2026-12-04T10:00:00Z",
        "created_at": "2026-12-01T10:00:00Z",
        "decided_at": null
    });
    round_trip_value::<ListingOffersResponse>(json!({
        "listing_id": listing_id,
        "offers": [&offer_item]
    }));
    round_trip_value::<MyOffersResponse>(json!({
        "received": [&offer_item],
        "sent": []
    }));

    round_trip_value::<ConsignmentNotificationPreferenceResponse>(json!({
        "global_enabled": false,
        "offers": false,
        "comments": true,
        "sales": false,
        "version": 1
    }));

    round_trip_value::<ListingCommentsResponse>(json!({
        "listing_id": listing_id,
        "comments": [
            {
                "comment_id": comment_id,
                "listing_id": listing_id,
                "thread_id": comment_id,
                "buyer_user_id": null,
                "buyer_name": "GuestOne",
                "buyer_verified": false,
                "author_user_id": null,
                "author_name": "GuestOne",
                "author_verified": false,
                "author_role": "buyer",
                "body": "游客咨询装备属性",
                "created_at": "2026-12-01T10:00:00Z"
            },
            {
                "comment_id": fixture_uuid(0x209),
                "listing_id": listing_id,
                "thread_id": comment_id,
                "buyer_user_id": null,
                "buyer_name": "GuestOne",
                "buyer_verified": false,
                "author_user_id": seller_id,
                "author_name": "Seller",
                "author_verified": true,
                "author_role": "seller",
                "body": "全满附魔未绑定",
                "created_at": "2026-12-01T10:01:00Z"
            },
            {
                "comment_id": fixture_uuid(0x20a),
                "listing_id": listing_id,
                "thread_id": buyer_id,
                "buyer_user_id": buyer_id,
                "buyer_name": "Buyer",
                "buyer_verified": true,
                "author_user_id": buyer_id,
                "author_name": "Buyer",
                "author_verified": true,
                "author_role": "buyer",
                "body": "实名买家追问",
                "created_at": "2026-12-01T10:02:00Z"
            }
        ]
    }));

    // 匿名留言标记为 verified 或实名/匿名字段矛盾时必须拒绝解码。
    assert!(
        serde_json::from_value::<ListingCommentsResponse>(json!({
            "listing_id": listing_id,
            "comments": [{
                "comment_id": comment_id,
                "listing_id": listing_id,
                "thread_id": comment_id,
                "buyer_user_id": null,
                "buyer_name": null,
                "buyer_verified": true,
                "author_user_id": null,
                "author_name": null,
                "author_verified": false,
                "author_role": "buyer",
                "body": "hello",
                "created_at": "2026-12-01T10:00:00Z"
            }]
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<ListingCommentsResponse>(json!({
            "listing_id": listing_id,
            "comments": [{
                "comment_id": comment_id,
                "listing_id": listing_id,
                "thread_id": comment_id,
                "buyer_user_id": null,
                "buyer_name": "GuestOne",
                "buyer_verified": false,
                "author_user_id": null,
                "author_name": "GuestTwo",
                "author_verified": false,
                "author_role": "seller",
                "body": "hello",
                "created_at": "2026-12-01T10:00:00Z"
            }]
        }))
        .is_err()
    );

    // 验证 ListingSummaryV2 与 OwnedListingV2 对多行备注及控制字符的约束。
    let owned_json: Value =
        serde_json::from_str(include_str!("fixtures/public/consignment-listing-v2-owned.json"))
            .unwrap();
    let mut owned_data = owned_json["data"].clone();
    owned_data["note"] = json!("line1\nline2");
    owned_data["allow_offers"] = json!(true);
    owned_data["allowed_actions"] = json!(["reprice", "withdraw", "update_details"]);
    assert!(serde_json::from_value::<OwnedListingV2>(owned_data.clone()).is_ok());
    owned_data["note"] = json!("bad\rline");
    assert!(serde_json::from_value::<OwnedListingV2>(owned_data).is_err());

    let summary_json: Value =
        serde_json::from_str(include_str!("fixtures/public/consignment-listing-v2-public.json"))
            .unwrap();
    let mut summary_data = summary_json["data"]["summary"].clone();
    summary_data["note"] = json!("public note");
    summary_data["allow_offers"] = json!(true);
    assert!(serde_json::from_value::<ListingSummaryV2>(summary_data.clone()).is_ok());
    summary_data["allowed_actions"] = json!(["update_details"]);
    assert!(serde_json::from_value::<ListingSummaryV2>(summary_data).is_err());
}

#[test]
fn admin_runtime_switches_fixture_and_consignment_mm_notifications_dto_round_trip() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/admin/runtime-switches.json")).unwrap();
    let decoded: ApiResponse<RuntimeSwitchListResponse> =
        serde_json::from_value(fixture.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), fixture);

    let req: AdminConsignmentMmNotificationsRequest = serde_json::from_value(json!({
        "command_id": fixture_uuid(0x301).to_string(),
        "expected_revision": 0,
        "enabled": true,
        "reason": "启用寄售互动邮件通知"
    }))
    .unwrap();
    assert!(req.enabled);

    round_trip_value::<AdminConsignmentMmNotificationsResponse>(json!({
        "accepted": {
            "name": "consignment_mm_notifications_enabled",
            "revision": 1,
            "operation": "set",
            "value": true,
            "expires_at": null,
            "actor_id": "fixture-admin",
            "entrypoint": "admin",
            "reason": "启用寄售互动邮件通知"
        }
    }));
}
