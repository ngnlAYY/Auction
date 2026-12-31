//! 真实客户端只访问回环替身；通知载荷覆盖层与真实采集结构分开。

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use auction_application::admin::{AdminCredentialRuntimeOwnership, AdminCredentialRuntimeWriter};
use auction_application::core::{ApplicationError, ApplicationFuture};
use auction_application::forum::{
    ForumCredentialAvailability, ForumPmMessage, ForumPmSender, ForumRenderedPost,
    ForumTargetProfileReader,
};
use auction_application::settlement::{InternalEvidenceError, MailRuntimeBinding};
use auction_domain::World;
use auction_integrations::{
    ehentai::{
        EhentaiClient, EhentaiClientConfig, EhentaiCookie, EhentaiCredentialSet,
        EhentaiErrorCategory, EhentaiGateway,
    },
    mooglemail::{
        MoogleMailClient, MoogleMailClientConfig, MoogleMailCookie, MoogleMailErrorCategory,
        MoogleMailWorld,
    },
};
use auction_test_support::forum::{Fault, ForumDouble};
use auction_time::Timestamp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

fn cookie() -> EhentaiCookie {
    EhentaiCookie::from_bytes(b"ipb_member_id=fixture; ipb_pass_hash=fixture").unwrap()
}

fn client(server: &ForumDouble) -> EhentaiClient {
    let mut config = EhentaiClientConfig::production().unwrap();
    config.endpoint = server.endpoint();
    config.minimum_request_interval = Duration::from_millis(1);
    config.request_timeout = Duration::from_millis(200);
    config.test_board_mode = true;
    EhentaiClient::with_config(config).unwrap()
}

fn gateway(server: &ForumDouble) -> EhentaiGateway {
    EhentaiGateway::new(
        Arc::new(client(server)),
        EhentaiCredentialSet::from_cookies(vec![cookie()]).unwrap(),
    )
    .unwrap()
}

/// 在真实 Sent 列表里合成一个带排序参数的第二页链接（st=50），并把同一列表挂为第二页；
/// 规范化后只应按默认排序读取一次 st=50。
fn mount_second_pm_sent_page(server: &ForumDouble) {
    let list = include_str!("../fixtures/forum/pm-sent-list.html");
    let pagination = "<a href=\"https://forums.e-hentai.org/index.php?act=Msg&amp;CODE=01\
                      &amp;VID=sent&amp;sort=msg_date&amp;st=50\">2</a><!-- INBOX TABLE -->";
    let first = list.replace("<!-- INBOX TABLE -->", pagination);
    server.set_pm_sent_page(0, first.clone());
    server.set_pm_sent_page(50, first);
}

fn message() -> ForumPmMessage {
    let notification_id = uuid::Uuid::parse_str("00000000-0000-4000-8000-000000000001").unwrap();
    ForumPmMessage {
        notification_id,
        recipient_forum_account_id: "100".into(),
        title: format!("Outbid {}", notification_id.simple()),
        // 与应用层端口同一不变量：正文必须含完整的 `Notification: <id>.` 通知行。
        body: format!("Outbid notice. Notification: {notification_id}."),
    }
}

#[tokio::test]
async fn fetches_captured_topic_and_explicit_page_zero() {
    let server = ForumDouble::start().await.unwrap();
    let result = client(&server).fetch_topic(World::Main, "302133", &cookie()).await.unwrap();
    assert_eq!(result.catalog_post_id, "6987908");
    assert!(!result.catalog.lots.is_empty());
    // `rustls-no-provider` 需要进程级默认 provider；并行测试不能假设生产客户端已先安装。
    let _ = rustls::crypto::ring::default_provider().install_default();
    let transport = reqwest::Client::new();
    let response = transport
        .get(server.endpoint().join("index.php?showtopic=302133&st=0").unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let page = response.text().await.unwrap();
    // 解析已由上面的真实客户端覆盖；这里只证明显式 st=0 与缺省首页是同一正文。
    let default_page = transport
        .get(server.endpoint().join("index.php?showtopic=302133").unwrap())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(page, default_page);
    server.set_topic_page(20, page.clone());
    assert_eq!(
        transport
            .get(server.endpoint().join("index.php?showtopic=302133&st=20").unwrap())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        page
    );
    assert_eq!(
        transport
            .get(server.endpoint().join("index.php?showtopic=302133&st=40").unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        501
    );
    assert_eq!(
        transport
            .get(server.endpoint().join("index.php?showtopic=302133&st=bad").unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
}

#[tokio::test]
async fn real_client_follows_st_pagination_and_rejects_deleted_tail_post() {
    let server = ForumDouble::start().await.unwrap();
    let capture = include_str!("../fixtures/forum/topic-302133.html");
    let document = scraper::Html::parse_document(capture);
    let selector = scraper::Selector::parse(".postcolor").unwrap();
    let post = document.select(&selector).next().unwrap();
    let original = post.html();
    let normalized = document.root_element().html();
    // 单页真实结构的明确测试覆盖层：保留真实目录，另加 19 个无命令楼层形成满页。
    let extra = (1..20)
        .map(|index| {
            format!("<div class=\"postcolor\" id=\"post-{}\">System log</div>", 6987908 + index)
        })
        .collect::<String>();
    // 真实 IPB 的页码导航位于帖子正文之外；放在 `.postcolor` 中会被解析器正确视为用户内容并忽略。
    let navigation = "<a href=\"index.php?showtopic=302133&amp;st=20\">2</a>";
    let first_page = normalized.replace("</body>", &format!("{extra}{navigation}</body>"));
    server.set_topic_page(0, first_page);
    let tail = normalized
        .replace(&original, "<div class=\"postcolor\" id=\"post-6987928\">System log</div>")
        .replace("6987908", "6987928");
    server.set_topic_page(20, tail.clone());
    let result = client(&server)
        .fetch_topic_incremental(World::Main, "302133", &cookie(), None, 2)
        .await
        .unwrap();
    assert_eq!(result.preview.catalog_post_id, "6987908");
    assert_eq!(result.fixed_post_numbers, [2]);
    assert_eq!(result.post_numbers.first(), Some(&3));
    assert_eq!(result.post_numbers.last(), Some(&21));
    assert!(server.requests().iter().any(|path| path.contains("st=20")));
    server.set_topic_page(20, tail.replace("class=\"postcolor\"", "class=\"deleted\""));
    assert_eq!(
        client(&server)
            .fetch_topic_incremental(World::Main, "302133", &cookie(), None, 2)
            .await
            .unwrap_err()
            .category(),
        EhentaiErrorCategory::ProtocolDrift
    );
}

#[tokio::test]
async fn reconciles_real_pm_list_and_detail_structure_with_frozen_test_payload() {
    let server = ForumDouble::start().await.unwrap();
    let message = message();
    server.set_pm_payload(&message.title, &message.body);
    let result = gateway(&server).reconcile(World::Main, &message, "1000001").await;
    assert!(result.is_ok(), "{result:?}; requests={:?}", server.requests());
    let receipt = result.unwrap().unwrap();
    assert_eq!(receipt.sent_message_id, "1558026");
    assert_eq!(receipt.message, message);
    let requests = server.requests();
    // 单页 Sent 只读一次列表与一次详情；表头排序链接是第 0 页的变体，不再逐一读取。
    assert_eq!(requests.iter().filter(|path| path.contains("CODE=01")).count(), 1, "{requests:?}");
    assert_eq!(requests.iter().filter(|path| path.contains("CODE=03")).count(), 1, "{requests:?}");
    assert!(requests.iter().any(|path| path.contains("CODE=03") && path.contains("MSID=1558026")));
    assert!(!requests.iter().any(|path| path.contains("sort=")));
    assert_eq!(server.write_requests(), 0);
}

#[tokio::test]
async fn pm_reconciliation_follows_real_pagination_and_ignores_sort_links() {
    let server = ForumDouble::start().await.unwrap();
    let message = message();
    server.set_pm_payload(&message.title, &message.body);
    mount_second_pm_sent_page(&server);

    let receipt = gateway(&server).reconcile(World::Main, &message, "1000001").await.unwrap();
    assert_eq!(receipt.unwrap().sent_message_id, "1558026");
    let requests = server.requests();
    assert_eq!(requests.iter().filter(|path| path.contains("CODE=01")).count(), 2, "{requests:?}");
    assert_eq!(requests.iter().filter(|path| path.contains("st=50")).count(), 1, "{requests:?}");
    assert!(!requests.iter().any(|path| path.contains("sort=")), "{requests:?}");
}

/// 把 Sent 列表挂成 `pages` 页，每页都带全部页码链接；目标私信只留在 `target_page`。
fn mount_pm_sent_pages(server: &ForumDouble, pages: u64, target_page: u64) {
    let list = include_str!("../fixtures/forum/pm-sent-list.html");
    // 倒序给出链接，证明读取顺序由偏移决定而不是文档顺序。
    let links = (1..pages)
        .rev()
        .map(|page| {
            format!(
                "<a href=\"https://forums.e-hentai.org/index.php?act=Msg&amp;CODE=01\
                 &amp;VID=sent&amp;st={}\">{}</a>",
                page * 50,
                page + 1
            )
        })
        .collect::<String>();
    let page_with_target = list.replace("<!-- INBOX TABLE -->", &links);
    let other = page_with_target.replace("夹具私信主题", "unrelated subject");
    assert_ne!(page_with_target, other, "夹具主题必须可替换");
    for page in 0..pages {
        let html = if page == target_page { &page_with_target } else { &other };
        server.set_pm_sent_page(page * 50, html.clone());
    }
}

/// 本次运行读取过的 Sent 列表偏移，按请求顺序。
fn pm_sent_offsets(server: &ForumDouble) -> Vec<u64> {
    server
        .requests()
        .iter()
        .filter(|path| path.contains("CODE=01"))
        .map(|path| {
            let query = path.split_once('?').map_or("", |(_, query)| query);
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("st="))
                .map_or(0, |offset| offset.parse().unwrap())
        })
        .collect()
}

/// 保护不变量 4：Sent 箱超过扫描窗口时，窗口内的回执仍可证明，窗口外只算“未证明”而不报错重试。
#[tokio::test]
async fn pm_reconciliation_reads_only_the_newest_window_of_a_long_sent_box() {
    let server = ForumDouble::start().await.unwrap();
    let message = message();
    server.set_pm_payload(&message.title, &message.body);
    let window = (0..8).map(|page| page * 50).collect::<Vec<u64>>();

    mount_pm_sent_pages(&server, 13, 1);
    let receipt = gateway(&server).reconcile(World::Main, &message, "1000001").await.unwrap();
    assert_eq!(receipt.unwrap().sent_message_id, "1558026");
    assert_eq!(pm_sent_offsets(&server), window);

    let server = ForumDouble::start().await.unwrap();
    server.set_pm_payload(&message.title, &message.body);
    mount_pm_sent_pages(&server, 13, 8);
    let receipt = gateway(&server).reconcile(World::Main, &message, "1000001").await.unwrap();
    assert!(receipt.is_none(), "窗口外的私信不能被当作已证明");
    assert_eq!(pm_sent_offsets(&server), window);
    assert_eq!(server.write_requests(), 0);
}

/// owner 第 `fail_from` 次复核起失败，但不报告永久失效；用于只在资料解析之后触发复核失败。
struct FailingOwnership {
    checks: AtomicUsize,
    fail_from: usize,
}

impl AdminCredentialRuntimeOwnership for FailingOwnership {
    fn check(&self) -> ApplicationFuture<'_, ()> {
        let check = self.checks.fetch_add(1, Ordering::SeqCst) + 1;
        Box::pin(async move {
            if check >= self.fail_from {
                return Err(ApplicationError::CapabilityUnavailable("owner 复核失败"));
            }
            Ok(())
        })
    }

    fn is_valid(&self) -> bool {
        true
    }

    fn mail_runtime_binding(&self) -> Option<MailRuntimeBinding> {
        None
    }

    fn revoke_internal_use(&self) {}
}

#[derive(Default)]
struct CountingInvalidation(AtomicUsize);

impl AdminCredentialRuntimeWriter for CountingInvalidation {
    fn mark_invalid(&self, _credential_id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

/// 资料页读取成功、随后的 owner 复核失败：只算暂时不可用，不得把有效 Cookie 持久标记为失效。
#[tokio::test]
async fn profile_owner_recheck_failure_keeps_the_forum_cookie() {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut config = EhentaiClientConfig::production().unwrap();
    config.endpoint = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
    config.minimum_request_interval = Duration::from_millis(1);
    let page = "<html><body><div class=\"page\"><div><div class=\"borderwrap\">\
                <div id=\"profilename\">FixturePlayer</div><div id=\"profile-options\"></div></div>\
                <a href=\"index.php?act=Msg&amp;CODE=4&amp;MID=100\">Send a Personal Message</a>\
                </div></div></body></html>";
    let serve = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 4096];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{page}",
            page.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    });
    // 前两次是资料 GET 自身的读前、读后复核；第三次在资料解析成功之后。
    let ownership = Arc::new(FailingOwnership { checks: AtomicUsize::new(0), fail_from: 3 });
    let invalidation = Arc::new(CountingInvalidation::default());
    let gateway = EhentaiGateway::new(
        Arc::new(EhentaiClient::with_config(config).unwrap()),
        EhentaiCredentialSet::from_owned_runtime_cookies(
            vec![(Uuid::from_u128(1), "ehentai:shared".to_owned(), cookie())],
            invalidation.clone(),
            ownership.clone(),
        )
        .unwrap(),
    )
    .unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let error = gateway.read_target_profile("100".to_owned(), deadline).await.unwrap_err();
    serve.await.unwrap();
    assert_eq!(error, InternalEvidenceError::Unavailable);
    assert_eq!(ownership.checks.load(Ordering::SeqCst), 3);
    assert_eq!(invalidation.0.load(Ordering::SeqCst), 0, "不得回写 Cookie 失效");
    assert!(gateway.has_available_forum_credential(World::Main));
}

/// 只应答写信页的回环端点，记录每个请求行。
async fn compose_endpoint() -> (url::Url, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let hidden = [
        ("act", "Msg"),
        ("CODE", "04"),
        ("MODE", "01"),
        ("post_key", "pk"),
        ("auth_key", "ak"),
        ("OID", ""),
        ("removeattachid", "0"),
    ]
    .map(|(name, value)| format!("<input type=\"hidden\" name=\"{name}\" value=\"{value}\">"))
    .concat();
    let page = format!(
        "<div id=\"userlinks\"><a href=\"index.php?showuser=1000001\">me</a></div>\
         <form name=\"REPLIER\" method=\"post\" action=\"index.php?act=Msg&amp;CODE=04&amp;MID=100\">\
         {hidden}<input type=\"text\" name=\"entered_name\" value=\"Alice\">\
         <select name=\"from_contact\"><option value=\"-\">-</option></select>\
         <input type=\"text\" name=\"msg_title\" value=\"\"><textarea name=\"Post\"></textarea>\
         <input type=\"submit\" name=\"submit\" value=\"Send Message\"></form>"
    );
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).await.unwrap();
            let line = String::from_utf8_lossy(&request[..read]).lines().next().map(str::to_owned);
            recorded.lock().unwrap().extend(line);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{page}",
                page.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    (endpoint, requests)
}

/// 发送名额之后的 owner 复核在 prepare 阶段（第三次）完成；发送对象持锁后的复核（第四次）
/// 仍拦住 POST，并作为错误交给调用方按结果未知处理。
#[tokio::test]
async fn pm_owner_loss_before_and_after_the_fence_never_posts() {
    for (fail_from, prepared) in [(3, false), (4, true)] {
        let (endpoint, requests) = compose_endpoint().await;
        let mut config = EhentaiClientConfig::production().unwrap();
        config.endpoint = endpoint;
        config.minimum_request_interval = Duration::from_millis(1);
        let ownership = Arc::new(FailingOwnership { checks: AtomicUsize::new(0), fail_from });
        let gateway = EhentaiGateway::new(
            Arc::new(EhentaiClient::with_config(config).unwrap()),
            EhentaiCredentialSet::from_owned_runtime_cookies(
                vec![(Uuid::from_u128(1), "ehentai:shared".to_owned(), cookie())],
                Arc::new(CountingInvalidation::default()),
                ownership,
            )
            .unwrap(),
        )
        .unwrap();

        match gateway.prepare(World::Main, &message()).await {
            Ok(pm) => {
                assert!(prepared, "fence 之前的复核失败不得交出发送对象");
                assert!(pm.send().await.is_err());
            }
            Err(error) => assert!(!prepared, "{error:?}"),
        }
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("GET "));
    }
}

#[tokio::test]
async fn pm_reconciliation_preserves_sender_recipient_body_and_missing_proof_boundaries() {
    let server = ForumDouble::start().await.unwrap();
    let message = message();
    server.set_pm_payload(&message.title, &message.body);
    assert!(gateway(&server).reconcile(World::Main, &message, "1000002").await.is_err());
    let mut wrong_recipient = message.clone();
    wrong_recipient.recipient_forum_account_id = "999".into();
    assert!(gateway(&server).reconcile(World::Main, &wrong_recipient, "1000001").await.is_err());
    server.set_pm_payload(&message.title, "different frozen body");
    assert!(gateway(&server).reconcile(World::Main, &message, "1000001").await.is_err());
    server.set_pm_payload("different subject", &message.body);
    assert!(gateway(&server).reconcile(World::Main, &message, "1000001").await.unwrap().is_none());
    assert_eq!(server.write_requests(), 0);
}

#[tokio::test]
async fn topic_reads_classify_login_timeout_drift_and_deleted_post() {
    let server = ForumDouble::start().await.unwrap();
    for (fault, expected) in [
        (Fault::CookieInvalid, EhentaiErrorCategory::SessionExpired),
        (Fault::Timeout(Duration::from_secs(1)), EhentaiErrorCategory::RemoteTemporary),
        (Fault::ProtocolDrift, EhentaiErrorCategory::ProtocolDrift),
        (Fault::DeletedPost, EhentaiErrorCategory::ProtocolDrift),
    ] {
        server.set_fault(Some(fault));
        let error =
            client(&server).fetch_topic(World::Main, "302133", &cookie()).await.unwrap_err();
        assert_eq!(error.category(), expected);
        assert!(!error.write_started());
    }
    server.set_fault(None);
    assert!(client(&server).fetch_topic(World::Main, "302133", &cookie()).await.is_ok());
}

#[tokio::test]
async fn real_battle_capture_is_classified_by_mail_client() {
    let server = ForumDouble::start().await.unwrap();
    server.set_fault(Some(Fault::Battle));
    // 邮件客户端的真实战斗识别边界；替身不把论坛响应误分类成论坛战斗状态。
    let mail = MoogleMailClient::with_config(MoogleMailClientConfig {
        endpoint: server.endpoint(),
        maximum_response_bytes: 8 * 1024 * 1024,
        minimum_request_interval: Duration::from_millis(1),
        request_timeout: Duration::from_millis(200),
    })
    .unwrap();
    let target = mail.inbox_page(MoogleMailWorld::Main, 0).unwrap();
    let cookie = MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture").unwrap();
    assert_eq!(
        mail.get(&target, &cookie).await.unwrap_err().category,
        MoogleMailErrorCategory::AccountBusy
    );
}

#[tokio::test]
async fn unsupported_write_forms_fail_and_unknown_posts_are_never_success() {
    let server = ForumDouble::start().await.unwrap();
    // `rustls-no-provider` 需要进程级默认 provider；并行测试不能假设生产客户端已先安装。
    let _ = rustls::crypto::ring::default_provider().install_default();
    let transport = reqwest::Client::new();
    for path in ["index.php?act=Post&CODE=03&t=302133", "index.php?act=msg"] {
        let target = server.endpoint().join(path).unwrap();
        assert_eq!(transport.get(target.clone()).send().await.unwrap().status(), 501);
        assert_eq!(transport.post(target.clone()).send().await.unwrap().status(), 501);
        server.set_fault(Some(Fault::WriteResultUnknown));
        let response = transport.post(target).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.text().await.unwrap().contains("unknown write outcome"));
        server.set_fault(None);
    }
    assert_eq!(server.write_requests(), 4);
    assert!(gateway(&server).prepare(World::Main, &message()).await.is_err());
    assert_eq!(server.write_requests(), 4);
    assert_eq!(
        transport
            .get(server.endpoint().join("index.php?act=Msg&CODE=03&VID=sent&MSID=999").unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        501
    );
}

#[tokio::test]
async fn login_and_battle_routes_replay_real_captures_without_write_support() {
    let server = ForumDouble::start().await.unwrap();
    // `rustls-no-provider` 需要进程级默认 provider；并行测试不能假设生产客户端已先安装。
    let _ = rustls::crypto::ring::default_provider().install_default();
    let transport = reqwest::Client::new();
    for (route, marker) in
        [("index.php?act=Login&CODE=00", "name=\"UserName\""), ("?s=Battle&ss=rb", "battle_main")]
    {
        let response = transport.get(server.endpoint().join(route).unwrap()).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.text().await.unwrap().contains(marker));
    }
    for route in [
        "index.php?showtopic=999",
        "index.php?showtopic=302133&st=0&st=20",
        "index.php?act=Login&CODE=01",
        "index.php?act=Msg&CODE=04&MID=100",
    ] {
        let status =
            transport.get(server.endpoint().join(route).unwrap()).send().await.unwrap().status();
        assert!(status == 501 || status == 400);
    }
}

/// 合成确认页：meta 刷新与链接各给一份帖子证明（真实回帖成功页无语料，结构取自生产证明解析口径）。
fn ack_page(refresh_post: &str, link_post: &str) -> String {
    format!(
        "<html><head><title>Please stand by...</title><meta http-equiv=\"refresh\" \
         content=\"2; url=index.php?showtopic=302133&amp;p={refresh_post}#entry{refresh_post}\">\
         </head><body><a href=\"index.php?showtopic=302133#entry{link_post}\">click here</a></body></html>"
    )
}

#[tokio::test]
async fn reply_publication_requires_consistent_proof_and_is_never_resent() {
    // 保护不变量 4：POST 已发出后，只有两份一致的证明才算成功；其余一律写入未知、只发一次 POST。
    let cases = [
        ("consistent_proof", ack_page("6987999", "6987999"), None, Some("6987999")),
        ("conflicting_proofs", ack_page("6987999", "6987998"), None, None),
        ("page_without_proof", "<html><body>Thanks.</body></html>".to_owned(), None, None),
        (
            "injected_unknown_outcome",
            ack_page("6987999", "6987999"),
            Some(Fault::WriteResultUnknown),
            None,
        ),
    ];
    for (label, page, fault, expected_post) in cases {
        let server = ForumDouble::start().await.unwrap();
        server.set_reply_ack(page);
        server.set_fault(fault);
        let result = client(&server)
            .reply_topic(
                World::Main,
                "302133",
                ForumRenderedPost { body: "reply body".to_owned() },
                &cookie(),
            )
            .await;
        match (result, expected_post) {
            (Ok(post), Some(post_id)) => {
                assert_eq!((post.thread_id.as_str(), post.post_id.as_str()), ("302133", post_id));
            }
            (Err(error), None) => {
                assert_eq!(error.category(), EhentaiErrorCategory::WriteUnknown, "{label}");
            }
            (other, _) => panic!("{label}: {other:?}"),
        }
        assert_eq!(server.write_requests(), 1, "{label}");
    }
}
