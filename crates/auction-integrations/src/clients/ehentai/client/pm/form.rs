//! 新鲜 MID 表单解析；姓名来自远端当前映射，不能接受数据库旧姓名或任意隐藏动作。

use std::collections::BTreeMap;

use auction_application::forum::{ForumPmError, ForumPmMessage};
use scraper::Html;
use url::Url;

use super::protocol::read_link;
use super::protocol::{pm_selector, sender_identity};

pub(super) struct PmForm {
    pub(super) action: Url,
    pub(super) referer: Url,
    pub(super) values: Vec<(String, String)>,
}

pub(super) fn parse(
    source: &str,
    target: &Url,
    message: &ForumPmMessage,
) -> Result<(String, PmForm), ForumPmError> {
    let document = Html::parse_document(source);
    let sender = sender_identity(&document, target)?;
    let forms = pm_selector!("form")?;
    let mut matches = document
        .select(forms)
        .filter(|form| form.attr("name") == Some("REPLIER") || form.attr("id") == Some("REPLIER"));
    let form = matches.next().ok_or(ForumPmError::Protocol)?;
    if matches.next().is_some()
        || !form.attr("method").is_some_and(|v| v.eq_ignore_ascii_case("post"))
        || form
            .attr("enctype")
            .is_some_and(|v| !v.eq_ignore_ascii_case("application/x-www-form-urlencoded"))
        || form.attr("target").is_some_and(|v| !v.is_empty() && v != "_self")
    {
        return Err(ForumPmError::Protocol);
    }
    // 真实 compose 路由可能写成 act=Msg（大小写不同）、省略 act，或带 CODE=04 与
    // MID/MSID 路由参数；只接受这些已知形状，其它动作与额外参数仍由 read_link 失败关闭。
    let (action, pairs) = read_link(
        target,
        form.attr("action").ok_or(ForumPmError::Protocol)?,
        &["act", "CODE", "MID", "MSID"],
    )?;
    let route_ok = pairs.iter().all(|(key, value)| match key.as_str() {
        "act" => value.eq_ignore_ascii_case("msg"),
        "CODE" => value == "04",
        // 收件人账号只能是本次 GET 目标里的 MID：动作不得把 POST 改投到另一个账号。
        "MID" if !target.query_pairs().any(|(k, v)| k == "MID" && v == value.as_str()) => false,
        "MID" | "MSID" => {
            !value.is_empty()
                && value.len() <= 32
                && value.bytes().all(|byte| byte.is_ascii_digit())
        }
        _ => false,
    });
    if !route_ok {
        return Err(ForumPmError::Protocol);
    }
    let mut fields = BTreeMap::new();
    let controls = pm_selector!("input[name], select[name], textarea[name], button[name]")?;
    for control in form.select(controls) {
        let name = control.attr("name").ok_or(ForumPmError::Protocol)?;
        let value = control.attr("value").unwrap_or_default();
        let kind = control.attr("type").unwrap_or("text");
        if control.attr("disabled").is_some()
            || control.attr("formaction").is_some()
            || control.attr("form").is_some()
        {
            return Err(ForumPmError::Protocol);
        }
        // 无名普通按钮只操作编辑器，不会进入手工构造的 POST；未知提交/隐藏动作仍拒绝。
        if name.is_empty()
            && matches!(control.value().name(), "input" | "button")
            && kind.eq_ignore_ascii_case("button")
        {
            continue;
        }
        if fields.len() >= 24 || !super::super::super::forms::valid_form_field(name, value) {
            return Err(ForumPmError::Protocol);
        }
        let valid = match name {
            "act" | "CODE" | "MODE" | "post_key" | "auth_key" | "OID" | "removeattachid" => {
                control.value().name() == "input" && kind.eq_ignore_ascii_case("hidden")
            }
            "entered_name" | "msg_title" => {
                control.value().name() == "input" && kind.eq_ignore_ascii_case("text")
            }
            "Post" => {
                control.value().name() == "textarea" && control.text().all(|v| v.trim().is_empty())
            }
            "from_contact" => {
                control.value().name() == "select"
                    && control.select(pm_selector!("option[value='-']")?).next().is_some()
            }
            "ffont" | "fsize" => editor_select(control)?,
            "add_sent" | "add_tracking" => {
                control.value().name() == "input" && kind.eq_ignore_ascii_case("checkbox")
            }
            "submit" | "preview" | "save" => kind.eq_ignore_ascii_case("submit"),
            _ => false,
        };
        if !valid || fields.insert(name.to_owned(), value.to_owned()).is_some() {
            return Err(ForumPmError::Protocol);
        }
    }
    for (name, expected) in [("act", "Msg"), ("CODE", "04"), ("MODE", "01")] {
        if fields.get(name).map(String::as_str) != Some(expected) {
            return Err(ForumPmError::Protocol);
        }
    }
    for name in ["post_key", "auth_key"] {
        if fields.get(name).is_none_or(std::string::String::is_empty) {
            return Err(ForumPmError::Protocol);
        }
    }
    for name in ["OID", "removeattachid"] {
        if !fields.get(name).is_some_and(|v| v.is_empty() || v == "0") {
            return Err(ForumPmError::Protocol);
        }
    }
    // 缺少必需字段、主题非空或提交按钮标签不符都属于表单新鲜度/布局漂移，
    // 必须按协议错误上报，不能伪装成收件人配置问题而漏掉漂移告警。
    if ["Post", "msg_title", "from_contact"].iter().any(|name| !fields.contains_key(*name))
        || fields.get("msg_title").is_some_and(|v| !v.is_empty())
        || fields.get("submit").map(String::as_str) != Some("Send Message")
    {
        return Err(ForumPmError::Protocol);
    }
    if fields
        .get("entered_name")
        .is_none_or(|v| v.trim().is_empty() || v.len() > 256 || v.chars().any(char::is_control))
    {
        return Err(ForumPmError::InvalidRecipient);
    }
    let mut values = Vec::new();
    for name in
        ["act", "CODE", "MODE", "post_key", "auth_key", "OID", "removeattachid", "entered_name"]
    {
        values.push((name.to_owned(), fields.remove(name).ok_or(ForumPmError::Protocol)?));
    }
    values.extend([
        ("from_contact".to_owned(), "-".to_owned()),
        ("msg_title".to_owned(), message.title.clone()),
        ("Post".to_owned(), message.body.clone()),
        ("add_sent".to_owned(), "yes".to_owned()),
        ("submit".to_owned(), "Send Message".to_owned()),
    ]);
    // 不复制字体/字号、add_tracking、preview、save 或未知操作；表单凭据没有 Debug/持久化表示。
    Ok((sender, PmForm { action, referer: target.clone(), values }))
}

/// 编辑器字体/字号只接受单选且默认首项为 0；它们不是路由字段，不发送到远端。
fn editor_select(control: scraper::ElementRef<'_>) -> Result<bool, ForumPmError> {
    if control.value().name() != "select" || control.attr("multiple").is_some() {
        return Ok(false);
    }
    let options = pm_selector!("option")?;
    let mut options = control.select(options);
    let Some(default) = options.next() else {
        return Ok(false);
    };
    Ok(default.attr("value") == Some("0")
        && default.attr("disabled").is_none()
        && options.all(|option| option.attr("selected").is_none()))
}

#[cfg(test)]
mod tests {
    use auction_application::forum::{ForumPmError, ForumPmMessage};
    use url::Url;

    use super::parse;

    const ACTION: &str = "index.php?act=Msg&CODE=04&MID=123";

    fn message() -> ForumPmMessage {
        ForumPmMessage {
            notification_id: uuid::Uuid::nil(),
            recipient_forum_account_id: "100".into(),
            title: "冻结主题".into(),
            body: "frozen body".into(),
        }
    }

    fn target() -> Url {
        Url::parse("https://forums.e-hentai.org/index.php?act=Msg&CODE=04&MID=123").unwrap()
    }

    /// 以 `controls` 替换表单控件；其余结构与真实 compose 页同形。
    fn page(form_attrs: &str, controls: &str) -> String {
        format!(
            r#"<div id="userlinks"><a href="index.php?showuser=1000001">me</a></div>
            <form {form_attrs}>{controls}</form>"#
        )
    }

    fn form_attrs(action: &str) -> String {
        format!(r#"name="REPLIER" method="post" action="{action}""#)
    }

    const CONTROLS: [&str; 14] = [
        r#"<input type="hidden" name="act" value="Msg">"#,
        r#"<input type="hidden" name="CODE" value="04">"#,
        r#"<input type="hidden" name="MODE" value="01">"#,
        r#"<input type="hidden" name="post_key" value="pk">"#,
        r#"<input type="hidden" name="auth_key" value="ak">"#,
        r#"<input type="hidden" name="OID" value="">"#,
        r#"<input type="hidden" name="removeattachid" value="0">"#,
        r#"<input type="text" name="entered_name" value="Alice">"#,
        r#"<select name="from_contact"><option value="-">-</option></select>"#,
        r#"<input type="text" name="msg_title" value="">"#,
        r#"<textarea name="Post">  </textarea>"#,
        r#"<select name="ffont"><option value="0">f</option><option value="1">g</option></select>"#,
        r#"<input type="checkbox" name="add_tracking" value="1">"#,
        r#"<input type="submit" name="submit" value="Send Message">"#,
    ];

    fn controls_without(name: &str) -> String {
        CONTROLS
            .iter()
            .filter(|control| !control.contains(&format!(r#"name="{name}""#)))
            .copied()
            .collect()
    }

    fn controls_with(name: &str, replacement: &str) -> String {
        CONTROLS
            .iter()
            .map(
                |control| {
                    if control.contains(&format!(r#"name="{name}""#)) {
                        replacement
                    } else {
                        control
                    }
                },
            )
            .collect()
    }

    fn run(page: &str) -> Result<(String, Vec<(String, String)>), ForumPmError> {
        parse(page, &target(), &message()).map(|(sender, form)| (sender, form.values))
    }

    #[test]
    fn valid_form_builds_frozen_values_and_drops_editor_fields() {
        let (sender, values) = run(&page(&form_attrs(ACTION), &CONTROLS.concat())).unwrap();
        assert_eq!(sender, "1000001");
        let names: Vec<&str> = values.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "act",
                "CODE",
                "MODE",
                "post_key",
                "auth_key",
                "OID",
                "removeattachid",
                "entered_name",
                "from_contact",
                "msg_title",
                "Post",
                "add_sent",
                "submit"
            ]
        );
        let value =
            |wanted: &str| values.iter().find(|(name, _)| name == wanted).unwrap().1.as_str();
        assert_eq!(value("entered_name"), "Alice");
        assert_eq!(value("msg_title"), "冻结主题");
        assert_eq!(value("Post"), "frozen body");
        assert_eq!(value("from_contact"), "-");
        assert_eq!(value("add_sent"), "yes");
        // 无名编辑器按钮被忽略；省略 act 的 compose 动作同样可接受。
        let controls =
            format!("{}{}", CONTROLS.concat(), r#"<input type="button" name="" value="B">"#);
        assert!(run(&page(&form_attrs("index.php?CODE=04"), &controls)).is_ok());
    }

    #[test]
    fn form_shape_or_route_drift_is_protocol_error() {
        let good = CONTROLS.concat();
        let bad_forms = [
            page(r#"name="REPLIER" method="get" action="index.php""#, &good),
            page(&format!(r#"{} enctype="multipart/form-data""#, form_attrs(ACTION)), &good),
            page(&format!(r#"{} target="_blank""#, form_attrs(ACTION)), &good),
            page(r#"name="REPLIER" method="post""#, &good),
            page(&form_attrs("index.php?act=Other"), &good),
            page(&form_attrs("index.php?CODE=05"), &good),
            page(&form_attrs("index.php?MID=12a"), &good),
            page(&form_attrs("index.php?act=Msg&CODE=04&MID=999"), &good),
            page(&form_attrs("https://evil.example/index.php"), &good),
            page(&form_attrs("index.php?extra=1"), &good),
            page(r#"name="other" method="post" action="index.php""#, &good),
            format!("{}{}", page(&form_attrs(ACTION), &good), page(&form_attrs(ACTION), &good)),
            page(&form_attrs(ACTION), &good).replace("showuser=1000001", "showuser=x"),
        ];
        for source in bad_forms {
            assert_eq!(run(&source).unwrap_err(), ForumPmError::Protocol, "{source}");
        }
    }

    #[test]
    fn control_and_field_drift_fail_closed() {
        let attrs = form_attrs(ACTION);
        let mut sources = vec![
            controls_without("post_key"),
            controls_without("msg_title"),
            controls_without("from_contact"),
            controls_without("Post"),
            controls_without("submit"),
            controls_with("act", r#"<input type="hidden" name="act" value="Other">"#),
            controls_with("MODE", r#"<input type="hidden" name="MODE" value="02">"#),
            controls_with("auth_key", r#"<input type="hidden" name="auth_key" value="">"#),
            controls_with("OID", r#"<input type="hidden" name="OID" value="9">"#),
            controls_with("msg_title", r#"<input type="text" name="msg_title" value="x">"#),
            controls_with("Post", r#"<textarea name="Post">draft</textarea>"#),
            controls_with("Post", r#"<input type="text" name="Post" value="">"#),
            controls_with("submit", r#"<input type="submit" name="submit" value="Other">"#),
            controls_with("submit", r#"<input type="hidden" name="submit" value="Send Message">"#),
            controls_with(
                "from_contact",
                r#"<select name="from_contact"><option value="1">x</option></select>"#,
            ),
            controls_with(
                "ffont",
                r#"<select name="ffont" multiple><option value="0">f</option></select>"#,
            ),
            controls_with("ffont", r#"<select name="ffont"><option value="1">f</option></select>"#),
            controls_with(
                "ffont",
                r#"<select name="ffont"><option value="0">f</option><option value="1" selected>g</option></select>"#,
            ),
            controls_with("ffont", r#"<select name="ffont"></select>"#),
            controls_with("add_tracking", r#"<input type="text" name="add_tracking" value="1">"#),
        ];
        let good = CONTROLS.concat();
        for extra in [
            r#"<input type="hidden" name="evil" value="1">"#,
            r#"<input type="hidden" name="act" value="Msg">"#,
            r#"<input type="hidden" name="x" value="1" disabled>"#,
            r#"<input type="submit" name="preview" value="p" formaction="/x">"#,
            r#"<input type="submit" name="save" value="p" form="other">"#,
            r#"<input type="button" name="" value="p" disabled>"#,
            r#"<input type="submit" name="" value="p">"#,
            r#"<input type="hidden" name="act
x" value="1">"#,
        ] {
            sources.push(format!("{good}{extra}"));
        }
        for controls in sources {
            assert_eq!(
                run(&page(&attrs, &controls)).unwrap_err(),
                ForumPmError::Protocol,
                "{controls}"
            );
        }
        // 字段数超过 24 个同样失败关闭。
        let flood: String = (0..25)
            .map(|index| format!(r#"<input type="hidden" name="f{index}" value="1">"#))
            .collect();
        assert_eq!(
            run(&page(&attrs, &format!("{good}{flood}"))).unwrap_err(),
            ForumPmError::Protocol
        );
    }

    #[test]
    fn recipient_name_must_be_present_printable_and_short() {
        let long = "a".repeat(257);
        for value in ["", "   ", "bad\u{7}name", long.as_str()] {
            let replacement = format!(r#"<input type="text" name="entered_name" value="{value}">"#);
            let controls = controls_with("entered_name", &replacement);
            assert_eq!(
                run(&page(&form_attrs(ACTION), &controls)).unwrap_err(),
                ForumPmError::InvalidRecipient,
                "{value:?}"
            );
        }
        // 缺失姓名字段同样是收件人问题而非协议漂移。
        assert_eq!(
            run(&page(&form_attrs(ACTION), &controls_without("entered_name"))).unwrap_err(),
            ForumPmError::InvalidRecipient
        );
    }
}
