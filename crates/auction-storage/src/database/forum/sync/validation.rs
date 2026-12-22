//! 论坛主题同步的输入闭集、编码约束和后端能力错误。

pub(super) use crate::database::storage_error;
use auction_application::core::ApplicationError;
use auction_application::forum::{
    ForumPublishedLayout, ForumPublishedThread, ForumRenderedPost, ForumRenderedThread,
    ForumSyncClaim,
};
use auction_domain::World;
use auction_domain::equipment::taxonomy::EquipmentCategory;
pub(super) use auction_domain::valid_text;

pub(super) const MAX_CLAIM_BATCH_SIZE: u16 = 100;
pub(super) const MAX_WORKER_ID_BYTES: usize = 256;
pub(super) const MAX_FAILURE_CODE_BYTES: usize = 128;
pub(super) const MAX_FAILURE_DETAIL_BYTES: usize = 2048;
pub(super) const MAX_THREAD_ID_BYTES: usize = 64;
pub(super) const MAX_FIXED_POST_ID_BYTES: usize = 32;
pub(super) const MAX_THREAD_URL_BYTES: usize = 2048;
pub(super) const MAX_RENDERED_TITLE_BYTES: usize = 512;
pub(super) const MAX_RENDERED_DESCRIPTION_BYTES: usize = 512;
pub(super) const MAX_RENDERED_BODY_BYTES: usize = 65_531;

pub(super) fn valid_claim(claim: &ForumSyncClaim) -> bool {
    !claim.auction_id.is_nil()
        && !claim.claim_token.is_nil()
        && valid_text(&claim.worker_id, MAX_WORKER_ID_BYTES)
        && claim.claim_fencing > 0
        && claim.source_revision > 0
        && claim
            .existing_thread_id
            .as_ref()
            .is_none_or(|value| valid_decimal_id(value, MAX_THREAD_ID_BYTES))
        && claim
            .previous_failure_code
            .as_ref()
            .is_none_or(|code| valid_text(code, MAX_FAILURE_CODE_BYTES))
        && claim.claimed_at.timestamp_nanos_opt().is_some()
        && claim.lease_until > claim.claimed_at
}

pub(super) fn valid_rendered(rendered: &ForumRenderedThread) -> bool {
    auction_domain::valid_text(&rendered.title, MAX_RENDERED_TITLE_BYTES)
        && valid_text(&rendered.description, MAX_RENDERED_DESCRIPTION_BYTES)
        && rendered.reconciliation_titles.len()
            <= auction_application::forum::MAX_FORUM_RECONCILIATION_TITLES
        && rendered.reconciliation_titles.iter().enumerate().all(|(index, value)| {
            valid_text(value, MAX_RENDERED_TITLE_BYTES)
                && value != &rendered.title
                && !rendered.reconciliation_titles[..index].contains(value)
        })
        && rendered.catalog_continuation.len() < auction_application::forum::MAX_FORUM_CATALOG_PAGES
        && rendered.catalog_continuation.iter().all(valid_rendered_post)
        && !rendered.body.trim().is_empty()
        && rendered.body.len() <= MAX_RENDERED_BODY_BYTES
        && !rendered
            .body
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
}

pub(super) fn valid_rendered_post(rendered: &ForumRenderedPost) -> bool {
    !rendered.body.trim().is_empty()
        && rendered.body.len() <= MAX_RENDERED_BODY_BYTES
        && !rendered
            .body
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
}

/// 回帖侧固定楼层更新的渲染校验：目录首楼（含续页）与系统日志楼。
pub(in crate::database::forum) fn valid_fixed_post_update(
    catalog: &ForumRenderedThread,
    system_log: &ForumRenderedPost,
) -> bool {
    valid_rendered(catalog) && valid_rendered_post(system_log)
}

pub(super) fn valid_published(published: &ForumPublishedThread) -> bool {
    published.board_id > 0
        && valid_decimal_id(&published.thread_id, MAX_THREAD_ID_BYTES)
        && valid_text(&published.thread_url, MAX_THREAD_URL_BYTES)
        && published.thread_url.starts_with("https://")
}

pub(super) fn valid_layout(published: &ForumPublishedLayout) -> bool {
    valid_published(&published.thread)
        && valid_decimal_id(&published.catalog_post_id, MAX_FIXED_POST_ID_BYTES)
        && valid_decimal_id(&published.system_log_post_id, MAX_FIXED_POST_ID_BYTES)
        && super::super::catalog::valid_page_ids(
            &published.catalog_post_id,
            &published.system_log_post_id,
            published.catalog_continuation_post_ids.iter().map(String::as_str),
        )
}

/// 论坛帖子、主题与账号的正十进制 ID，拒绝前导零；sync 与 reply 共用。
pub(in crate::database::forum) fn valid_decimal_id(value: &str, maximum: usize) -> bool {
    auction_domain::valid_positive_decimal(value, maximum)
}

pub(in crate::database::forum) fn parse_world(value: &str) -> Result<World, ApplicationError> {
    World::from_name(value).ok_or_else(|| storage_error("论坛快照世界不在闭集内"))
}

/// 论坛可竞价代码与网站、邮件显示的代码共用领域前缀；论坛按代码定位竞价目标，
/// 因此未知分类与非正序号失败关闭，不回退为展示用的 `Lot` 前缀。
pub(in crate::database::forum) fn lot_code(
    category: &str,
    lot_number: i32,
) -> Result<String, ApplicationError> {
    let Some(category) = EquipmentCategory::from_name(category) else {
        return Err(storage_error("论坛快照装备分类不在闭集内"));
    };
    if lot_number <= 0 {
        return Err(storage_error("论坛快照分类序号必须为正数"));
    }
    Ok(category.lot_code(i64::from(lot_number)))
}
