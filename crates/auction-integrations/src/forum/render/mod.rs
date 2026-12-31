//! 论坛目录分页与 BBCode 渲染；价格及资格仍由权威拍卖快照决定。

mod colors;
mod countdown;
mod header;
mod log;
mod lot_line;
mod settlement;
#[cfg(test)]
mod tests;
mod text;
mod titles;
mod validation;

use auction_application::forum::{
    EquipmentColorRule, FORUM_CATALOG_PAGE_SIZE, FORUM_EMPTY_CATALOG_PAGE_NOTICE,
    ForumAuctionSnapshot, ForumRenderError, ForumRenderedPost, ForumRenderedThread, ForumRenderer,
    ForumSystemLogEntry, MAX_FORUM_CATALOG_LOTS, MAX_FORUM_CATALOG_PAGES,
    forum_catalog_page_marker,
};
use auction_application::public::PublicEquipmentGameLink;
use auction_domain::{AuctionId, World};

use crate::clients::ehentai::MAXIMUM_FORUM_BODY_BYTES;
use header::write_header;
use lot_line::write_lot;
use text::{category_label, category_order, push_fmt};
use titles::thread_titles;
use validation::{valid_lot, valid_public_url};

const FORUM_SEPARATOR: &str =
    "=========================================================================================";

/// 将同一数据库快照按已冻结标色规则稳定渲染为经典论坛拍卖主题。
fn render_auction_thread_with_colors(
    snapshot: ForumAuctionSnapshot,
    equipment_links: Vec<PublicEquipmentGameLink>,
    colors: &[EquipmentColorRule],
    published_pages: Option<usize>,
) -> Result<ForumRenderedThread, ForumRenderError> {
    if snapshot.auction_id.is_nil()
        || snapshot.sequence <= 0
        || snapshot.state_version <= 0
        || snapshot.scheduled_open_at.timestamp_nanos_opt().is_none()
        || snapshot.lots.is_empty()
        || snapshot.lots.len() > MAX_FORUM_CATALOG_LOTS
        || snapshot.lots.len() != equipment_links.len()
        || snapshot.public_url.as_deref().is_some_and(|value| !valid_public_url(value))
        || published_pages.is_some_and(|pages| !(1..=MAX_FORUM_CATALOG_PAGES).contains(&pages))
    {
        return Err(ForumRenderError::InvalidSnapshot);
    }

    if snapshot.lots.iter().any(|lot| !valid_lot(lot)) || !settlement::valid_snapshot(&snapshot) {
        return Err(ForumRenderError::InvalidSnapshot);
    }
    let world_title = match snapshot.world {
        World::Main => "Main",
        World::Isekai => "Isekai",
    };
    let (title, description, reconciliation_titles) = thread_titles(&snapshot, world_title)?;

    let mut body = String::new();
    write_header(&mut body, &snapshot, world_title)?;

    let page_size = snapshot.catalog_layout.page_size();
    let page_count = published_pages.unwrap_or_else(|| snapshot.lots.len().div_ceil(page_size));
    let mut lots = snapshot.lots.into_iter().zip(equipment_links).collect::<Vec<_>>();
    // 快照按 lot 序号（入场先后）排列；先截再按分类排序，已列出的拍品不会被后来者挤出目录，
    // 否则论坛按目录识别 lot 代码时会把它的出价当成未知拍品。
    let omitted = lots.len().saturating_sub(page_count.saturating_mul(page_size));
    lots.truncate(lots.len() - omitted);
    lots.sort_by(|left, right| {
        category_order(&left.0.category)
            .cmp(&category_order(&right.0.category))
            // 未识别分类共用同一序位；按分类原文聚块，避免标题随代码交错重复。
            .then_with(|| left.0.category.cmp(&right.0.category))
            .then_with(|| left.0.code.len().cmp(&right.0.code.len()))
            .then_with(|| left.0.code.cmp(&right.0.code))
    });

    if page_count > 1 {
        write_catalog_navigation(&mut body, page_count);
    }
    let mut pages = Vec::with_capacity(page_count);
    let mut last_category = None::<String>;
    for (index, (lot, equipment_link)) in lots.into_iter().enumerate() {
        if index > 0 && index % page_size == 0 {
            finish_catalog_page(&mut body, snapshot.auction_id, pages.len() + 1)?;
            pages.push(ForumRenderedPost { body: std::mem::take(&mut body) });
            write_continuation_header(
                &mut body,
                world_title,
                snapshot.sequence,
                (pages.len() + 1, page_count),
            );
            // 跨帖重复分类标题；不改变分类编号，也不把续页当成上一页的裸文本尾部。
            last_category = None;
        }
        if last_category.as_deref() != Some(lot.category.as_str()) {
            if last_category.is_some() {
                // 分类之间保留两行空白，避免长目录中标题和上一类最后一件装备粘连。
                body.push_str("\n\n");
            }
            // 分类标题与下一行的 `[code]` 行首是论坛回读解析契约，样式调整不能改变其纯文本形状。
            push_fmt(
                &mut body,
                format_args!("[size=3][b]{}[/b][/size]\n", category_label(&lot.category)),
            );
            last_category = Some(lot.category.clone());
        }
        write_lot(
            &mut body,
            &lot,
            equipment_link,
            colors,
            snapshot.scheduled_open_at,
            snapshot.scheduled_end_at,
        )?;
        body.push('\n');
        if body.len() > MAXIMUM_FORUM_BODY_BYTES {
            return Err(ForumRenderError::BodyTooLarge);
        }
    }
    if omitted > 0 {
        push_fmt(
            &mut body,
            format_args!(
                "\n[b]{omitted} more lots are listed only on the public auction page; bid on them there.[/b]\n"
            ),
        );
    }
    finish_catalog_page(&mut body, snapshot.auction_id, pages.len() + 1)?;
    pages.push(ForumRenderedPost { body });
    while pages.len() < page_count {
        let mut body = String::new();
        let page = pages.len() + 1;
        write_continuation_header(&mut body, world_title, snapshot.sequence, (page, page_count));
        push_fmt(&mut body, format_args!("{FORUM_EMPTY_CATALOG_PAGE_NOTICE}\n"));
        finish_catalog_page(&mut body, snapshot.auction_id, page)?;
        pages.push(ForumRenderedPost { body });
    }
    let mut pages = pages.into_iter();
    let first = pages.next().ok_or(ForumRenderError::InvalidSnapshot)?;
    Ok(ForumRenderedThread {
        title,
        description,
        reconciliation_titles,
        body: first.body,
        catalog_continuation: pages.collect(),
    })
}

/// 论坛主题渲染器；颜色规则来自 Admin runtime，渲染器本身无状态。
#[derive(Debug, Clone, Default)]
pub struct ForumThreadRenderer {
    colors: Vec<EquipmentColorRule>,
}

impl ForumThreadRenderer {
    /// 使用启动时已校验的装备标色规则构造渲染器；保留多选维度与规则优先级。
    pub fn with_colors(colors: Vec<EquipmentColorRule>) -> Self {
        Self { colors }
    }
}

impl ForumRenderer for ForumThreadRenderer {
    fn render(
        &self,
        snapshot: ForumAuctionSnapshot,
        equipment_links: Vec<PublicEquipmentGameLink>,
        published_pages: Option<usize>,
    ) -> Result<ForumRenderedThread, ForumRenderError> {
        render_auction_thread_with_colors(snapshot, equipment_links, &self.colors, published_pages)
    }

    fn render_system_log(
        &self,
        auction_id: AuctionId,
        catalog_page_count: usize,
        processed_through_post_number: usize,
        entries: Vec<ForumSystemLogEntry>,
    ) -> Result<ForumRenderedPost, ForumRenderError> {
        log::render_system_log(
            auction_id,
            catalog_page_count,
            processed_through_post_number,
            entries,
        )
    }
}

/// 首帖与续页使用同一页尾和独立字节上限，任何一页超限都在远端写入前失败。
fn finish_catalog_page(
    body: &mut String,
    auction_id: AuctionId,
    post_number: usize,
) -> Result<(), ForumRenderError> {
    push_fmt(body, format_args!("{FORUM_SEPARATOR}\n"));
    body.push_str(
        "[size=1][color=#666666][i]The public auction page remains authoritative for live auction state.[/i][/color][/size]\n",
    );
    push_fmt(
        body,
        format_args!(
            "[size=1][color=transparent]{}[/color][/size]\n",
            forum_catalog_page_marker(auction_id, post_number)
        ),
    );
    if body.len() > MAXIMUM_FORUM_BODY_BYTES {
        return Err(ForumRenderError::BodyTooLarge);
    }
    Ok(())
}

fn write_continuation_header(
    body: &mut String,
    world_title: &str,
    sequence: i64,
    (page, page_count): (usize, usize),
) {
    push_fmt(
        body,
        format_args!(
            "[size=3][b]{world_title} Equipment Auction - Session {sequence:03} - Catalog {page}/{page_count}[/b][/size]\n"
        ),
    );
    write_catalog_navigation(body, page_count);
}

fn write_catalog_navigation(body: &mut String, page_count: usize) {
    push_fmt(
        body,
        format_args!(
            "[size=1]Equipment: posts #1-#{page_count} (at most {FORUM_CATALOG_PAGE_SIZE} per post). Updates: #{}. Bids: #{} onward.[/size]\n\n",
            page_count + 1,
            page_count + 2
        ),
    );
}
