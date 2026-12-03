//! Public 黑名单页面。

use auction_web_shared::TruncatedText;
use auction_web_shared::t;
use auction_web_shared::{AsyncState, AsyncStateKind, QueryWriteMode, Time};
use dioxus::prelude::*;

use super::{
    PageKey, PublicPageClampError, PublicPager, public_page_matches,
    public_page_within_offset_bounded, update_public_page_size, update_public_query_state,
    use_content_loading, use_public_page_bounds_bounded, use_public_query_state,
};
use crate::api::{BlacklistEntry, BlacklistPage, fetch_blacklist};

/// 黑名单接口接受的最大偏移；分页器与请求门禁都必须使用同一上限。
const BLACKLIST_MAX_PAGE_OFFSET: i64 = i32::MAX as i64;

pub(super) fn page() -> Element {
    let mut refresh_generation = use_context::<Signal<u64>>();
    // 页码与地址栏双向同步。
    let query_state = use_public_query_state();
    let query_state_signal = query_state.state;
    let page_number = use_memo(move || query_state_signal.read().page.max(1));
    let page_size = use_memo(move || query_state_signal.read().page_size);
    // 越界页码先交给公共编号页纠偏，避免发出必然 400 且错误页无法自行纠正的请求。
    // 黑名单接口允许比 10,000 更大的偏移，纠偏与请求门禁共用这一上限。
    let bounds = use_public_page_bounds_bounded(
        query_state_signal,
        "/blacklist",
        BLACKLIST_MAX_PAGE_OFFSET,
        |query| [(PageKey::Page, query.page_size)],
    );
    let blacklist = use_resource(move || {
        let _ = refresh_generation();
        let requested = (page_number(), page_size());
        async move {
            if !public_page_within_offset_bounded(
                requested.0,
                requested.1,
                BLACKLIST_MAX_PAGE_OFFSET,
            ) {
                return None;
            }
            let result = fetch_blacklist(requested.0, requested.1).await;
            Some((requested, result))
        }
    });
    let loaded = blacklist.read_unchecked();
    let current = loaded
        .as_ref()
        .and_then(Option::as_ref)
        .filter(|(requested, _)| *requested == (page_number(), page_size()))
        .map(|(_, result)| result);
    let clamp_failed = bounds.failed(PageKey::Page);
    // 没有当前页码的结果（含等待页码纠偏后的重读）时由顶栏提示加载，正文留空。
    use_content_loading(match current {
        _ if clamp_failed => false,
        None => true,
        Some(Ok(page)) => {
            !public_page_matches(page.page, page.page_size, page_number(), page_size())
        }
        Some(Err(_)) => false,
    });
    match current {
        _ if clamp_failed => rsx! { PublicPageClampError { bounds } },
        None => rsx! {},
        Some(Err(_)) => rsx! {
            AsyncState {
                kind: AsyncStateKind::Error,
                title: t!("page-blacklist-title"),
                detail: t!("data-error"),
                retry_label: t!("data-retry"),
                on_retry: move |_| {
                    refresh_generation.set(refresh_generation().saturating_add(1));
                },
            }
        },
        Some(Ok(page))
            if !public_page_matches(page.page, page.page_size, page_number(), page_size()) =>
        {
            rsx! {}
        }
        Some(Ok(page)) => rsx! {
            BlacklistTable {
                page: page.clone(),
                on_page_size_change: move |size| update_public_page_size(query_state_signal, size),
                on_page_change: move |next_page| {
                    update_public_query_state(
                        query_state_signal,
                        |query| query.page = next_page,
                        QueryWriteMode::Push,
                    );
                },
                on_page_clamp: move |next_page| PageKey::Page.write(
                    query_state_signal, "/blacklist", next_page, QueryWriteMode::Replace,
                ),
            }
        },
    }
}

#[component]
fn BlacklistTable(
    page: BlacklistPage,
    on_page_change: EventHandler<i64>,
    on_page_clamp: Callback<i64, bool>,
    on_page_size_change: EventHandler<i64>,
) -> Element {
    rsx! {
        section { class: "public-blacklist-page", aria_label: t!("page-blacklist-title"),
            if page.users.is_empty() {
                p { class: "public-blacklist-empty", {t!("blacklist-empty")} }
            } else {
                div { class: "public-blacklist-table-wrap",
                    table { class: "public-blacklist-table",
                        aria_label: t!("page-blacklist-title"),
                        auction_web_shared::TableColumns { layout: "public-blacklist", widths: vec![22, 54, 24] }
                        thead {
                            tr {
                                th { scope: "col", {t!("blacklist-player")} }
                                th { scope: "col", {t!("blacklist-reason")} }
                                th { scope: "col", {t!("blacklist-time")} }
                            }
                        }
                        tbody {
                            for entry in page.users {
                                BlacklistRow { entry }
                            }
                        }
                    }
                }
            }
            // 没有任何记录时分页器只会显示“共 0 条”，不渲染；有记录但页码越界时仍需它纠偏。
            if page.total > 0 {
                PublicPager {
                    page_level: true,
                    page: page.page,
                    page_size: page.page_size,
                    total: Some(page.total),
                    has_more: false,
                    label: t!("page-blacklist-title"),
                    max_offset: Some(BLACKLIST_MAX_PAGE_OFFSET),
                    on_page_change,
                    on_page_clamp,
                    report_clamp_failure: true,
                    on_page_size_change,
                }
            }
        }
    }
}

#[component]
fn BlacklistRow(entry: BlacklistEntry) -> Element {
    rsx! {
        tr {
            td { "data-label": t!("blacklist-player"),
                TruncatedText { value: entry.username, portal: true }
            }
            td { "data-label": t!("blacklist-reason"),
                TruncatedText { value: entry.reason, size: "wide", portal: true }
            }
            td {
                "data-label": t!("blacklist-time"),
                Time { value: entry.blacklisted_at }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use auction_web_shared::QueryWriteMode;
    use dioxus::history::MemoryHistory;
    use dioxus::prelude::*;

    use super::page;
    use crate::api::BlacklistPage;
    use crate::surface::router::provide_test_public_history;
    use crate::surface::{PageReadFixture, page_test_contexts, settle_page};

    #[derive(Clone, PartialEq, Routable)]
    enum BlacklistRoute {
        #[route("/blacklist")]
        BlacklistFixture {},
    }

    #[component]
    fn BlacklistFixture() -> Element {
        page_test_contexts();
        page()
    }

    #[test]
    fn total_clamp_preserves_the_other_query_segments_and_waits_for_the_address() {
        const INITIAL: &str = "/blacklist?keep=%2b%20x&&%70age=8&%74ype=%63lo&keep=#list";
        const CORRECTED: &str = "/blacklist?keep=%2b%20x&&%74ype=%63lo&keep=#list";
        for accepted in [false, true] {
            let history = Rc::new(MemoryHistory::with_initial_path(INITIAL));
            let requests = Rc::new(RefCell::new(Vec::new()));
            let reads = PageReadFixture::new({
                let requests = requests.clone();
                let history = history.clone();
                move |url: String| {
                    let page = if url.contains("page=8&") { 8 } else { 1 };
                    requests.borrow_mut().push((url, history.current_route()));
                    Ok::<_, String>(BlacklistPage { users: vec![], total: 3, page, page_size: 20 })
                }
            });
            let mut dom =
                VirtualDom::new(|| rsx! { Router::<BlacklistRoute> {} }).with_root_context(reads);
            let writes = Rc::new(RefCell::new(Vec::new()));
            provide_test_public_history::<BlacklistRoute>(&mut dom, history.clone(), {
                let writes = writes.clone();
                move |url, mode| {
                    assert_eq!(mode, QueryWriteMode::Replace);
                    writes.borrow_mut().push(url.to_owned());
                    accepted
                }
            });
            dom.rebuild_in_place();
            settle_page(&mut dom);
            assert_eq!(*writes.borrow(), [CORRECTED]);
            assert_eq!(history.current_route(), if accepted { CORRECTED } else { INITIAL });
            let mut expected =
                vec![("/api/v1/blacklist?page=8&page_size=20".to_owned(), INITIAL.to_owned())];
            if accepted {
                expected.push((
                    "/api/v1/blacklist?page=1&page_size=20".to_owned(),
                    CORRECTED.to_owned(),
                ));
            }
            assert_eq!(*requests.borrow(), expected);
        }
    }
}
