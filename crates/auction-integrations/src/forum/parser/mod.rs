//! 论坛主题页面的语法分层与结果编排。

use std::collections::HashSet;

use auction_application::admin::{
    AdminForumBidPost, AdminForumCatalog, AdminForumPreviewResult, MAX_FORUM_PREVIEW_WARNINGS,
};
use auction_application::forum::{
    FORUM_CATALOG_PAGE_SIZE, FORUM_EMPTY_CATALOG_PAGE_NOTICE, MAX_FORUM_CATALOG_PAGES,
    forum_catalog_page_marker,
};
use auction_domain::AuctionId;
use uuid::Uuid;

mod catalog;
mod commands;
mod html;
mod model;
mod results;
mod text;

pub(crate) use model::ParsedHtmlPage;
pub(super) use model::ParsedPost;

pub(super) const DEFAULT_START_PRICE: i64 = 50_000;
pub(super) const CREDIT_GRID: i64 = 1_000;
pub(super) const CATALOG_CATEGORIES: [&str; 7] =
    ["One-Handed", "Two-Handed", "Staff", "Shield", "Cloth", "Light", "Heavy"];

pub(crate) fn parse_html_page(input: &str) -> Result<ParsedHtmlPage, ()> {
    html::extract_html_page(input)
}

pub(crate) fn parse_html_pages(pages: Vec<ParsedHtmlPage>) -> Result<AdminForumPreviewResult, ()> {
    if pages.is_empty() {
        return Err(());
    }
    let mut posts = Vec::<ParsedPost>::new();
    for page in pages {
        for post in page.into_posts() {
            if !html::canonical_post_id(&post.id)
                // canonical 数字 ID 严格递增已经排除全部重复，无需复制 ID 维护第二个集合。
                || posts
                    .last()
                    .is_some_and(|previous| !decimal_id_precedes(&previous.id, &post.id))
            {
                return Err(());
            }
            posts.push(post);
        }
    }
    parse_thread(posts)
}

fn decimal_id_precedes(left: &str, right: &str) -> bool {
    left.len() < right.len() || left.len() == right.len() && left < right
}

pub(super) fn parse_thread(posts: Vec<ParsedPost>) -> Result<AdminForumPreviewResult, ()> {
    let Some(catalog_post) = posts.first() else {
        return Err(());
    };
    let catalog_post_id = catalog_post.id.clone();
    let catalog_post_text = catalog_post.text.clone();
    let (mut catalog, mut catalog_warnings) = catalog::parse_catalog(&catalog_post.text)?;
    let auction_id = catalog_post.text.split_whitespace().find_map(|token| {
        token
            .strip_prefix("auction-catalog-v1:")
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|value| !value.is_nil())
            .map(AuctionId::from_uuid)
    });
    // 已合并的目录续页数（必须从第 2 楼起连续）；这些楼层只提供拍品事实，不能再当竞价帖解析。
    let mut merged_catalog_posts = 0_usize;
    if let Some(auction_id) = auction_id {
        let mut codes = catalog.1.iter().map(|lot| lot.code.clone()).collect::<HashSet<_>>();
        for (index, post) in posts.iter().enumerate().skip(1) {
            let marker = forum_catalog_page_marker(auction_id, index + 1);
            if !post.text.split_whitespace().any(|token| token == marker) {
                break;
            }
            // 只合并紧邻首帖、同作者且有匹配拍卖/楼层标记的目录；不按正文跳过用户命令。
            // Worker 导入前还必须核对持久化 post ID，预览解析本身不构成写入授权。
            if index >= MAX_FORUM_CATALOG_PAGES
                || catalog_post.author_id.is_none()
                || post.author_id != catalog_post.author_id
            {
                return Err(());
            }
            let parsed = catalog::parse_catalog(&post.text);
            // 发布后件数减少时多余的续页只剩本系统写入的占位行；没有占位行的空页，以及占位行与
            // 拍品并存的页面，都是内容漂移（失败关闭）。
            if post.text.lines().any(|line| line.trim() == FORUM_EMPTY_CATALOG_PAGE_NOTICE) {
                if parsed.is_ok() {
                    return Err(());
                }
                merged_catalog_posts += 1;
                continue;
            }
            let (page, mut warnings) = parsed?;
            if page.1.len() > FORUM_CATALOG_PAGE_SIZE {
                return Err(());
            }
            for category in page.0 {
                if !catalog.0.contains(&category) {
                    catalog.0.push(category);
                }
            }
            for lot in page.1 {
                if !codes.insert(lot.code.clone()) {
                    return Err(());
                }
                catalog.1.push(lot);
            }
            for warning in &mut warnings {
                warning.post_id = Some(post.id.clone());
            }
            catalog_warnings.extend(warnings);
            merged_catalog_posts += 1;
        }
    }
    let mut result = AdminForumPreviewResult {
        catalog_post_id,
        catalog_post_text,
        catalog: AdminForumCatalog {
            categories: catalog.0,
            lots: catalog.1,
            warnings: catalog_warnings.clone(),
        },
        posts: Vec::with_capacity(posts.len().saturating_sub(1)),
        warnings: catalog_warnings,
    };
    // 完整目录只建一次借用索引；每条命令无需线性扫描全部拍品。
    let lot_codes = result.catalog.lots.iter().map(|lot| lot.code.as_str()).collect();
    let mut merged_remaining = merged_catalog_posts;
    for post in posts.into_iter().skip(1) {
        if merged_remaining > 0 {
            merged_remaining -= 1;
            // 目录续页已被合并为拍品事实；保留楼层但标记忽略，不再产生 invalid_command 噪音。
            result.posts.push(AdminForumBidPost {
                post: results::map_post(post),
                commands: Vec::new(),
                warnings: Vec::new(),
                ignored: true,
            });
            continue;
        }
        result.posts.push(commands::parse_bid_post(post, &lot_codes));
    }
    bound_reply_warnings(&mut result);
    result.warnings.extend(result.posts.iter().flat_map(|post| post.warnings.iter().cloned()));
    results::sort_warnings(&mut result.warnings);
    Ok(result)
}

/// 多帖累计告警超限时按帖均分额度、各留最前的若干条：告警只用于展示，丢弃不影响命令；均分使刷屏者
/// 不能挤掉其他玩家的提示。
fn bound_reply_warnings(result: &mut AdminForumPreviewResult) {
    // 每条告警在帖子（或目录）级与结果级各计一次。
    let budget = (MAX_FORUM_PREVIEW_WARNINGS / 2).saturating_sub(result.catalog.warnings.len());
    if result.posts.iter().map(|post| post.warnings.len()).sum::<usize>() <= budget {
        return;
    }
    let share = budget / result.posts.len();
    for post in &mut result.posts {
        post.warnings.truncate(share);
    }
}

#[cfg(test)]
mod tests {
    use auction_application::forum::{FORUM_EMPTY_CATALOG_PAGE_NOTICE, forum_catalog_page_marker};
    use auction_domain::AuctionId;
    use uuid::Uuid;

    use super::{ParsedPost, parse_thread};

    fn post(id: &str, author: &str, text: &str) -> ParsedPost {
        ParsedPost {
            id: id.to_owned(),
            author_id: Some(format!("{author}-uid")),
            author: Some(author.to_owned()),
            text: text.to_owned(),
            edited: text.contains("This post has been edited by"),
        }
    }

    #[test]
    fn thread_parses_catalog_and_bid_commands() {
        let result = parse_thread(vec![
            post(
                "6956800",
                "cataloger",
                "One-Handed\n[One01] Test rapier (seller: alice) — Start: 50k",
            ),
            post("6956801", "bidder", "One01 200k"),
            post("6956802", "bidder", "One01 250k\nThis post has been edited by bidder"),
        ])
        .expect("完整目录与竞价行必须能形成预览");

        assert_eq!(result.catalog_post_id, "6956800");
        assert_eq!(result.catalog.lots.len(), 1);
        assert_eq!(result.catalog.lots[0].code, "One01");
        assert_eq!(result.posts.len(), 2);
        assert_eq!(result.posts[0].commands.len(), 1);
        assert_eq!(result.posts[0].commands[0].kind, "bid");
        assert_eq!(result.posts[0].commands[0].amount, Some(200_000));
        // 远端导入以稳定数字账号键作为命令主体。
        assert_eq!(result.posts[0].commands[0].actor.as_deref(), Some("bidder-uid"));
        // 编辑过的帖子不能创建竞价或命令。
        assert!(result.posts[1].ignored);
        assert!(result.posts[1].commands.is_empty());
        assert!(result.warnings.iter().any(|warning| warning.code == "edited_post_ignored"));
    }

    #[test]
    fn continuation_placeholder_must_not_carry_lots() {
        let auction_id = AuctionId::from_uuid(Uuid::from_u128(7));
        let first = format!(
            "auction-catalog-v1:{}\nOne-Handed\n[One01] Test rapier (seller: alice) — Start: 50k",
            Uuid::from_u128(7)
        );
        let marker = forum_catalog_page_marker(auction_id, 2);
        let empty = format!("{FORUM_EMPTY_CATALOG_PAGE_NOTICE}\n{marker}");
        let drifted = format!("{empty}\nOne-Handed\n[One02] Test axe (seller: alice) — Start: 50k");

        assert!(
            parse_thread(vec![post("1", "cataloger", &first), post("2", "cataloger", &empty)])
                .is_ok()
        );
        assert!(
            parse_thread(vec![post("1", "cataloger", &first), post("2", "cataloger", &drifted)])
                .is_err()
        );
    }

    #[test]
    fn material_flag_ignores_seller_names() {
        let result = parse_thread(vec![post(
            "1",
            "cataloger",
            "One-Handed\n[One01] Test rapier (seller: Mat) (start: 50k)\n[One02] [Mat] Ore (seller: alice)",
        )])
        .expect("目录必须可解析");
        assert!(!result.catalog.lots[0].material);
        assert!(result.catalog.lots[1].material);
    }

    #[test]
    fn thread_reports_unknown_lot_without_creating_a_command() {
        let result = parse_thread(vec![
            post("1", "cataloger", "One-Handed\n[One01] Test rapier (seller: alice) — Start: 50k"),
            post("2", "bidder", "Bad99 100k"),
        ])
        .expect("未知拍品代码属于可定位警告而非整页失败");
        assert!(result.posts[0].commands.is_empty());
        assert!(result.warnings.iter().any(|warning| warning.code == "unknown_lot"));
    }

    #[test]
    fn thread_rejects_duplicate_catalog_codes_and_empty_threads() {
        let duplicate = post(
            "1",
            "cataloger",
            "One-Handed\n[One01] First (seller: alice) — Start: 50k\n[One01] Duplicate (seller: alice) — Start: 50k",
        );
        assert!(parse_thread(vec![duplicate]).is_err());
        assert!(parse_thread(Vec::new()).is_err());
    }
}
