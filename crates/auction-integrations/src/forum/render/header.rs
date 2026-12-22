//! 首帖页首：倒计时、场次信息列表与规则区；形状须能被论坛原样回读。

use auction_application::forum::{ForumAuctionSnapshot, ForumRenderError};

use super::text::{bbcode_text, format_forum_time, push_fmt};
use super::{FORUM_SEPARATOR, countdown};
use crate::clients::ehentai::PRODUCTION_ENDPOINT;

pub(super) fn write_header(
    body: &mut String,
    snapshot: &ForumAuctionSnapshot,
    world_title: &str,
) -> Result<(), ForumRenderError> {
    // 本场收件在正式开拍时切换至后继草稿；已有实际开拍时间时优先展示事实时间。
    countdown::write_countdowns(
        body,
        snapshot.auction_id,
        snapshot.public_url.as_deref(),
        snapshot.opened_at.unwrap_or(snapshot.scheduled_open_at),
        snapshot.scheduled_end_at,
    )?;
    // 采用参考主题的左对齐标题、分隔线、嵌套列表和代码块；拍品行仍保持纯文本形状，供目录回读解析。
    push_fmt(
        body,
        format_args!(
            "[size=5][b][HV Auction System] {world_title} World Equipment Auction - Session {:03}[/b][/size]\n",
            snapshot.sequence
        ),
    );
    // 论坛回读会删除开列表前、外层闭列表后的换行；直接生成其稳定形状，避免放宽正文比较。
    body.push_str(FORUM_SEPARATOR);
    body.push_str("[list]\n[*][b]World:[/b] ");
    body.push_str(snapshot.world.as_str());
    body.push('\n');
    push_fmt(
        body,
        format_args!(
            "[*][b]Bidding opens:[/b] {}\n",
            format_forum_time(snapshot.scheduled_open_at)
        ),
    );
    if let Some(opened_at) = snapshot.opened_at {
        push_fmt(body, format_args!("[*][b]Opened:[/b] {}\n", format_forum_time(opened_at)));
    }
    if let Some(scheduled_end_at) = snapshot.scheduled_end_at {
        push_fmt(
            body,
            format_args!("[*][b]Bidding deadline:[/b] {}\n", format_forum_time(scheduled_end_at)),
        );
    }
    if let Some(public_url) = snapshot.public_url.as_deref() {
        // 论坛会截短纯 URL 链接文字并把省略号写回 BBCode；内层粗体保留完整地址及回读证明。
        push_fmt(
            body,
            format_args!(
                "[*][b]Auction address:[/b] [url={public_url}][b]{}[/b][/url]\n",
                bbcode_text(public_url)
            ),
        );
    }
    let system_url = format!("{PRODUCTION_ENDPOINT}/index.php?showtopic=301946");
    push_fmt(body, format_args!("[*][b]About system:[/b] [url={system_url}]{system_url}[/url]\n"));
    // 规则区是玩家可见的现行行为摘要，语义以 docs/guide/forum.md 为准：start 只在 lot 尚无出价时
    // 按起拍价出价；notify 只标记 lot，提醒渠道由账号偏好决定，mm/pm 参数不改变渠道。只沿用已验证可原样回读的列表与
    // [code] 形状，避免固定楼层正文比较因论坛规范化而失配。
    body.push_str(
        "[/list]\
         [size=3][b]Auction Rules and Bidding[/b][/size]\
         [list]\n\
         [*]The public auction page is authoritative for prices, leaders and deadlines.\n\
         [*][b]Bidding commands:[/b]\
         [list]\n\
         [*]Post one command per line.\n\
         [*]Example: [code]One01 200k[/code]\n\
         [*]A lot with no bids yet can be opened at its starting price: \
         [code]One01 start[/code]\n\
         [*]Proxy bidding is available only on the public auction page; forum proxy lines are \
         ignored.\n\
         [*]Outbid notices cover marked lots. Accepted bids and new proxy authorizations mark \
         the lot; you can also mark lots on the public auction page or post lot codes followed \
         by notify:\n\
         [code]One01 notify[/code]\n\
         [*]Notices use the channels chosen in My information / Outbid notifications on the \
         public auction page: MoogleMail by default; forum PM needs a linked forum account and \
         is only for outbid notices, not settlement or COD. notify mm and notify pm work the \
         same as notify and do not change the channels.\n\
         [*]Amounts are Credits and must use the 1k grid. Extra words make a command invalid.\n\
         [/list]\n\
         [/list]",
    );
    push_fmt(body, format_args!("{FORUM_SEPARATOR}\n"));
    Ok(())
}
