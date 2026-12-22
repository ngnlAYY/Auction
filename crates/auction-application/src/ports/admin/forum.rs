//! 论坛拍卖主题的解析结果模型与解析错误。
//! 由 `auction-integrations` 的论坛客户端解析已读取的主题页面后产出，供回帖导入与目录核对
//! 使用；不写数据库，也不把解析成功当作已经发布的论坛事实。

use auction_domain::valid_text;
use thiserror::Error;

const MAX_FORUM_CATEGORY_COUNT: usize = 256;
// 累计命令数与文本量只是解析器的内部自检，必须容得下读取端放行的任何主题（最多 20 页 × 20 帖、
// 累计 32 MiB），否则若干条合规回帖合起来就能让整场导入停摆：命令按每帖上限推得 400 × 1,000；
// 同一段原文最多在帖子、命令或两份告警里各留一份，加上逐条的固定字段不超过读取总量的四倍。
const MAX_FORUM_PREVIEW_TEXT_BYTES: usize = 128 * 1024 * 1024;
const MAX_FORUM_PREVIEW_COMMANDS: usize = 400_000;
/// 一次解析结果的告警总数上限；同一告警在帖子级与结果级各计一次。
pub const MAX_FORUM_PREVIEW_WARNINGS: usize = 20_000;
/// 单帖命令数与告警数各自的上限；解析器超过后丢弃该帖的后续项，不影响其他帖子。
pub const MAX_FORUM_POST_ITEMS: usize = 1_000;
/// 单行命令的 lot 代码上限；解析器把超限的行降级为告警。
pub const MAX_FORUM_COMMAND_LOT_CODES: usize = 64;
/// 命令或告警保留的单行原文上限（字节）。
pub const MAX_FORUM_LINE_BYTES: usize = 16_384;
/// 单帖正文上限（字节）。
pub const MAX_FORUM_POST_TEXT_BYTES: usize = 1_000_000;
const MAX_FORUM_LOTS: usize = 10_000;
const MAX_FORUM_POSTS: usize = 10_000;

/// 解析后的论坛拍品行。
#[derive(Clone)]
pub struct AdminForumLot {
    pub code: String,
    pub category: String,
    pub description: String,
    pub seller: Option<String>,
    pub start_price: i64,
    pub material: bool,
    pub current_bidder: Option<String>,
    pub current_price: Option<i64>,
}

auction_domain::redacted_debug!(AdminForumLot |v| {
    "description_bytes" => v.description.len(),
    "seller_present" => v.seller.is_some(),
    start_price,
    material,
    "current_bidder_present" => v.current_bidder.is_some(),
    current_price,
});

/// 解析后的论坛目录。
#[derive(Clone)]
pub struct AdminForumCatalog {
    pub categories: Vec<String>,
    pub lots: Vec<AdminForumLot>,
    pub warnings: Vec<AdminForumWarning>,
}

auction_domain::redacted_debug!(AdminForumCatalog |v| {
    "category_count" => v.categories.len(),
    "lot_count" => v.lots.len(),
    "warning_count" => v.warnings.len(),
});

/// 解析后的论坛帖子。
#[derive(Clone)]
pub struct AdminForumPost {
    pub id: String,
    pub author_id: Option<String>,
    pub author: Option<String>,
    pub text: String,
    pub edited: bool,
}

auction_domain::redacted_debug!(AdminForumPost |v| {
    "author_id_present" => v.author_id.is_some(),
    "author_present" => v.author.is_some(),
    "text_bytes" => v.text.len(),
    edited,
});

#[derive(Clone)]
pub struct AdminForumCommand {
    pub line: usize,
    pub text: String,
    pub actor: Option<String>,
    pub lot_codes: Vec<String>,
    pub kind: String,
    pub amount: Option<i64>,
    pub notify: Option<String>,
}

auction_domain::redacted_debug!(AdminForumCommand |v| {
    line,
    "text_bytes" => v.text.len(),
    "actor_present" => v.actor.is_some(),
    "lot_count" => v.lot_codes.len(),
    amount,
    "notify_present" => v.notify.is_some(),
});

/// 解析后的帖子命令集合。
#[derive(Clone)]
pub struct AdminForumBidPost {
    pub post: AdminForumPost,
    pub commands: Vec<AdminForumCommand>,
    pub warnings: Vec<AdminForumWarning>,
    pub ignored: bool,
}

auction_domain::redacted_debug!(AdminForumBidPost |v| {
    post,
    "command_count" => v.commands.len(),
    "warning_count" => v.warnings.len(),
    ignored,
});

/// 解析警告；文本只保留有界的原始行，便于管理员定位问题。
#[derive(Clone)]
pub struct AdminForumWarning {
    pub line: usize,
    pub code: String,
    pub message: String,
    pub text: Option<String>,
    pub post_id: Option<String>,
}

auction_domain::redacted_debug!(AdminForumWarning |v| {
    line,
    "text_bytes" => v.text.as_ref().map(String::len),
    "post_id_present" => v.post_id.is_some(),
});

#[derive(Clone)]
pub struct AdminForumPreviewResult {
    /// 目录首帖的远端稳定 post ID；Admin HTTP 契约无需暴露该内部写入证明。
    pub catalog_post_id: String,
    /// 目录首帖的规范纯文本；只用于固定楼层归属校验，不进入 Admin HTTP 契约。
    pub catalog_post_text: String,
    pub catalog: AdminForumCatalog,
    pub posts: Vec<AdminForumBidPost>,
    pub warnings: Vec<AdminForumWarning>,
}

// 论坛输入可能含装备 URL 和 key；调试输出只展示结构与长度，不输出任何原始文本。
auction_domain::redacted_debug!(AdminForumPreviewResult |v| {
    "catalog_post_text_bytes" => v.catalog_post_text.len(),
    catalog,
    "post_count" => v.posts.len(),
    "warning_count" => v.warnings.len(),
});

impl AdminForumPreviewResult {
    /// 解析器输出的内部自检：玩家回帖的超限由解析器按单行或单帖降级，不得走到这里失败。
    pub fn validate(&self) -> Result<(), AdminForumPreviewError> {
        if self.catalog.categories.len() > MAX_FORUM_CATEGORY_COUNT
            || self.catalog.lots.len() > MAX_FORUM_LOTS
            || self.posts.len() > MAX_FORUM_POSTS
            || self.warnings.len() > MAX_FORUM_PREVIEW_WARNINGS
            || self.catalog.warnings.len() > MAX_FORUM_PREVIEW_WARNINGS
            || self.posts.iter().any(|post| {
                post.commands.len() > MAX_FORUM_POST_ITEMS
                    || post.warnings.len() > MAX_FORUM_POST_ITEMS
            })
        {
            return Err(AdminForumPreviewError::ParseFailed);
        }
        let command_count = self
            .posts
            .iter()
            .fold(0_usize, |count, post| count.saturating_add(post.commands.len()));
        let warning_count = self.posts.iter().fold(
            self.catalog.warnings.len().saturating_add(self.warnings.len()),
            |count, post| count.saturating_add(post.warnings.len()),
        );
        if command_count > MAX_FORUM_PREVIEW_COMMANDS || warning_count > MAX_FORUM_PREVIEW_WARNINGS
        {
            return Err(AdminForumPreviewError::ParseFailed);
        }
        let mut text_bytes = 0_usize;
        add_text_bytes(&mut text_bytes, &self.catalog_post_id);
        add_text_bytes(&mut text_bytes, &self.catalog_post_text);
        for category in &self.catalog.categories {
            add_text_bytes(&mut text_bytes, category);
        }
        for lot in &self.catalog.lots {
            add_text_bytes(&mut text_bytes, &lot.code);
            add_text_bytes(&mut text_bytes, &lot.category);
            add_text_bytes(&mut text_bytes, &lot.description);
            add_optional_text_bytes(&mut text_bytes, lot.seller.as_deref());
            add_optional_text_bytes(&mut text_bytes, lot.current_bidder.as_deref());
        }
        for warning in &self.catalog.warnings {
            add_warning_text_bytes(&mut text_bytes, warning);
        }
        for warning in &self.warnings {
            add_warning_text_bytes(&mut text_bytes, warning);
        }
        for post in &self.posts {
            add_text_bytes(&mut text_bytes, &post.post.id);
            add_optional_text_bytes(&mut text_bytes, post.post.author_id.as_deref());
            add_optional_text_bytes(&mut text_bytes, post.post.author.as_deref());
            add_text_bytes(&mut text_bytes, &post.post.text);
            for command in &post.commands {
                add_text_bytes(&mut text_bytes, &command.text);
                add_optional_text_bytes(&mut text_bytes, command.actor.as_deref());
                add_text_bytes(&mut text_bytes, &command.kind);
                add_optional_text_bytes(&mut text_bytes, command.notify.as_deref());
                for code in &command.lot_codes {
                    add_text_bytes(&mut text_bytes, code);
                }
            }
            for warning in &post.warnings {
                add_warning_text_bytes(&mut text_bytes, warning);
            }
        }
        if self.catalog.lots.is_empty()
            || !valid_text(&self.catalog_post_id, 256)
            || self.catalog_post_text.is_empty()
            || self.catalog_post_text.len() > 1_000_000
            || text_bytes > MAX_FORUM_PREVIEW_TEXT_BYTES
            || self.catalog.categories.iter().any(|value| !valid_text(value, 128))
            || self.catalog.lots.iter().any(|lot| {
                !valid_text(&lot.code, 16)
                    || !valid_text(&lot.category, 128)
                    || !valid_text(&lot.description, 16_384)
                    || lot.seller.as_deref().is_some_and(|value| !valid_text(value, 256))
                    || lot.start_price <= 0
                    || lot.current_bidder.as_deref().is_some_and(|value| !valid_text(value, 256))
                    || lot.current_price.is_some_and(|value| value <= 0)
            })
            || self.catalog.warnings.iter().any(|warning| !valid_forum_warning(warning))
            || self.warnings.iter().any(|warning| !valid_forum_warning(warning))
            || self.posts.iter().any(|post| {
                !valid_text(&post.post.id, 256)
                    || post.post.text.len() > MAX_FORUM_POST_TEXT_BYTES
                    || post.post.author_id.as_deref().is_some_and(|value| !valid_text(value, 256))
                    || post.post.author.as_deref().is_some_and(|value| !valid_text(value, 256))
                    || post.commands.len() > MAX_FORUM_POST_ITEMS
                    || post.warnings.len() > MAX_FORUM_POST_ITEMS
                    || post.commands.iter().any(|command| !valid_forum_command(command))
                    || post.warnings.iter().any(|warning| !valid_forum_warning(warning))
            })
        {
            return Err(AdminForumPreviewError::ParseFailed);
        }
        Ok(())
    }
}

/// 原始帖子行只要求非空、有界且不含换行；解析器按空白切分，行内允许制表符等
/// 控制空白，不能套用规范单行文本规则，否则合法命令会被整帖判为 ParseFailed。
fn valid_raw_line(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && !value
            .chars()
            .any(|character| matches!(character, '\r' | '\n' | '\u{2028}' | '\u{2029}'))
}

fn valid_forum_command(command: &AdminForumCommand) -> bool {
    command.line > 0
        && valid_raw_line(&command.text, MAX_FORUM_LINE_BYTES)
        && command.actor.as_deref().is_none_or(|value| valid_text(value, 256))
        && command.lot_codes.len() <= MAX_FORUM_COMMAND_LOT_CODES
        && command.lot_codes.iter().all(|code| valid_text(code, 16))
        && valid_text(&command.kind, 64)
        && command.amount.is_none_or(|amount| amount > 0)
        && command.notify.as_deref().is_none_or(|value| valid_text(value, 64))
}

fn valid_forum_warning(warning: &AdminForumWarning) -> bool {
    (warning.line > 0 || warning.code == "edited_post_ignored" && warning.post_id.is_some())
        && valid_text(&warning.code, 128)
        && valid_text(&warning.message, 1_024)
        && warning.text.as_deref().is_none_or(|value| valid_raw_line(value, MAX_FORUM_LINE_BYTES))
        && warning.post_id.as_deref().is_none_or(|value| valid_text(value, 256))
}

fn add_text_bytes(total: &mut usize, value: &str) {
    *total = total.saturating_add(value.len());
}

fn add_optional_text_bytes(total: &mut usize, value: Option<&str>) {
    if let Some(value) = value {
        add_text_bytes(total, value);
    }
}

fn add_warning_text_bytes(total: &mut usize, warning: &AdminForumWarning) {
    add_text_bytes(total, &warning.code);
    add_text_bytes(total, &warning.message);
    add_optional_text_bytes(total, warning.text.as_deref());
    add_optional_text_bytes(total, warning.post_id.as_deref());
}

/// Admin 论坛预览错误。
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum AdminForumPreviewError {
    #[error("论坛拍卖内容无法解析")]
    ParseFailed,
}
