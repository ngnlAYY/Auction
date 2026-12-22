//! 主题解析的边界回归：任何一条超限回帖只降级为本行或本帖告警，同主题的其他出价照常解析。
//!
//! 页面由 HTML 构造，走与 `fetch_topic_scan` 相同的入口：`parse_html_page` 后 `parse_html_pages`
//! （内含 `validate` 自检）。

use auction_application::admin::{AdminForumBidPost, AdminForumPreviewResult};

use super::ForumPreviewAdapter;

const CATALOG: &str = "One-Handed<br />[One01] Test rapier (seller: alice) — Start: 50k";
const FIRST_EXTRA_POST: usize = 1;

fn row(post_id: u32, account_id: u32, name: &str, body: &str) -> String {
    format!(
        "<table><tr><td><span class=\"normalname\"><a href=\"https://forums.e-hentai.org/index.php?showuser={account_id}\">{name}</a></span></td><td><div class=\"postcolor\" id=\"post-{post_id}\">{body}</div></td></tr></table>"
    )
}

/// 目录首帖、一条正常出价、给定的附加回帖（作者为另一账号），以及附加帖之后的正常出价。
/// 前后两条正常出价必须始终在结果里。
fn parse_with(extra: &[String]) -> AdminForumPreviewResult {
    let mut rows = row(7_000_001, 1, "cataloger", CATALOG);
    rows.push_str(&row(7_000_002, 1_000_001, "EarlyBidder", "One01 150k"));
    for (index, body) in extra.iter().enumerate() {
        let post_id = 7_000_003 + u32::try_from(index).expect("帖子序号");
        rows.push_str(&row(post_id, 2_000_002, "Poster", body));
    }
    rows.push_str(&row(7_000_900, 1_000_003, "LateBidder", "One01 200k"));
    let adapter = ForumPreviewAdapter::new();
    let page = adapter
        .parse_html_page(&format!("<!DOCTYPE html><html><body>{rows}</body></html>"))
        .expect("页面可解析");
    let result = adapter.parse_html_pages(vec![page]).expect("超限回帖不得让整个主题解析失败");
    for (post_id, amount) in [("7000002", 150_000), ("7000900", 200_000)] {
        let post = result.posts.iter().find(|post| post.post.id == post_id).expect("正常出价帖");
        assert_eq!(post.commands[0].amount, Some(amount));
    }
    result
}

fn warning_codes(post: &AdminForumBidPost) -> Vec<(usize, &str)> {
    post.warnings.iter().map(|warning| (warning.line, warning.code.as_str())).collect()
}

#[test]
fn command_with_too_many_lot_codes_is_warned_without_losing_other_lines() {
    for action in ["100k", "start"] {
        let body = |count: usize| {
            vec![format!("One01 60k<br />{}{action}<br />One01 70k", "One01 ".repeat(count))]
        };
        let within = parse_with(&body(64));
        assert_eq!(within.posts[FIRST_EXTRA_POST].commands.len(), 3);

        let beyond = parse_with(&body(65));
        let post = &beyond.posts[FIRST_EXTRA_POST];
        // 其余命令保留原文行号：行号参与命令身份，降级不得让它漂移。
        assert_eq!(post.commands.iter().map(|command| command.line).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(warning_codes(post), [(2, "too_many_lots")]);
    }
}

#[test]
fn overlong_lines_and_posts_only_degrade_themselves() {
    let chat = parse_with(&["a".repeat(16_385), "b".repeat(1_100_000)]);
    assert_eq!(warning_codes(&chat.posts[FIRST_EXTRA_POST]), [(1, "invalid_command")]);
    assert_eq!(chat.posts[FIRST_EXTRA_POST + 1].post.text.len(), 1_000_000);

    let padded_code = format!("One{}01 100k", "-".repeat(16_400));
    let command = parse_with(&[format!("{padded_code}<br />One01 70k")]);
    let post = &command.posts[FIRST_EXTRA_POST];
    assert_eq!(post.commands.iter().map(|command| command.line).collect::<Vec<_>>(), [2]);
    assert_eq!(warning_codes(post), [(1, "line_too_long")]);
}

#[test]
fn posts_beyond_the_line_and_command_limits_keep_the_leading_part() {
    let chat = parse_with(&[format!("{}One01 70k", "a<br />".repeat(1_500))]);
    let post = &chat.posts[FIRST_EXTRA_POST];
    assert_eq!(post.warnings.len(), 1_000);
    assert_eq!(post.commands[0].line, 1_501, "告警达到上限后仍要解析后面的命令");

    let commands = parse_with(&["One01 70k<br />".repeat(1_002)]);
    let post = &commands.posts[FIRST_EXTRA_POST];
    assert_eq!(post.commands.len(), 1_000);
    assert_eq!(warning_codes(post), [(1_001, "too_many_commands")]);
}

/// 刷屏帖的累计告警按帖均分额度；其他玩家唯一的一条提示不会被挤掉。
#[test]
fn accumulated_warnings_are_shared_between_posts() {
    let mut extra = vec![vec!["a"; 1_000].join("<br />"); 30];
    extra.push("One01 70k please".to_owned());
    let result = parse_with(&extra);
    assert!(result.warnings.len() <= 10_000);
    assert_eq!(warning_codes(&result.posts[FIRST_EXTRA_POST + 30]), [(1, "extra_words")]);
}
