//! PM 固定目标、身份与纯文本证明；任何未知操作字段均失败关闭。

use std::collections::BTreeMap;
use std::collections::HashSet;

use auction_application::forum::{ForumPmError, ForumPmMessage};
use scraper::Html;
use scraper::{ElementRef, Node};
use url::Url;

use crate::clients::ehentai::forms::{same_origin, valid_topic_id};
use crate::safe_diagnostics;

/// PM 页面的常量 selector；源码字面量解析失败按协议漂移失败关闭，诊断只在首次失败时记录。
macro_rules! pm_selector {
    ($css:literal) => {
        $crate::html::static_selector!("forum_pm", "build_selector", $css)
            .map_err(|()| ::auction_application::forum::ForumPmError::Protocol)
    };
}
pub(super) use pm_selector;

pub(super) fn validate_message(message: &ForumPmMessage) -> Result<(), ForumPmError> {
    if !valid_topic_id(&message.recipient_forum_account_id) {
        return Err(ForumPmError::InvalidRecipient);
    }
    if message.notification_id.is_nil()
        || message.title != format!("Outbid {}", message.notification_id.simple())
        || !(2..=2048).contains(&message.body.len())
        // 与构建端同一不变量：通知行必须完整出现，不能只凭 UUID 出现在任意文本中。
        || !message.body.contains(&format!("Notification: {}.", message.notification_id))
        || message.body.bytes().any(|b| !(0x20..=0x7e).contains(&b) || b"[]<>".contains(&b))
        || message.body != message.body.trim()
    {
        return Err(ForumPmError::Protocol);
    }
    Ok(())
}

/// 仅接受同源 index.php；session 参数只在内存解析并立即去除，绝不作为下一请求目标。
pub(super) fn read_link(
    base: &Url,
    reference: &str,
    allowed: &[&str],
) -> Result<(Url, BTreeMap<String, String>), ForumPmError> {
    let mut url = base.join(reference).map_err(safe_diagnostics::warn_map(
        "forum_pm",
        "resolve_read_link",
        || ForumPmError::Protocol,
    ))?;
    if !same_origin(base, &url)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/index.php"
        || url.fragment().is_some()
    {
        return Err(ForumPmError::Protocol);
    }
    let mut pairs = BTreeMap::new();
    for (key, value) in url.query_pairs() {
        // 解码后的值会参与身份比较并可能被再次拼进查询串；任何查询/片段分隔符都意味着
        // 原始百分号编码试图移动参数边界，直接失败关闭而不是按解码值信任。
        if pairs.len() >= 8
            || value.len() > 1024
            || value.contains(['?', '#', '&', '='])
            || (key != "s" && !allowed.contains(&key.as_ref()))
            || pairs.insert(key.into_owned(), value.into_owned()).is_some()
        {
            return Err(ForumPmError::Protocol);
        }
    }
    pairs.remove("s");
    url.set_query(None);
    url.query_pairs_mut().extend_pairs(pairs.iter());
    Ok((url, pairs))
}

pub(super) fn profile_id(base: &Url, reference: &str) -> Result<String, ForumPmError> {
    let (_, pairs) = read_link(base, reference, &["showuser"])?;
    let value =
        pairs.get("showuser").filter(|v| valid_topic_id(v)).ok_or(ForumPmError::Protocol)?;
    Ok(value.clone())
}

/// 只有同一 origin 的论坛 index.php 链接才算候选；外部或其它路径的同名参数不参与身份判断，
/// 否则一条无关链接就会让整页按协议漂移失败。
pub(super) fn has_query(base: &Url, reference: &str, key: &str) -> bool {
    base.join(reference).is_ok_and(|url| {
        same_origin(base, &url)
            && url.path() == "/index.php"
            && url.query_pairs().any(|(k, _)| k == key)
    })
}

pub(super) fn sender_identity(document: &Html, base: &Url) -> Result<String, ForumPmError> {
    let navigation_selector = pm_selector!("#userlinks")?;
    let mut navigation = document.select(navigation_selector);
    let navigation_node = navigation.next().ok_or(ForumPmError::Protocol)?;
    if navigation.next().is_some() {
        return Err(ForumPmError::Protocol);
    }
    let mut identities = HashSet::new();
    for link in navigation_node.select(pm_selector!("a[href]")?) {
        let reference = link.attr("href").ok_or(ForumPmError::Protocol)?;
        if has_query(base, reference, "showuser") {
            identities.insert(profile_id(base, reference)?);
        }
    }
    if identities.len() != 1 {
        return Err(ForumPmError::Protocol);
    }
    identities.into_iter().next().ok_or(ForumPmError::Protocol)
}

/// 只接受文本与 br；不把图片、隐藏控件、引用或脚本当作完整冻结正文。
pub(super) fn plain_body(element: ElementRef<'_>) -> Result<String, ForumPmError> {
    let mut result = String::new();
    for node in element.descendants().skip(1) {
        match node.value() {
            Node::Text(text) => result.push_str(text),
            Node::Element(value) if value.name() == "br" => result.push('\n'),
            _ => return Err(ForumPmError::Protocol),
        }
        if result.len() > 8192 {
            return Err(ForumPmError::Protocol);
        }
    }
    // 冻结正文是单行 ASCII；仅消除 HTML 布局产生的 ASCII 空白，不折叠非 ASCII 字符。
    if !result.is_ascii() {
        return Err(ForumPmError::Protocol);
    }
    Ok(normalize(&result))
}

pub(super) fn normalize(value: &str) -> String {
    let value = value.trim_ascii();
    let mut normalized = String::with_capacity(value.len());
    for word in value.split_ascii_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    normalized
}

#[cfg(test)]
mod tests {
    use auction_application::forum::{ForumPmError, ForumPmMessage};
    use scraper::{Html, Selector};
    use url::Url;

    use super::{
        has_query, normalize, plain_body, profile_id, read_link, sender_identity, validate_message,
    };

    fn base() -> Url {
        Url::parse("https://forums.e-hentai.org/index.php?act=Msg").unwrap()
    }

    fn message() -> ForumPmMessage {
        let notification_id = uuid::Uuid::from_u128(0x1234);
        ForumPmMessage {
            notification_id,
            recipient_forum_account_id: "100".into(),
            title: format!("Outbid {}", notification_id.simple()),
            body: format!("You were outbid. Notification: {notification_id}."),
        }
    }

    #[test]
    fn frozen_message_accepts_only_the_canonical_shape() {
        assert_eq!(validate_message(&message()), Ok(()));
        let mutations: [fn(&mut ForumPmMessage); 9] = [
            |m| m.recipient_forum_account_id = "0".into(),
            |m| m.recipient_forum_account_id = "abc".into(),
            |m| m.notification_id = uuid::Uuid::nil(),
            |m| m.title = "Outbid x".into(),
            |m| m.body = "x".into(),
            |m| m.body.push_str(" [b]"),
            |m| m.body.push_str(" <i>"),
            |m| m.body.push('\n'),
            |m| m.body.insert(0, ' '),
        ];
        for (index, mutate) in mutations.into_iter().enumerate() {
            let mut changed = message();
            mutate(&mut changed);
            // 前两项是收件人账号错误，其余是冻结文本漂移。
            let expected =
                if index < 2 { ForumPmError::InvalidRecipient } else { ForumPmError::Protocol };
            assert_eq!(validate_message(&changed), Err(expected), "{index}");
        }
    }

    #[test]
    fn read_link_strips_session_and_rejects_foreign_or_ambiguous_links() {
        let (url, pairs) =
            read_link(&base(), "index.php?s=abc&act=Msg&CODE=01", &["act", "CODE"]).unwrap();
        assert_eq!(url.as_str(), "https://forums.e-hentai.org/index.php?CODE=01&act=Msg");
        assert_eq!(pairs.len(), 2);
        let too_many = (0..9).map(|i| format!("k{i}=1")).collect::<Vec<_>>().join("&");
        let long = format!("index.php?act={}", "a".repeat(1025));
        for reference in [
            "https://evil.example/index.php?act=Msg",
            "http://forums.e-hentai.org/index.php?act=Msg",
            "https://user@forums.e-hentai.org/index.php?act=Msg",
            "other.php?act=Msg",
            "index.php?act=Msg#frag",
            "index.php?act=Msg&act=Msg",
            "index.php?unknown=1",
            "index.php?act=a%26b",
            "index.php?act=a%3Db",
            "index.php?act=a%23b",
            "index.php?act=a%3Fb",
            too_many.as_str(),
            long.as_str(),
        ] {
            assert!(read_link(&base(), reference, &["act"]).is_err(), "{reference}");
        }
    }

    #[test]
    fn profile_links_need_a_single_positive_showuser() {
        assert_eq!(profile_id(&base(), "index.php?showuser=42&s=x").unwrap(), "42");
        for reference in [
            "index.php?showuser=0",
            "index.php?showuser=a",
            "index.php?act=Msg",
            "index.php?showuser=1&showuser=1",
        ] {
            assert!(profile_id(&base(), reference).is_err(), "{reference}");
        }
        assert!(has_query(&base(), "index.php?showuser=1", "showuser"));
        assert!(!has_query(&base(), "https://evil.example/index.php?showuser=1", "showuser"));
        assert!(!has_query(&base(), "other.php?showuser=1", "showuser"));
        assert!(!has_query(&base(), "index.php?x=1", "showuser"));
    }

    #[test]
    fn sender_identity_requires_one_navigation_with_one_distinct_user() {
        let identity = |html: &str| sender_identity(&Html::parse_document(html), &base());
        let links = |inner: &str| format!(r#"<div id="userlinks">{inner}</div>"#);
        assert_eq!(
            identity(&links(r#"<a href="index.php?showuser=7">a</a><a href="index.php?showuser=7&s=1">b</a><a href="/other">c</a><a href="https://x.example/?showuser=9">d</a>"#)).unwrap(),
            "7"
        );
        for html in [
            "<p>none</p>".to_owned(),
            links("<a href='/x'>x</a>"),
            links(r#"<a href="index.php?showuser=7">a</a><a href="index.php?showuser=8">b</a>"#),
            format!(
                "{}{}",
                links(r#"<a href="index.php?showuser=7">a</a>"#),
                links(r#"<a href="index.php?showuser=7">a</a>"#)
            ),
        ] {
            assert_eq!(identity(&html), Err(ForumPmError::Protocol), "{html}");
        }
    }

    #[test]
    fn plain_body_keeps_text_and_br_only() {
        let body = |html: &str| {
            let document = Html::parse_fragment(html);
            let element = document.select(&Selector::parse("div").unwrap()).next().unwrap();
            plain_body(element)
        };
        assert_eq!(body("<div>  a   b<br>c\n d </div>").unwrap(), "a b c d");
        for html in [
            "<div>a<img src=x></div>".to_owned(),
            "<div><b>a</b></div>".to_owned(),
            "<div>café</div>".to_owned(),
            format!("<div>{}</div>", "a".repeat(8193)),
        ] {
            assert_eq!(body(&html), Err(ForumPmError::Protocol));
        }
        assert_eq!(normalize("  x \t y\n"), "x y");
        assert_eq!(normalize(""), "");
    }
}
