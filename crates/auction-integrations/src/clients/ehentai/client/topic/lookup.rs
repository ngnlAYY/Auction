//! 精确标题查找；不同精确标题或同标题重复主题必须失败关闭。

use auction_application::forum::ForumPublishedThread;
use scraper::Html;
use url::Url;

use crate::clients::ehentai::client::EhentaiClient;
use crate::clients::ehentai::error::{EhentaiError, EhentaiOperation};
use crate::clients::ehentai::forms::{clean_line, link_selector};
use crate::safe_diagnostics;

impl EhentaiClient {
    pub(in crate::clients::ehentai::client) fn find_topic(
        &self,
        board_url: &Url,
        board_id: i32,
        title: &str,
        reconciliation_titles: &[String],
        body: &[u8],
        operation: EhentaiOperation,
    ) -> Result<Option<auction_application::forum::ForumPublishedThread>, EhentaiError> {
        let html = std::str::from_utf8(body).map_err(safe_diagnostics::warn_map(
            "forum_topic",
            "decode_topic_lookup",
            || EhentaiError::protocol(operation, false),
        ))?;
        let document = Html::parse_document(html);
        let selector = link_selector().map_err(safe_diagnostics::error_map(
            "forum_topic",
            "load_lookup_link_selector",
            || EhentaiError::protocol(operation, false),
        ))?;
        let mut matched = None::<ForumPublishedThread>;
        for element in document.select(selector) {
            let label = clean_line(&element.text().collect::<String>());
            if label != title && !reconciliation_titles.iter().any(|candidate| candidate == &label)
            {
                continue;
            }
            // 精确标题命中却解析不出引用（缺 href、跨源、错版面、损坏标识）意味着
            // 无法证明同名主题唯一；必须失败关闭，不能当作“不存在”去新建重复主题。
            let reference = element
                .value()
                .attr("href")
                .ok_or_else(|| EhentaiError::protocol(operation, false))?;
            let published = self
                .topic_from_reference(board_url, reference, board_id, operation)
                .ok_or_else(|| EhentaiError::protocol(operation, false))?;
            // 不能取第一个结果后新建或更新。
            if matched.as_ref().is_some_and(|previous| previous.thread_id != published.thread_id) {
                return Err(EhentaiError::protocol(operation, false));
            }
            matched = Some(published);
        }
        Ok(matched)
    }
}
