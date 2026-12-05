//! Admin 论坛预览结果的边界校验与调试输出脱敏。

// 集成测试目标只含测试代码，断言直接解包。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use auction_application::admin::{
    AdminForumBidPost, AdminForumCatalog, AdminForumCommand, AdminForumLot, AdminForumPost,
    AdminForumPreviewError, AdminForumPreviewResult, AdminForumWarning,
};

fn lot() -> AdminForumLot {
    AdminForumLot {
        code: "Clo01".to_owned(),
        category: "Cloth".to_owned(),
        description: "Phase Robe".to_owned(),
        seller: Some("Seller".to_owned()),
        start_price: 100,
        material: false,
        current_bidder: Some("Bidder".to_owned()),
        current_price: Some(150),
    }
}

fn command() -> AdminForumCommand {
    AdminForumCommand {
        line: 1,
        text: "Clo01 200".to_owned(),
        actor: Some("Bidder".to_owned()),
        lot_codes: vec!["Clo01".to_owned()],
        kind: "bid".to_owned(),
        amount: Some(200),
        notify: None,
    }
}

fn warning() -> AdminForumWarning {
    AdminForumWarning {
        line: 2,
        code: "unknown_lot".to_owned(),
        message: "未知拍品".to_owned(),
        text: Some("Clo99 5".to_owned()),
        post_id: Some("p1".to_owned()),
    }
}

fn post() -> AdminForumBidPost {
    AdminForumBidPost {
        post: AdminForumPost {
            id: "p1".to_owned(),
            author_id: Some("42".to_owned()),
            author: Some("Bidder".to_owned()),
            text: "Clo01 200".to_owned(),
            edited: false,
        },
        commands: vec![command()],
        warnings: vec![warning()],
        ignored: false,
    }
}

fn preview() -> AdminForumPreviewResult {
    AdminForumPreviewResult {
        catalog_post_id: "c1".to_owned(),
        catalog_post_text: "catalog".to_owned(),
        catalog: AdminForumCatalog {
            categories: vec!["Cloth".to_owned()],
            lots: vec![lot()],
            warnings: vec![warning()],
        },
        posts: vec![post()],
        warnings: vec![warning()],
    }
}

#[test]
fn well_formed_previews_validate() {
    assert_eq!(preview().validate(), Ok(()));
    // 原始行允许行内制表符；编辑过的帖子警告可以没有行号。
    let mut tabbed = preview();
    tabbed.posts[0].commands[0].text = "Clo01\t200".to_owned();
    tabbed.warnings[0].line = 0;
    tabbed.warnings[0].code = "edited_post_ignored".to_owned();
    assert_eq!(tabbed.validate(), Ok(()));
}

#[test]
fn malformed_previews_fail_closed() {
    type Mutation = fn(&mut AdminForumPreviewResult);
    let mutations: Vec<(&str, Mutation)> = vec![
        ("无拍品", |p| p.catalog.lots.clear()),
        ("目录帖 id 为空", |p| p.catalog_post_id.clear()),
        ("目录正文为空", |p| p.catalog_post_text.clear()),
        ("目录正文过长", |p| p.catalog_post_text = "x".repeat(1_000_001)),
        ("类别过多", |p| p.catalog.categories = vec!["c".to_owned(); 257]),
        ("类别含控制字符", |p| p.catalog.categories = vec!["a\nb".to_owned()]),
        ("拍品代码过长", |p| p.catalog.lots[0].code = "C".repeat(17)),
        ("起拍价非正", |p| p.catalog.lots[0].start_price = 0),
        ("当前价非正", |p| p.catalog.lots[0].current_price = Some(0)),
        ("卖家含控制字符", |p| p.catalog.lots[0].seller = Some("a\tb".to_owned())),
        ("出价人过长", |p| p.catalog.lots[0].current_bidder = Some("b".repeat(257))),
        ("拍品数过多", |p| p.catalog.lots = vec![lot(); 10_001]),
        ("帖子数过多", |p| p.posts = vec![post(); 10_001]),
        ("警告数过多", |p| p.warnings = vec![warning(); 20_001]),
        ("目录警告数过多", |p| p.catalog.warnings = vec![warning(); 20_001]),
        ("单帖命令过多", |p| p.posts[0].commands = vec![command(); 1_001]),
        ("单帖警告过多", |p| p.posts[0].warnings = vec![warning(); 1_001]),
        ("命令总数过多", |p| {
            p.posts = vec![post(); 21];
            for item in &mut p.posts {
                item.commands = vec![command(); 1_000];
            }
        }),
        ("文本总量过大", |p| {
            p.posts = vec![post(); 9];
            for item in &mut p.posts {
                item.post.text = "x".repeat(1_000_000);
            }
        }),
        ("帖子 id 为空", |p| p.posts[0].post.id.clear()),
        ("作者含控制字符", |p| p.posts[0].post.author = Some("a\nb".to_owned())),
        ("命令行号为零", |p| p.posts[0].commands[0].line = 0),
        ("命令文本含换行", |p| p.posts[0].commands[0].text = "a\nb".to_owned()),
        ("命令文本为空", |p| p.posts[0].commands[0].text.clear()),
        ("命令金额非正", |p| p.posts[0].commands[0].amount = Some(-1)),
        ("命令拍品码过多", |p| {
            p.posts[0].commands[0].lot_codes = vec!["Clo01".to_owned(); 65];
        }),
        ("命令种类为空", |p| p.posts[0].commands[0].kind.clear()),
        ("命令通知过长", |p| p.posts[0].commands[0].notify = Some("n".repeat(65))),
        ("警告行号为零且非编辑", |p| p.posts[0].warnings[0].line = 0),
        ("警告码为空", |p| p.warnings[0].code.clear()),
        ("警告消息过长", |p| p.warnings[0].message = "m".repeat(1_025)),
        ("警告原文含换行", |p| p.warnings[0].text = Some("a\u{2028}b".to_owned())),
        ("警告帖 id 过长", |p| p.catalog.warnings[0].post_id = Some("p".repeat(257))),
    ];
    for (name, mutate) in mutations {
        let mut candidate = preview();
        mutate(&mut candidate);
        assert_eq!(candidate.validate(), Err(AdminForumPreviewError::ParseFailed), "{name}");
    }
}

#[test]
fn debug_output_reports_sizes_instead_of_raw_forum_text() {
    let rendered = format!(
        "{:?}{:?}{:?}{:?}{:?}{:?}{:?}",
        preview(),
        lot(),
        command(),
        warning(),
        post(),
        post().post,
        preview().catalog,
    );
    for secret in ["Seller", "Bidder", "Phase Robe", "Clo01 200", "Clo99 5", "catalog\""] {
        assert!(!rendered.contains(secret), "{secret} 不应出现在调试输出：{rendered}");
    }
}
