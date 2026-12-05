//! 公开目录与本人列表的查询解析和分页回显：v2 目录与本人列表共用这些入口。

use auction_application::consignment::{ConsignmentError, ListingReadPage, ListingWorld};
use auction_domain::consignment::{ListingMode, ListingState};
use axum::http::Uri;
use serde_json::json;

use crate::public::consignment::input::{private_query, public_query};
use crate::public::consignment::mapping::page;

fn uri(query: &str) -> Uri {
    let raw = if query.is_empty() { "/fixture".to_owned() } else { format!("/fixture?{query}") };
    raw.parse().expect("夹具 URI")
}

#[test]
fn public_and_private_queries_reject_every_invalid_value() {
    let long_category = format!("category={}", "%E6%B0%B4".repeat(43));
    let long_q = format!("q={}", "n".repeat(81));
    for query in [
        "world=MAIN",
        "world=",
        "world=other",
        "mode=other",
        "mode=",
        "world=main&world=isekai",
        "mode=direct&m%6Fde=consigned",
        "unknown=x",
        "state=resolving",
        "category=",
        "category=%20Cloth",
        "category=Cloth%0A",
        "category=Cloth,",
        "category=Cloth,,Staff",
        "category=a,b,c,d,e,f,g,h",
        "category=%E2%80%A8x",
        &long_category,
        "q=",
        "q=+name",
        "q=name%09",
        "q=x%E2%80%A8y",
        "q=x%FF",
        "q=x%Q1",
        "q=x%",
        &long_q,
        "page=0",
        "page=-1",
        "page=1.5",
        "page=one",
        "page=",
        "page=18446744073709551615",
        "page=2147483647&page_size=200",
        "page=52&page_size=200",
        "page=10002&page_size=1",
        "page_size=0",
        "page_size=-1",
        "page_size=1.5",
        "page_size=201",
        "page_size=",
        "page_size=9223372036854775808",
        "page=1&page=2",
        "page_size=1&page_size=20",
    ] {
        assert_eq!(
            public_query(&uri(query)).err(),
            Some(ConsignmentError::InvalidQuery),
            "{query}"
        );
    }
    for query in [
        "category=Cloth",
        "q=name",
        "state=active",
        "state=",
        "state=Displayed",
        "state=closed&state=rejected",
        "world=other",
        "mode=other",
        "page=0",
        "page_size=201",
        "page=52&page_size=200",
        "unknown=1",
    ] {
        assert_eq!(
            private_query(&uri(query)).err(),
            Some(ConsignmentError::InvalidQuery),
            "{query}"
        );
    }
}

#[test]
fn page_limits_and_literal_filters_parse_and_echo_the_requested_window() {
    for (query, page_number, size, offset) in [
        ("", 1, 20, 0),
        ("page_size=1", 1, 1, 0),
        ("page_size=37", 1, 37, 0),
        ("page_size=200", 1, 200, 0),
        ("page=51&page_size=200", 51, 200, 10_000),
        ("page=10001&page_size=1", 10_001, 1, 10_000),
    ] {
        let public = public_query(&uri(query)).expect("公开分页").window;
        let private = private_query(&uri(query)).expect("本人分页").window;
        assert_eq!(public, private, "{query}");
        assert_eq!(public.offset(), offset, "{query}");
        let echoed = page(
            ListingReadPage::<()> { items: Vec::new(), total: 11, window: public },
            public,
            Ok,
        )
        .expect("分页回显");
        assert_eq!(
            serde_json::to_value(echoed).expect("分页 JSON"),
            json!({"page": page_number, "page_size": size, "items": [], "total": 11}),
            "{query}"
        );
    }

    let category = "%E6%B0%B4".repeat(42) + "ab";
    // 整串 80 个字符、两段各不超过 128 字节，按空白拆成名称片段。
    let q = "%E6%B0%B4".repeat(40) + "%20" + &"%E6%B0%B4".repeat(36) + "A%25_";
    let query =
        public_query(&uri(&format!("world=isekai&mode=consigned&category={category}&q={q}")))
            .expect("目录筛选");
    assert_eq!(query.world, Some(ListingWorld::Isekai));
    assert_eq!(query.mode, Some(ListingMode::Consigned));
    assert_eq!(query.category.as_ref().expect("分类").as_slice(), ["水".repeat(42) + "ab"]);
    assert_eq!(
        query.name.as_ref().expect("名称片段").terms(),
        ["水".repeat(40), "水".repeat(36) + "A%_"]
    );

    let query = public_query(&uri("category=Cloth,Staff,Cloth")).expect("多分类");
    assert_eq!(query.category.as_ref().expect("分类").as_slice(), ["Cloth", "Staff"]);

    let query = private_query(&uri("world=main&mode=direct&state=expired")).expect("本人筛选");
    assert_eq!(query.world, Some(ListingWorld::Main));
    assert_eq!(query.mode, Some(ListingMode::Direct));
    assert_eq!(query.state, Some(ListingState::Expired));
}

#[test]
fn inconsistent_port_pages_fail_without_partial_data() {
    let requested = public_query(&uri("")).expect("默认分页").window;
    let other = public_query(&uri("page=2")).expect("第二页").window;
    for (total, window) in [(u64::MAX, requested), (1, other)] {
        let result = page(ListingReadPage { items: vec![()], total, window }, requested, Ok);
        assert_eq!(result.err(), Some(ConsignmentError::Unavailable), "total={total}");
    }
    // 总数小于本页条数时由契约序列化拒绝，HTTP 层按依赖不可用返回。
    let short =
        page(ListingReadPage { items: vec![()], total: 0, window: requested }, requested, Ok)
            .expect("映射本身不校验总数");
    assert!(serde_json::to_value(short).is_err());
}
