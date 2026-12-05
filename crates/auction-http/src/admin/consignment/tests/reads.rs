//! Admin 历史、闭集分页与详情投影的 HTTP 行为。

use auction_application::consignment::{
    AdminListingDetail, AdminListingRecord, ConsignmentError, ListingAuctionConflict,
    ListingEquipmentDetails, ListingEquipmentLabel, ListingEquipmentLevel, ListingEquipmentStat,
    ListingEquipmentStatGroup, LookupTransientReason, PrivateListingView, PrivateListingViewKind,
};
use auction_domain::consignment::{ListingMode, ListingReason, ListingState};
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

use super::fixture::{Fixture, LIST_PATH, SELLER, detail_path, failure, get, response};
use crate::server::contract_fixtures::time;

#[tokio::test]
async fn each_invalid_duplicate_or_unknown_filter_fails_before_port_selection() {
    let fixture = Fixture::new(true);
    let valid = [
        ("world", "main"),
        ("mode", "direct"),
        ("state", "displayed"),
        ("seller_user_id", "00000000-0000-0000-0000-00000000abcd"),
        ("page", "1"),
        ("page_size", "37"),
    ];
    for (key, good) in valid {
        for query in [format!("{key}="), format!("{key}={good}&{key}={good}")] {
            invalid_query(&fixture, &query).await;
        }
    }
    for query in [
        "world=other",
        "world=MAIN",
        "mode=display_only",
        "mode=CONSIGNED",
        "state=active",
        "state=Awaiting_deposit",
        "seller_user_id=alice",
        "seller_user_id=00000000-0000-0000-0000-000000000000",
        "seller_user_id=00000000-0000-0000-0000-00000000ABCD",
        "seller_user_id=0000000000000000000000000000abcd",
        "page=0",
        "page=-1",
        "page=1.5",
        "page=%2B1",
        "page=4294967296",
        "page=4294967295&page_size=200",
        "page_size=0",
        "page_size=-1",
        "page_size=201",
        "page_size=2.0",
        "page_size=1e2",
        "page=52&page_size=200",
        "page=10002&page_size=1",
        "unknown=1",
        "world=main&w%6frld=main",
    ] {
        invalid_query(&fixture, query).await;
    }
    fixture.assert_no_business_calls();
}

async fn invalid_query(fixture: &Fixture, query: &str) {
    let reply = get(fixture, &format!("{LIST_PATH}?{query}")).await;
    failure(reply, StatusCode::BAD_REQUEST, "invalid_query").await;
}

#[tokio::test]
async fn invalid_collision_shape_fails_closed_instead_of_rewriting_the_read_model() {
    let mut fixture = Fixture::new(false);
    for (count, truncated) in [(49, true), (51, false)] {
        let port = fixture.read_port_mut();
        port.detail = Ok(Some(AdminListingDetail {
            record: port.record.clone(),
            conflicts: (1..=count)
                .map(|lot| ListingAuctionConflict {
                    lot_id: Uuid::from_u128(lot).into(),
                    detected_at: time(),
                })
                .collect(),
            conflicts_truncated: truncated,
        }));
        failure(
            get(&fixture, &detail_path()).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "consignment_unavailable",
        )
        .await;
    }
}

#[tokio::test]
async fn detail_rejects_invalid_target_and_query_and_maps_missing_and_unavailable() {
    for enabled in [true, false] {
        let mut fixture = Fixture::new(enabled);
        for invalid in [
            "bad-id",
            "00000000-0000-0000-0000-00000000%63afe",
            "%ff",
            "00000000-0000-0000-0000-000000000000",
            "00000000-0000-0000-0000-00000000CAFE",
            "0000000000000000000000000000cafe",
        ] {
            let path = format!("{LIST_PATH}/{invalid}");
            failure(get(&fixture, &path).await, StatusCode::BAD_REQUEST, "invalid_listing_id")
                .await;
        }
        let path = format!("{}?page=1", detail_path());
        failure(get(&fixture, &path).await, StatusCode::BAD_REQUEST, "invalid_query").await;
        fixture.assert_no_business_calls();

        fixture.read_port_mut().detail = Ok(None);
        failure(get(&fixture, &detail_path()).await, StatusCode::NOT_FOUND, "listing_not_found")
            .await;
        fixture.read_port_mut().detail = Err(ConsignmentError::Unavailable);
        fixture.read_port_mut().list_error = Some(ConsignmentError::Unavailable);
        for path in [LIST_PATH, &detail_path()] {
            failure(
                get(&fixture, path).await,
                StatusCode::SERVICE_UNAVAILABLE,
                "consignment_unavailable",
            )
            .await;
        }
        fixture.read = None;
        for path in [LIST_PATH, &detail_path()] {
            failure(
                get(&fixture, path).await,
                StatusCode::SERVICE_UNAVAILABLE,
                "consignment_unavailable",
            )
            .await;
        }
    }
}

#[tokio::test]
async fn detail_projects_safe_snapshot_and_active_or_terminal_view_variants() {
    let equipment = ListingEquipmentDetails::new(
        time(),
        ListingEquipmentLabel {
            name: "装备夹具".to_owned(),
            alt_name: Some("装备别名".to_owned()),
            category: "测试分类".to_owned(),
            level: ListingEquipmentLevel::Assigned(42),
            tradeable: true,
        },
        vec![ListingEquipmentStatGroup {
            name: "组".to_owned(),
            stats: vec![
                ListingEquipmentStat { name: "甲".to_owned(), value: 12.5, base: Some(10.0) },
                ListingEquipmentStat { name: "乙".to_owned(), value: 2.0, base: None },
            ],
        }],
    )
    .unwrap();
    let mut fixture = Fixture::new(true);
    for (mode, stored, view, wire_kind, effective) in [
        (
            ListingMode::Direct,
            ListingState::Displayed,
            PrivateListingViewKind::Displayed(equipment.clone()),
            "displayed",
            "displayed",
        ),
        (
            ListingMode::Consigned,
            ListingState::AwaitingDeposit,
            PrivateListingViewKind::AwaitingDeposit(equipment.clone()),
            "awaiting_deposit",
            "awaiting_deposit",
        ),
        (
            ListingMode::Consigned,
            ListingState::Rejected,
            PrivateListingViewKind::Ineligible {
                equipment: equipment.clone(),
                reason: ListingReason::OwnerMismatch,
            },
            "ineligible",
            "rejected",
        ),
        (
            ListingMode::Consigned,
            ListingState::Rejected,
            PrivateListingViewKind::LookupFailed {
                reason: ListingReason::LookupExhausted,
                last_lookup_reason: Some(LookupTransientReason::SourceTimeout),
            },
            "lookup_failed",
            "rejected",
        ),
        (
            ListingMode::Direct,
            ListingState::Displayed,
            PrivateListingViewKind::Expired {
                reason: ListingReason::DisplayExpired,
                equipment: Some(equipment.clone()),
            },
            "expired",
            "expired",
        ),
        (
            ListingMode::Direct,
            ListingState::Displayed,
            PrivateListingViewKind::Closed {
                reason: ListingReason::AuctionLotCreated,
                equipment: Some(equipment.clone()),
            },
            "closed",
            "closed",
        ),
    ] {
        let port = fixture.read_port_mut();
        let mut private = port.record.listing().clone();
        private.view = PrivateListingView::new(mode, stored, view).unwrap();
        if mode == ListingMode::Direct {
            private.fee_bps = auction_domain::consignment::FeeBps::DIRECT;
        }
        port.detail = Ok(Some(AdminListingDetail {
            record: AdminListingRecord::new(
                private,
                Some(SELLER.into()),
                "fixture-seller".to_owned(),
                None,
                false,
            )
            .unwrap(),
            conflicts: Vec::new(),
            conflicts_truncated: false,
        }));
        let reply = response(get(&fixture, &detail_path()).await, StatusCode::OK).await;
        let listing = &reply["data"]["record"]["listing"];
        assert_eq!(listing["stored_state"], stored.as_str());
        assert_eq!(listing["effective_state"], effective);
        assert_eq!(listing["view"]["kind"], wire_kind);
        if wire_kind == "lookup_failed" {
            assert_eq!(listing["view"]["last_lookup_reason"], "source_timeout");
            assert!(listing["view"].get("equipment").is_none());
        } else {
            let wire = &listing["view"]["equipment"];
            assert_eq!(wire["level"], json!({"kind":"assigned","value":42}));
            assert_eq!(wire["source"], "hvdata-equip-v1");
            assert_eq!(wire["alt_name"], "装备别名");
            assert_eq!(
                wire["stat_groups"][0]["stats"],
                json!([
                    {"name":"乙", "value":2.0, "base":null},
                    {"name":"甲", "value":12.5, "base":10.0}
                ])
            );
            assert_eq!(wire.as_object().unwrap().len(), 8);
        }
        if wire_kind == "awaiting_deposit" {
            assert_eq!(listing["view"]["accepts_mail"], false);
        }
    }
}
