//! E-Hentai 隐藏表单提取、URL/origin 校验与响应协议判断。

use auction_application::forum::{
    ForumRenderedPost, ForumRenderedThread, ForumTopicMetadata, MAX_FORUM_RECONCILIATION_TITLES,
};
use reqwest::header::HeaderValue;
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use scraper::{Html, Selector};
use url::Url;

use super::credentials::EhentaiCookie;
use super::error::{EhentaiError, EhentaiOperation};
use super::{
    MAXIMUM_COOKIE_BYTES, MAXIMUM_FORM_FIELD_BYTES, MAXIMUM_FORM_FIELDS, MAXIMUM_FORUM_BODY_BYTES,
    MAXIMUM_FORUM_TITLE_RUNES,
};
use crate::html::static_selector;
use crate::safe_diagnostics;

pub(super) fn form_selector() -> Result<&'static Selector, ()> {
    static_selector!("forum_forms", "build_form_selector", "form")
}

pub(super) fn hidden_input_selector() -> Result<&'static Selector, ()> {
    static_selector!("forum_forms", "build_hidden_selector", "input[type='hidden'][name]")
}

pub(super) fn topic_title_selector() -> Result<&'static Selector, ()> {
    static_selector!("forum_forms", "build_title_selector", "[name='TopicTitle']")
}

pub(super) fn post_body_selector() -> Result<&'static Selector, ()> {
    static_selector!("forum_forms", "build_body_selector", "[name='Post']")
}

pub(super) fn link_selector() -> Result<&'static Selector, ()> {
    static_selector!("forum_forms", "build_link_selector", "a[href]")
}

pub(super) struct TopicForm {
    pub(super) action: Url,
    pub(super) referer: Url,
    pub(super) values: Vec<(String, String)>,
}

/// 已校验的回复/编辑表单；目标身份来自隐藏字段，不能由响应正文推断覆盖。
pub(super) struct PostForm {
    pub(super) action: Url,
    pub(super) referer: Url,
    pub(super) values: Vec<(String, String)>,
    /// 服务端编辑表单中的原始 BBCode；回复表单通常为空。
    pub(super) body: String,
    /// 只有首帖编辑表单携带主题标题与描述；不从本地期望值补齐。
    pub(super) metadata: Option<ForumTopicMetadata>,
}

/// 收集表单隐藏字段；名称或值不合法、字段数超限时整体拒绝（失败关闭）。
fn hidden_values(
    form: scraper::ElementRef<'_>,
    input_selector: &Selector,
) -> Option<Vec<(String, String)>> {
    let mut values = Vec::new();
    for input in form.select(input_selector) {
        let name = input.value().attr("name")?.to_owned();
        let value = input.value().attr("value").unwrap_or_default().to_owned();
        if !valid_form_field(&name, &value) || values.len() >= MAXIMUM_FORM_FIELDS {
            return None;
        }
        values.push((name, value));
    }
    Some(values)
}

pub(super) fn posting_form_values(
    form: scraper::ElementRef<'_>,
    input_selector: &Selector,
    title_selector: &Selector,
    post_selector: &Selector,
    board_id: i32,
) -> Option<Vec<(String, String)>> {
    if form.select(title_selector).next().is_none() || form.select(post_selector).next().is_none() {
        return None;
    }
    let values = hidden_values(form, input_selector)?;
    let board = board_id.to_string();
    if single_value_for(&values, "act") != Some("Post")
        || single_value_for(&values, "CODE") != Some("01")
        || single_value_for(&values, "f") != Some(board.as_str())
        || single_value_for(&values, "auth_key").is_none_or(str::is_empty)
        // 新主题不能携带既有主题/帖子目标；隐藏字段与 action 查询使用同一组别名，
        // 否则 pid/gopid/showtopic 会把这次 POST 改投到已有帖子。
        || values.iter().any(|(name, _)| {
            matches!(name.as_str(), "t" | "showtopic" | "p" | "pid" | "gopid")
        })
    {
        return None;
    }
    Some(values)
}

pub(super) fn fixed_post_form_values(
    form: scraper::ElementRef<'_>,
    input_selector: &Selector,
    post_selector: &Selector,
    expected_code: &str,
    board_id: i32,
    thread_id: &str,
    post_id: Option<&str>,
) -> Option<Vec<(String, String)>> {
    form.select(post_selector).next()?;
    let values = hidden_values(form, input_selector)?;
    let board = board_id.to_string();
    // 与 action 查询同一组别名：任何指向另一帖子或主题的隐藏字段都会让写入改投，失败关闭。
    if values.iter().any(|(name, value)| name == "showtopic" && value != thread_id) {
        return None;
    }
    let post_target_matches = match post_id {
        Some(wanted) => {
            single_value_for(&values, "p") == Some(wanted)
                && values.iter().all(|(name, value)| {
                    !matches!(name.as_str(), "pid" | "gopid") || value == wanted
                })
        }
        // 缺失与冲突重复不能共用 None：回复表单不允许任何帖子写入目标别名。
        None => !values.iter().any(|(name, _)| matches!(name.as_str(), "p" | "pid" | "gopid")),
    };
    if single_value_for(&values, "act") != Some("Post")
        || single_value_for(&values, "CODE") != Some(expected_code)
        || single_value_for(&values, "f") != Some(board.as_str())
        || single_value_for(&values, "t") != Some(thread_id)
        || single_value_for(&values, "auth_key").is_none_or(str::is_empty)
        || !post_target_matches
        || post_id.is_some() && single_value_for(&values, "st") != Some("0")
    {
        return None;
    }
    Some(values)
}

pub(super) fn fixed_post_metadata(
    form: scraper::ElementRef<'_>,
) -> Result<Option<ForumTopicMetadata>, ()> {
    let selector = static_selector!(
        "forum_forms",
        "build_metadata_selector",
        "[name='TopicTitle'], [name='TopicDesc']"
    )?;
    let mut title = None;
    let mut description = None;
    for field in form.select(selector) {
        if field.value().name() != "input" {
            return Err(());
        }
        let value = field.value().attr("value").ok_or(())?;
        let destination = match field.value().attr("name") {
            Some("TopicTitle") if valid_topic_title(value) => &mut title,
            Some("TopicDesc") if valid_topic_description(value) => &mut description,
            _ => return Err(()),
        };
        if destination.replace(value.to_owned()).is_some() {
            return Err(());
        }
    }
    match (title, description) {
        (None, None) => Ok(None),
        (Some(title), Some(description)) => {
            Ok(Some(ForumTopicMetadata { title: Some(title), description: Some(description) }))
        }
        _ => Err(()),
    }
}

pub(super) fn posting_action_matches_board(action: &Url, board_id: i32) -> bool {
    let wanted = board_id.to_string();
    optional_query_identity(action, &["f", "showforum"])
        .is_ok_and(|value| value.is_none_or(|value| value == wanted))
}

pub(super) fn posting_action_matches_target(
    action: &Url,
    board_id: i32,
    thread_id: &str,
    post_id: Option<&str>,
    expected_code: &str,
) -> bool {
    if action.path() != "/index.php"
        || !posting_action_matches_board(action, board_id)
        || !optional_query_identity(action, &["act"])
            .is_ok_and(|value| value.is_none_or(|value| value == "Post"))
        || !optional_query_identity(action, &["CODE"])
            .is_ok_and(|value| value.is_none_or(|value| value == expected_code))
        || !optional_query_identity(action, &["t", "showtopic"])
            .is_ok_and(|value| value.is_none_or(|value| value == thread_id))
    {
        return false;
    }
    (match (post_id, optional_query_identity(action, &["p", "pid", "gopid"])) {
        (_, Err(())) | (None, Ok(Some(_))) => false,
        (None, Ok(None)) => true,
        (Some(wanted), Ok(observed)) => observed.is_none_or(|value| value == wanted),
    }) && optional_query_identity(action, &["do"]).is_ok_and(|value| {
        // `do` 的具体命名由服务端决定；只拒绝与本操作矛盾的已知写入处理器，
        // 避免在新建/回复/编辑之间跨处理器改投。
        let conflicting = if post_id.is_some() { "reply_post" } else { "edit_post" };
        value.is_none_or(|value| !value.eq_ignore_ascii_case(conflicting))
    })
}

pub(super) fn optional_query_identity(url: &Url, aliases: &[&str]) -> Result<Option<String>, ()> {
    let mut matches =
        url.query_pairs().filter(|(name, _)| aliases.iter().any(|alias| name.as_ref() == *alias));
    let value = matches.next().map(|(_, value)| value.into_owned());
    if matches.next().is_some() { Err(()) } else { Ok(value) }
}

pub(super) fn set_form_value(values: &mut Vec<(String, String)>, name: &str, value: String) {
    values.retain(|(current, _)| current != name);
    values.push((name.to_owned(), value));
}

fn single_value_for<'a>(values: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let mut matches = values.iter().filter(|(current, _)| current == name);
    let value = matches.next()?.1.as_str();
    // 真实论坛编辑表单会重复生成相同的 `st=0`；相同重复不改变编码语义，冲突值仍失败关闭。
    matches.all(|(_, current)| current == value).then_some(value)
}

pub(super) fn cookie_header(
    cookie: &EhentaiCookie,
    operation: EhentaiOperation,
) -> Result<HeaderValue, EhentaiError> {
    if !valid_cookie(cookie) {
        return Err(EhentaiError::credential(operation));
    }
    let mut header = HeaderValue::from_str(cookie.as_str()).map_err(
        safe_diagnostics::debug_map("forum_session", "encode_cookie", || {
            EhentaiError::credential(operation)
        }),
    )?;
    header.set_sensitive(true);
    Ok(header)
}

pub(super) fn valid_cookie(cookie: &EhentaiCookie) -> bool {
    cookie.is_active()
        && !cookie.as_str().is_empty()
        && cookie.as_str().len() <= MAXIMUM_COOKIE_BYTES
}

pub(super) fn valid_rendered_thread(rendered: &ForumRenderedThread) -> bool {
    let body = rendered.body.trim();
    valid_topic_titles(&rendered.title, &rendered.reconciliation_titles)
        && valid_topic_description(&rendered.description)
        && rendered.catalog_continuation.len() < auction_application::forum::MAX_FORUM_CATALOG_PAGES
        && rendered.catalog_continuation.iter().all(valid_rendered_post)
        && !body.is_empty()
        && rendered.body.len() <= MAXIMUM_FORUM_BODY_BYTES
        && rendered
            .body
            .chars()
            .all(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'))
}

pub(super) fn valid_rendered_post(rendered: &ForumRenderedPost) -> bool {
    let body = rendered.body.trim();
    !body.is_empty()
        && rendered.body.len() <= MAXIMUM_FORUM_BODY_BYTES
        && rendered
            .body
            .chars()
            .all(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'))
}

pub(super) fn valid_topic_title(title: &str) -> bool {
    !title.is_empty()
        && title == title.trim()
        && title.chars().count() <= MAXIMUM_FORUM_TITLE_RUNES
        && title.chars().all(|character| !character.is_control())
}

pub(super) fn valid_topic_titles(title: &str, reconciliation_titles: &[String]) -> bool {
    valid_topic_title(title)
        && reconciliation_titles.len() <= MAX_FORUM_RECONCILIATION_TITLES
        && reconciliation_titles.iter().enumerate().all(|(index, candidate)| {
            valid_topic_title(candidate)
                && candidate != title
                && !reconciliation_titles[..index].contains(candidate)
        })
}

pub(super) fn valid_topic_description(description: &str) -> bool {
    description == description.trim()
        && description.len() <= MAXIMUM_FORM_FIELD_BYTES
        && !description
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\t'))
}

pub(super) fn valid_form_field(name: &str, value: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && value.len() <= MAXIMUM_FORM_FIELD_BYTES
        && name.is_ascii()
        && !name.chars().any(char::is_control)
        && !value.chars().any(|character| matches!(character, '\0' | '\r' | '\n'))
}

pub(super) fn valid_topic_id(value: &str) -> bool {
    auction_domain::valid_positive_decimal(value, 32)
}

pub(super) fn valid_post_id(value: &str) -> bool {
    valid_topic_id(value)
}

pub(super) fn clean_line(value: &str) -> String {
    let mut cleaned = String::with_capacity(value.len());
    for word in value.split_whitespace() {
        if !cleaned.is_empty() {
            cleaned.push(' ');
        }
        cleaned.push_str(word);
    }
    cleaned
}

pub(super) fn body_looks_like_html(body: &[u8]) -> bool {
    body.windows(5).any(|token| {
        token.eq_ignore_ascii_case(b"<html")
            || token.eq_ignore_ascii_case(b"<form")
            || token.eq_ignore_ascii_case(b"<body")
    })
}

pub(super) fn is_session_expired(
    status: StatusCode,
    location: Option<&HeaderValue>,
    body: &[u8],
) -> bool {
    // 论坛前置 Cloudflare 也会返回 403；只有 401 或正文中的明确登录证据才能作废 Cookie。
    if status == StatusCode::UNAUTHORIZED {
        return true;
    }
    if location.and_then(|value| value.to_str().ok()).is_some_and(login_location) {
        return true;
    }
    let document = Html::parse_document(&String::from_utf8_lossy(body));
    // 用户帖子、主题标题和签名中的登录文案不代表会话失效；只接受正文区外的登录表单。
    let (Ok(forms), Ok(fields)) =
        (form_selector(), static_selector!("forum_forms", "build_login_selector", "input[name]"))
    else {
        return false;
    };
    document.select(forms).any(|form| {
        if form.ancestors().filter_map(scraper::ElementRef::wrap).any(|element| {
            element.value().classes().any(|class| matches!(class, "postcolor" | "signature"))
        }) {
            return false;
        }
        let mut username = false;
        let mut password = false;
        for field in form.select(fields) {
            let name = field.attr("name").unwrap_or_default();
            username |= name.eq_ignore_ascii_case("username");
            password |=
                name.eq_ignore_ascii_case("password") || name.eq_ignore_ascii_case("userpass");
        }
        password && (username || form.attr("action").is_some_and(login_location))
    })
}

fn login_location(reference: &str) -> bool {
    let Ok(base) = Url::parse("https://forums.e-hentai.org/") else {
        return false;
    };
    let Ok(url) = base.join(reference) else {
        return false;
    };
    // 绝对/协议相对引用也必须留在论坛 origin 内；否则任意站点的
    // `/login` 或 `?act=login` 都能把正常会话误判为失效并作废 Cookie。
    if !same_origin(&url, &base) {
        return false;
    }
    url.query_pairs()
        .any(|(key, value)| key.eq_ignore_ascii_case("act") && value.eq_ignore_ascii_case("login"))
        || matches!(url.path().trim_end_matches('/'), "/login" | "/login.php")
}

pub(super) fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

pub(super) fn origin_of(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let mut origin = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        origin.push(':');
        origin.push_str(&port.to_string());
    }
    Some(origin)
}

pub(super) fn is_loopback_host(url: &Url) -> bool {
    // host_str 的 IPv6 文本含方括号；使用解析后的地址且保留论坛原有 IPv4 单地址边界。
    match url.host() {
        Some(url::Host::Domain("localhost")) => true,
        Some(url::Host::Ipv4(address)) => address == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    }
}

pub(super) fn build_forum_http_client() -> Result<Client, reqwest::Error> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    // 单次论坛写入不能由传输层隐式重放；重试决定只能来自持久任务及远端证明。
    Client::builder().no_proxy().redirect(Policy::none()).retry(reqwest::retry::never()).build()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 论坛编辑表单的最小真实结构；只替换第二个 `st` 字段值。
    fn edit_form_with_second_offset(offset: &str) -> String {
        format!(
            r#"
            <form action="index.php" method="post">
              <input type="hidden" name="st" value="0">
              <input type="hidden" name="act" value="Post">
              <input type="hidden" name="f" value="4">
              <input type="hidden" name="auth_key" value="0123456789abcdef0123456789abcdef">
              <input type="hidden" name="CODE" value="09">
              <input type="hidden" name="t" value="300433">
              <input type="hidden" name="p" value="6956800">
              <input type="hidden" name="st" value="{offset}">
              <textarea name="Post">System log</textarea>
            </form>
        "#
        )
    }

    fn parse_edit_form(html: &str) -> Option<Vec<(String, String)>> {
        let document = Html::parse_document(html);
        let form = document
            .select(
                form_selector().unwrap_or_else(|error| panic!("表单 selector 应合法: {error:?}")),
            )
            .next()
            .unwrap_or_else(|| panic!("表单应存在"));
        fixed_post_form_values(
            form,
            hidden_input_selector()
                .unwrap_or_else(|error| panic!("隐藏字段 selector 应合法: {error:?}")),
            post_body_selector().unwrap_or_else(|error| panic!("正文 selector 应合法: {error:?}")),
            "09",
            4,
            "300433",
            Some("6956800"),
        )
    }

    #[test]
    fn fixed_post_form_accepts_identical_duplicate_offset_fields() {
        let values = parse_edit_form(&edit_form_with_second_offset("0"))
            .unwrap_or_else(|| panic!("论坛生成的相同重复 st 应可接受"));

        assert_eq!(single_value_for(&values, "st"), Some("0"));
    }

    #[test]
    fn fixed_post_form_rejects_conflicting_duplicate_offset_fields() {
        assert!(parse_edit_form(&edit_form_with_second_offset("20")).is_none());
    }

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    fn first_form(html: &Html) -> scraper::ElementRef<'_> {
        html.select(form_selector().unwrap()).next().unwrap()
    }

    fn new_topic_values(html: &str, board: i32) -> Option<Vec<(String, String)>> {
        let document = Html::parse_document(html);
        posting_form_values(
            first_form(&document),
            hidden_input_selector().unwrap(),
            topic_title_selector().unwrap(),
            post_body_selector().unwrap(),
            board,
        )
    }

    #[test]
    fn new_topic_form_requires_identity_fields_and_rejects_existing_targets() {
        let hidden = |fields: &[(&str, &str)]| -> String {
            fields
                .iter()
                .map(|(name, value)| {
                    format!(r#"<input type="hidden" name="{name}" value="{value}">"#)
                })
                .collect()
        };
        let base = [("act", "Post"), ("CODE", "01"), ("f", "4"), ("auth_key", "k")];
        let page = |fields: &[(&str, &str)], inner: &str| {
            format!("<form>{}{inner}</form>", hidden(fields))
        };
        let inner = r#"<input name="TopicTitle"><textarea name="Post"></textarea>"#;
        let values = new_topic_values(&page(&base, inner), 4).unwrap();
        assert_eq!(values.len(), 4);
        // 缺标题/正文控件、板块不符、关键字段缺失或带既有目标别名都失败关闭。
        assert!(
            new_topic_values(&page(&base, r#"<textarea name="Post"></textarea>"#), 4).is_none()
        );
        assert!(new_topic_values(&page(&base, r#"<input name="TopicTitle">"#), 4).is_none());
        assert!(new_topic_values(&page(&base, inner), 5).is_none());
        for drop in 0..base.len() {
            let mut fields = base.to_vec();
            fields.remove(drop);
            assert!(new_topic_values(&page(&fields, inner), 4).is_none(), "{drop}");
        }
        let mut empty_key = base.to_vec();
        empty_key[3].1 = "";
        assert!(new_topic_values(&page(&empty_key, inner), 4).is_none());
        for alias in ["t", "showtopic", "p", "pid", "gopid"] {
            let mut fields = base.to_vec();
            fields.push((alias, "1"));
            assert!(new_topic_values(&page(&fields, inner), 4).is_none(), "{alias}");
        }
        // 非法字段值（换行）与字段数超限同样拒绝。
        let mut fields = base.to_vec();
        fields.push(("x", "a\nb"));
        assert!(new_topic_values(&page(&fields, inner), 4).is_none());
        let flood: String = (0..MAXIMUM_FORM_FIELDS)
            .map(|index| format!(r#"<input type="hidden" name="n{index}" value="1">"#))
            .collect();
        let source = format!("{}{flood}{inner}", page(&base, "").replace("</form>", ""));
        assert!(new_topic_values(&source, 4).is_none());
    }

    #[test]
    fn reply_form_rejects_any_post_alias_and_wrong_identity() {
        let form = |extra: &str, code: &str, thread: &str| {
            format!(
                r#"<form><input type="hidden" name="act" value="Post">
                <input type="hidden" name="CODE" value="{code}"><input type="hidden" name="f" value="4">
                <input type="hidden" name="t" value="{thread}"><input type="hidden" name="auth_key" value="k">
                {extra}<textarea name="Post"></textarea></form>"#
            )
        };
        let parse = |html: &str, post: Option<&str>| {
            let document = Html::parse_document(html);
            fixed_post_form_values(
                first_form(&document),
                hidden_input_selector().unwrap(),
                post_body_selector().unwrap(),
                "03",
                4,
                "300433",
                post,
            )
        };
        assert!(parse(&form("", "03", "300433"), None).is_some());
        assert!(parse(&form("", "09", "300433"), None).is_none());
        assert!(parse(&form("", "03", "1"), None).is_none());
        for alias in ["p", "pid", "gopid"] {
            let extra = format!(r#"<input type="hidden" name="{alias}" value="1">"#);
            assert!(parse(&form(&extra, "03", "300433"), None).is_none(), "{alias}");
        }
        // 编辑目标必须带匹配的 p 与 st=0。
        let edit =
            r#"<input type="hidden" name="p" value="9"><input type="hidden" name="st" value="0">"#;
        assert!(parse(&form(edit, "03", "300433"), Some("9")).is_some());
        assert!(parse(&form(edit, "03", "300433"), Some("8")).is_none());
        assert!(
            parse(&form(r#"<input type="hidden" name="p" value="9">"#, "03", "300433"), Some("9"))
                .is_none()
        );
        // 隐藏别名指向别的帖子或主题时拒绝；取值一致的别名可接受。
        let edit_with = |extra: &str| form(&format!("{edit}{extra}"), "03", "300433");
        for (name, value) in [("pid", "8"), ("gopid", "8"), ("showtopic", "1")] {
            let extra = format!(r#"<input type="hidden" name="{name}" value="{value}">"#);
            assert!(parse(&edit_with(&extra), Some("9")).is_none(), "{name}");
        }
        let same = r#"<input type="hidden" name="pid" value="9"><input type="hidden" name="showtopic" value="300433">"#;
        assert!(parse(&edit_with(same), Some("9")).is_some());
        // 缺正文控件时不构成发帖表单。
        assert!(parse(&form("", "03", "300433").replace("name=\"Post\"", ""), None).is_none());
    }

    #[test]
    fn topic_metadata_needs_both_valid_text_inputs_or_neither() {
        let metadata = |inner: &str| {
            let html = Html::parse_document(&format!("<form>{inner}</form>"));
            fixed_post_metadata(first_form(&html))
        };
        assert_eq!(metadata("<textarea name='Post'></textarea>"), Ok(None));
        assert_eq!(
            metadata(r#"<input name="TopicTitle" value="Title"><input name="TopicDesc" value="">"#),
            Ok(Some(ForumTopicMetadata {
                title: Some("Title".into()),
                description: Some(String::new())
            }))
        );
        for inner in [
            r#"<input name="TopicTitle" value="Title">"#,
            r#"<input name="TopicDesc" value="d">"#,
            r#"<input name="TopicTitle" value=" Title "><input name="TopicDesc" value="d">"#,
            r#"<input name="TopicTitle" value="T"><input name="TopicDesc" value="d"><input name="TopicDesc" value="d">"#,
            r#"<textarea name="TopicTitle">T</textarea><input name="TopicDesc" value="d">"#,
            r#"<input name="TopicTitle"><input name="TopicDesc" value="d">"#,
        ] {
            assert_eq!(metadata(inner), Err(()), "{inner}");
        }
    }

    #[test]
    fn posting_actions_must_match_the_intended_target() {
        let action = |query: &str| url(&format!("https://forums.e-hentai.org/index.php{query}"));
        assert!(posting_action_matches_board(&action(""), 4));
        assert!(posting_action_matches_board(&action("?f=4"), 4));
        assert!(posting_action_matches_board(&action("?showforum=4"), 4));
        assert!(!posting_action_matches_board(&action("?f=5"), 4));
        assert!(!posting_action_matches_board(&action("?f=4&showforum=4"), 4));
        let matches = |query: &str, post: Option<&str>| {
            posting_action_matches_target(&action(query), 4, "7", post, "03")
        };
        assert!(matches("", None));
        assert!(matches("?act=Post&CODE=03&f=4&t=7&do=reply_post", None));
        assert!(matches("?showtopic=7", None));
        for bad in
            ["?act=x", "?CODE=09", "?t=8", "?p=1", "?do=edit_post", "?t=7&showtopic=7", "?f=9"]
        {
            assert!(!matches(bad, None), "{bad}");
        }
        assert!(!posting_action_matches_target(
            &url("https://forums.e-hentai.org/other.php"),
            4,
            "7",
            None,
            "03"
        ));
        assert!(matches("?p=5&do=EDIT_POST", Some("5")));
        assert!(matches("", Some("5")));
        assert!(!matches("?p=6", Some("5")));
        assert!(!matches("?p=5&pid=5", Some("5")));
        assert!(!matches("?do=reply_post", Some("5")));
        assert_eq!(optional_query_identity(&action("?a=1"), &["a", "b"]), Ok(Some("1".into())));
        assert_eq!(optional_query_identity(&action("?c=1"), &["a", "b"]), Ok(None));
        assert_eq!(optional_query_identity(&action("?a=1&b=2"), &["a", "b"]), Err(()));
    }

    #[test]
    fn value_and_text_validators_fail_closed() {
        let mut values = vec![("a".to_owned(), "1".to_owned()), ("b".to_owned(), "2".to_owned())];
        set_form_value(&mut values, "a", "9".into());
        assert_eq!(values, [("b".to_owned(), "2".to_owned()), ("a".to_owned(), "9".to_owned())]);
        assert!(valid_form_field("name", "v"));
        let long_value = "v".repeat(MAXIMUM_FORM_FIELD_BYTES + 1);
        let long_name = "n".repeat(129);
        for (name, value) in [
            ("", "v"),
            ("名", "v"),
            ("a\u{7}", "v"),
            ("a", "x\ny"),
            ("a", "x\0"),
            ("a", long_value.as_str()),
            (long_name.as_str(), "v"),
        ] {
            assert!(!valid_form_field(name, value), "{name:?}");
        }
        assert!(valid_topic_title("Title"));
        let long_title = "字".repeat(MAXIMUM_FORUM_TITLE_RUNES);
        assert!(valid_topic_title(&long_title));
        assert!(!valid_topic_title(&format!("{long_title}x")));
        for title in ["", " x", "x ", "a\tb"] {
            assert!(!valid_topic_title(title), "{title:?}");
        }
        assert!(valid_topic_description("a\tb"));
        assert!(valid_topic_description(""));
        for description in [" x", "a\nb", "a\u{0}"] {
            assert!(!valid_topic_description(description));
        }
        assert!(!valid_topic_description(&"d".repeat(MAXIMUM_FORM_FIELD_BYTES + 1)));
        let titles = |title: &str, others: &[&str]| {
            valid_topic_titles(title, &others.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>())
        };
        assert!(titles("A", &["B", "C"]));
        assert!(!titles("A", &["A"]));
        assert!(!titles("A", &["B", "B"]));
        assert!(!titles("A", &[""]));
        let many: Vec<String> =
            (0..=MAX_FORUM_RECONCILIATION_TITLES).map(|i| format!("t{i}")).collect();
        assert!(!valid_topic_titles("A", &many));
        assert!(valid_topic_id("123") && valid_post_id("1"));
        assert!(
            !valid_topic_id("0")
                && !valid_topic_id("01")
                && !valid_topic_id("1x")
                && !valid_post_id("")
        );
        assert_eq!(clean_line("  a \n b\t\tc "), "a b c");
        assert_eq!(clean_line(" "), "");
    }

    #[test]
    fn rendered_content_limits_are_enforced() {
        let post = |body: &str| ForumRenderedPost { body: body.to_owned() };
        assert!(valid_rendered_post(&post("line\r\n\ttab")));
        for body in ["", "  \n", "a\u{7}", "a\u{0}"] {
            assert!(!valid_rendered_post(&post(body)), "{body:?}");
        }
        assert!(!valid_rendered_post(&post(&"a".repeat(MAXIMUM_FORUM_BODY_BYTES + 1))));
        assert!(valid_rendered_post(&post(&"a".repeat(MAXIMUM_FORUM_BODY_BYTES))));
        let thread = |body: &str, pages: usize| ForumRenderedThread {
            title: "Title".into(),
            description: "desc".into(),
            reconciliation_titles: vec!["Old".into()],
            body: body.to_owned(),
            catalog_continuation: (0..pages).map(|_| post("p")).collect(),
        };
        assert!(valid_rendered_thread(&thread("body", 1)));
        assert!(!valid_rendered_thread(&thread("   ", 0)));
        assert!(!valid_rendered_thread(&thread("a\u{1}", 0)));
        assert!(!valid_rendered_thread(&thread(
            "body",
            auction_application::forum::MAX_FORUM_CATALOG_PAGES
        )));
        let mut bad = thread("body", 0);
        bad.catalog_continuation.push(post(""));
        assert!(!valid_rendered_thread(&bad));
        let mut bad = thread("body", 0);
        bad.title = " x".into();
        assert!(!valid_rendered_thread(&bad));
        let mut bad = thread("body", 0);
        bad.description = "x\n".into();
        assert!(!valid_rendered_thread(&bad));
    }

    #[test]
    fn cookie_header_is_sensitive_and_revocable() {
        let cookie = EhentaiCookie::from_bytes(b"ipb_member_id=1; ipb_pass_hash=x").unwrap();
        assert!(valid_cookie(&cookie));
        let header = cookie_header(&cookie, EhentaiOperation::CreateTopic).unwrap();
        assert!(header.is_sensitive());
        assert_eq!(header.to_str().unwrap(), cookie.as_str());
        assert!(EhentaiCookie::from_bytes(b"").is_err());
        assert!(EhentaiCookie::from_bytes(b"a\nb").is_err());
        assert!(EhentaiCookie::from_bytes(&vec![b'a'; MAXIMUM_COOKIE_BYTES + 1]).is_err());
    }

    #[test]
    fn session_expiry_needs_explicit_login_evidence() {
        let expired = |status: StatusCode, location: Option<&str>, body: &str| {
            let location = location.map(|value| HeaderValue::from_str(value).unwrap());
            is_session_expired(status, location.as_ref(), body.as_bytes())
        };
        let ok = StatusCode::OK;
        assert!(expired(StatusCode::UNAUTHORIZED, None, ""));
        // Cloudflare 的 403 与普通页面都不作废 Cookie。
        assert!(!expired(StatusCode::FORBIDDEN, None, "<html>blocked</html>"));
        assert!(!expired(ok, None, "<p>hello</p>"));
        for location in
            ["/index.php?act=login", "https://forums.e-hentai.org/login", "login.php", "/login/"]
        {
            assert!(expired(StatusCode::FOUND, Some(location), ""), "{location}");
        }
        for location in [
            "https://evil.example/login",
            "https://evil.example/?act=login",
            "/index.php?act=other",
        ] {
            assert!(!expired(StatusCode::FOUND, Some(location), ""), "{location}");
        }
        let login = r#"<form action="/index.php?act=login"><input name="PassWord"><input name="UserName"></form>"#;
        // 字段名大小写不敏感。
        assert!(expired(ok, None, login));
        let by_name = r#"<form action="/x"><input name="username"><input name="password"></form>"#;
        assert!(expired(ok, None, by_name));
        let by_action = r#"<form action="/index.php?act=login"><input name="userpass"></form>"#;
        assert!(expired(ok, None, by_action));
        // 用户正文与签名里的登录表单不是会话证据；缺密码字段也不是。
        assert!(!expired(ok, None, &format!(r#"<div class="postcolor">{by_name}</div>"#)));
        assert!(!expired(ok, None, &format!(r#"<div class="signature">{by_name}</div>"#)));
        assert!(!expired(
            ok,
            None,
            r#"<form action="/index.php?act=login"><input name="username"></form>"#
        ));
    }

    #[test]
    fn origin_helpers_compare_scheme_host_and_port() {
        let a = url("https://forums.e-hentai.org/x");
        assert!(same_origin(&a, &url("https://forums.e-hentai.org:443/y")));
        assert!(!same_origin(&a, &url("http://forums.e-hentai.org/x")));
        assert!(!same_origin(&a, &url("https://forums.e-hentai.org:8443/x")));
        assert!(!same_origin(&a, &url("https://other.example/x")));
        assert_eq!(origin_of(&a).as_deref(), Some("https://forums.e-hentai.org"));
        assert_eq!(
            origin_of(&url("http://127.0.0.1:8080/x")).as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(origin_of(&url("data:text/plain,x")), None);
        for loopback in ["http://localhost/", "http://127.0.0.1/", "http://[::1]/"] {
            assert!(is_loopback_host(&url(loopback)), "{loopback}");
        }
        for other in ["http://127.0.0.2/", "http://example.com/", "http://[::2]/"] {
            assert!(!is_loopback_host(&url(other)), "{other}");
        }
        assert!(body_looks_like_html(b"xx<HTML>"));
        assert!(body_looks_like_html(b"<Form action"));
        assert!(!body_looks_like_html(b"{\"json\":true}"));
        assert!(!body_looks_like_html(b"<ht"));
    }
}
