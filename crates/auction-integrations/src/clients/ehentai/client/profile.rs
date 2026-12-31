//! 论坛目标资料联合证明：固定 UID GET、资料布局及目标 MID 一致，不读取页头登录身份。

use std::collections::BTreeMap;

use auction_application::admin::valid_mail_player_name;
use auction_application::forum::{ForumPmError, ForumTargetProfileEvidence};
use auction_application::settlement::{InternalEvidenceError, valid_external_positive_id};
use scraper::{ElementRef, Node};
use scraper::{Html, Selector};
use sha2::{Digest, Sha256};
use url::Url;

use super::EhentaiClient;
use crate::clients::ehentai::credentials::EhentaiCookie;
use crate::clients::ehentai::error::EhentaiOperation;
use crate::html::static_selector;
use crate::safe_diagnostics;

auction_domain::closed_enum! {
    [diagnostic_phase]
    #[derive(Clone, Copy)]
    enum ProfileStage {
        Client => "validate_client_configuration",
        Get => "fetch_profile",
        Owner => "validate_profile_owner",
        NameLayout => "parse_name_layout",
        OptionsLayout => "parse_options_layout",
        ContainerLayout => "parse_container_layout",
        NameShape => "validate_name_shape",
        NameValue => "validate_name_value",
        MidLayout => "parse_mid_layout",
        MidQuery => "parse_mid_query",
        MidBinding => "validate_mid_binding",
    }
}

// 只记录闭集阶段与应用错误；目标 UID、名称、URL 和原始资料页都不进入日志。
fn profile_failure(stage: ProfileStage, error: InternalEvidenceError) -> InternalEvidenceError {
    safe_diagnostics::warn_cause("forum_profile", stage.diagnostic_phase(), &error);
    error
}

// ForumPmError 全部为不携带文本的 unit variant；仅输出固定分类，不格式化传输错误。
fn profile_get_failure(error: ForumPmError) -> InternalEvidenceError {
    safe_diagnostics::warn_cause("forum_profile", ProfileStage::Get.diagnostic_phase(), &error);
    // 资料 GET 的明确登录失效必须与“暂时不可用”区分，调用方才能撤销已失效 Cookie；
    // 其余失败保持不可用，不能把网络/限速升级成凭据撤销。
    match error {
        ForumPmError::Authentication => InternalEvidenceError::Revoked,
        _ => InternalEvidenceError::Unavailable,
    }
}

impl EhentaiClient {
    pub(in crate::clients::ehentai) async fn read_target_profile(
        &self,
        target_uid: &str,
        cookie: &EhentaiCookie,
    ) -> Result<ForumTargetProfileEvidence, InternalEvidenceError> {
        self.validate_pm_client().map_err(safe_diagnostics::warn_map(
            "forum_profile",
            "validate_client",
            || profile_failure(ProfileStage::Client, InternalEvidenceError::Unavailable),
        ))?;
        if !valid_external_positive_id(target_uid) {
            return Err(InternalEvidenceError::InvalidRequest);
        }
        let target = self
            .index_url(&[("showuser", target_uid)], EhentaiOperation::CheckSession)
            .map_err(safe_diagnostics::warn_map("forum_profile", "build_profile_target", || {
                InternalEvidenceError::InvalidRequest
            }))?;
        // 仅 GET 资料；复用强制不重定向的安全池，不经过发帖或 PM 准备流程。
        let source = self
            .pm_get(
                target.clone(),
                cookie,
                auction_application::external_metrics::ForumWorld::Shared,
                auction_application::external_metrics::ForumOperation::Profile,
            )
            .await
            .map_err(profile_get_failure)?;
        let name = parse_target_profile(&source, &target, target_uid)?;
        self.check_ownership(cookie).await.map_err(safe_diagnostics::warn_map(
            "forum_profile",
            "check_owner",
            // owner 探测失败不证明 Cookie 失效；与 pm_get 的读前读后复核同样按暂时不可用处理。
            || profile_failure(ProfileStage::Owner, InternalEvidenceError::Unavailable),
        ))?;
        let observed_at = auction_time::Timestamp::now();
        let protocol_version = "forum_target_profile_mid_v1";
        let mut hash = Sha256::new();
        let observed_text = observed_at.to_rfc3339();
        for value in [protocol_version, target_uid, name.as_str(), observed_text.as_str()] {
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value.as_bytes());
        }
        Ok(ForumTargetProfileEvidence {
            target_uid: target_uid.to_owned(),
            player_name: name,
            observed_at,
            protocol_version,
            digest: hash.finalize().into(),
        })
    }
}

/// selector 解析失败或命中数不是恰好一个时都无法证明资料页结构。
fn select_one<'a>(
    document: &'a Html,
    selector: Result<&Selector, ()>,
) -> Result<ElementRef<'a>, InternalEvidenceError> {
    let selector = selector.map_err(|()| InternalEvidenceError::Unproven)?;
    let mut nodes = document.select(selector);
    let node = nodes.next().ok_or(InternalEvidenceError::Unproven)?;
    if nodes.next().is_some() {
        return Err(InternalEvidenceError::Unproven);
    }
    Ok(node)
}

fn borderwrap(node: ElementRef<'_>) -> Option<ElementRef<'_>> {
    node.ancestors().filter_map(ElementRef::wrap).find(|node| {
        node.value().name() == "div" && node.value().classes().any(|class| class == "borderwrap")
    })
}

fn parse_target_profile(
    source: &str,
    target: &Url,
    uid: &str,
) -> Result<String, InternalEvidenceError> {
    let fail = |stage| profile_failure(stage, InternalEvidenceError::Unproven);
    let document = Html::parse_document(source);
    let name = select_one(
        &document,
        static_selector!("forum_profile", "build_profile_selector", "#profilename"),
    )
    .map_err(|error| profile_failure(ProfileStage::NameLayout, error))?;
    let options = select_one(
        &document,
        static_selector!("forum_profile", "build_profile_selector", "#profile-options"),
    )
    .map_err(|error| profile_failure(ProfileStage::OptionsLayout, error))?;
    let name_frame = borderwrap(name).ok_or_else(|| fail(ProfileStage::ContainerLayout))?;
    if borderwrap(options).map(|node| node.id()) != Some(name_frame.id()) {
        return Err(fail(ProfileStage::ContainerLayout));
    }
    let container = name_frame
        .parent()
        .and_then(ElementRef::wrap)
        .ok_or_else(|| fail(ProfileStage::ContainerLayout))?;
    if container.value().name() != "div"
        || container.attr("class").is_some()
        || container.parent().and_then(ElementRef::wrap).is_none_or(|node| {
            node.value().name() != "div" || !node.value().classes().any(|class| class == "page")
        })
    {
        return Err(fail(ProfileStage::ContainerLayout));
    }
    // 只接受已观察的 FONT/文本名称；不把隐藏脚本、图像替代文字当显示名。
    for node in name.descendants().skip(1) {
        match node.value() {
            Node::Text(_) => {}
            Node::Element(value)
                if value.name() == "font"
                    && value.attr("style").is_none()
                    && value.attr("hidden").is_none() => {}
            _ => return Err(fail(ProfileStage::NameShape)),
        }
    }
    let full_name = name.text().collect::<String>().trim().to_owned();
    if !valid_mail_player_name(&full_name) {
        return Err(fail(ProfileStage::NameValue));
    }
    let selector = static_selector!("forum_profile", "build_identity_link_selector", "a[href]")
        .map_err(|()| fail(ProfileStage::MidLayout))?;
    let mut matches = 0;
    for anchor in container.select(selector) {
        let reference = anchor.attr("href").ok_or_else(|| fail(ProfileStage::MidLayout))?;
        let url = target.join(reference).map_err(safe_diagnostics::warn_map(
            "forum_profile",
            "resolve_identity_link",
            || fail(ProfileStage::MidLayout),
        ))?;
        // 只有撰写私信的动作码（论坛写作 `4` 或 `04`）才是候选；好友名单等其它带 MID 的链接
        // 不参与目标绑定。
        let is_target_action = anchor.text().collect::<String>().trim()
            == "Send a Personal Message"
            || url.query_pairs().any(|(key, _)| key == "MID")
                && url
                    .query_pairs()
                    .any(|(key, value)| key == "CODE" && matches!(value.as_ref(), "4" | "04"));
        if !is_target_action {
            continue;
        }
        if url.origin() != target.origin()
            || url.path() != "/index.php"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(fail(ProfileStage::MidLayout));
        }
        let mut pairs = BTreeMap::new();
        for (key, value) in url.query_pairs() {
            if !["s", "act", "CODE", "MID"].contains(&key.as_ref())
                || pairs.insert(key.into_owned(), value.into_owned()).is_some()
            {
                return Err(fail(ProfileStage::MidQuery));
            }
        }
        // 旧论坛 session query 只在当前内存剥离，永不作为后续请求参数或证据字段。
        pairs.remove("s");
        if pairs.get("CODE").is_some_and(|code| code == "04") {
            pairs.insert("CODE".to_owned(), "4".to_owned());
        }
        if pairs
            != BTreeMap::from([
                ("act".to_owned(), "Msg".to_owned()),
                ("CODE".to_owned(), "4".to_owned()),
                ("MID".to_owned(), uid.to_owned()),
            ])
        {
            return Err(fail(ProfileStage::MidBinding));
        }
        matches += 1;
    }
    if matches != 1 {
        // 数量只用于区分按钮缺失与目标歧义，不记录任何链接或页面内容。
        let error = InternalEvidenceError::Unproven;
        safe_diagnostics::warn_cause("forum_profile", "validate_mid_count", &error);
        return Err(error);
    }
    Ok(full_name)
}

#[cfg(test)]
mod tests {
    use auction_application::settlement::InternalEvidenceError;
    use url::Url;

    use super::parse_target_profile;

    fn parse(links: &str) -> Result<String, InternalEvidenceError> {
        let page = format!(
            "<div class=\"page\"><div><div class=\"borderwrap\"><div id=\"profilename\">FixturePlayer</div>\
             <div id=\"profile-options\"></div></div>{links}</div></div>"
        );
        let target = Url::parse("https://forums.e-hentai.org/index.php?showuser=100").unwrap();
        parse_target_profile(&page, &target, "100")
    }

    #[test]
    fn compose_link_accepts_both_action_code_forms_and_ignores_other_mid_links() {
        for code in ["4", "04"] {
            let links = format!(
                "<a href=\"index.php?act=Msg&amp;CODE={code}&amp;MID=100\">PM</a>\
                 <a href=\"index.php?CODE=02&amp;act=Msg&amp;MID=100\">Add to Buddies</a>"
            );
            assert_eq!(parse(&links).as_deref(), Ok("FixturePlayer"), "{code}");
        }
        for links in [
            "<a href=\"index.php?act=Msg&amp;CODE=04&amp;MID=101\">PM</a>",
            "<a href=\"index.php?CODE=02&amp;act=Msg&amp;MID=100\">Add to Buddies</a>",
        ] {
            assert_eq!(parse(links), Err(InternalEvidenceError::Unproven), "{links}");
        }
    }
}
