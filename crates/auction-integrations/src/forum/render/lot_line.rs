//! 目录中的单件拍品行：seller/start/current 等纯文本标签是论坛目录回读解析契约。

use auction_application::forum::{
    EquipmentColorRule, ForumCurrentBidSource, ForumLotSnapshot, ForumRenderError,
};
use auction_application::public::PublicEquipmentGameLink;
use auction_domain::LotStatus;
use auction_time::Timestamp;

use super::colors::colored_equipment_name;
use super::settlement;
use super::text::{bbcode_text, format_credits, format_forum_time, push_fmt};
use crate::clients::ehentai::PRODUCTION_ENDPOINT;

/// 追加一行拍品（不含行尾换行）。
pub(super) fn write_lot(
    body: &mut String,
    lot: &ForumLotSnapshot,
    equipment_link: PublicEquipmentGameLink,
    colors: &[EquipmentColorRule],
    scheduled_open_at: Timestamp,
    scheduled_end_at: Option<Timestamp>,
) -> Result<(), ForumRenderError> {
    let equipment_url = equipment_link.into_url();
    push_fmt(
        body,
        format_args!(
            "[b][{}][/b] [url={}][b]{}[/b][/url]",
            lot.code,
            equipment_url,
            colored_equipment_name(lot, colors)
        ),
    );
    // 装备事实直接追加到最终帖子，避免每件装备分配字段 Vec、临时字符串和 join 副本。
    if lot.equipment_level.is_some()
        || lot.primary_attribute_initials.is_some()
        || lot.avg_roll_tenths.is_some()
    {
        body.push_str(" (");
        let mut separator = "";
        if let Some(level) = lot.equipment_level {
            push_fmt(body, format_args!("Lv.{level}"));
            separator = ", ";
        }
        if let Some(initials) = lot.primary_attribute_initials.as_deref() {
            body.push_str(separator);
            body.push_str(initials);
            separator = ", ";
        }
        if let Some(tenths) = lot.avg_roll_tenths {
            push_fmt(body, format_args!("{separator}Ave: {}.{:01}%", tenths / 10, tenths % 10));
        }
        body.push(')');
    }
    // seller/start/current 的纯文本标签由论坛目录回读解析器消费，必须保持稳定。
    push_fmt(
        body,
        format_args!(
            " (seller: {}) (start: {})",
            bbcode_text(&lot.seller),
            format_credits(lot.start_price)
        ),
    );
    // 首笔合法竞价可以恰好等于起拍价；只要已有领先者，也必须展示当前事实与来源。
    if lot.current_price > lot.start_price || lot.current_bidder.is_some() {
        push_fmt(body, format_args!(" | [b]Current: {}[/b]", format_credits(lot.current_price)));
        if let Some(bidder) = lot.current_bidder.as_deref() {
            push_fmt(body, format_args!(" by {}", bbcode_text(bidder)));
            match lot.current_bid_source.as_ref() {
                Some(ForumCurrentBidSource::Forum { post_number, thread_id, post_id }) => {
                    push_fmt(
                        body,
                        format_args!(
                            " ([url={PRODUCTION_ENDPOINT}/index.php?showtopic={thread_id}&p={post_id}#entry{post_id}]#{post_number}[/url])"
                        ),
                    );
                }
                Some(ForumCurrentBidSource::Proxy) => body.push_str(" (proxy)"),
                None => {}
            }
        }
    }
    settlement::write_annotation(body, lot, scheduled_open_at, scheduled_end_at)?;
    if let Some(effective_end_at) = lot.effective_end_at
        && Some(effective_end_at) != scheduled_end_at
    {
        push_fmt(body, format_args!(" | Ends: {}", format_forum_time(effective_end_at)));
    }
    if lot.status != LotStatus::Live {
        // 状态的稳定名称只含小写字母与下划线，不需要 BBCode 转义。
        push_fmt(body, format_args!(" | [b]Status:[/b] {}", lot.status.as_str()));
    }
    Ok(())
}
