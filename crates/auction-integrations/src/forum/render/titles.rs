//! 主题标题、历史对账标题集合与描述；标题形状是论坛只读核对的身份契约。

use auction_application::forum::{
    ForumAuctionSnapshot, ForumRenderError, MAX_FORUM_RECONCILIATION_TITLES,
};
use auction_domain::AuctionStatus;
use sha2::{Digest, Sha256};

use super::text::format_forum_time;
use crate::clients::ehentai::MAXIMUM_FORUM_TITLE_RUNES;

const MAX_TITLE_BYTES: usize = 512;

/// 返回 (当前标题, 描述, 对账标题集合)；任一超过发帖上限即按无效快照失败关闭。
pub(super) fn thread_titles(
    snapshot: &ForumAuctionSnapshot,
    world_title: &str,
) -> Result<(String, String, Vec<String>), ForumRenderError> {
    let title = topic_title(world_title, snapshot.sequence, snapshot.state);
    let mut reconciliation_titles = Vec::with_capacity(MAX_FORUM_RECONCILIATION_TITLES);
    for state in [
        AuctionStatus::Draft,
        AuctionStatus::Preview,
        AuctionStatus::Live,
        AuctionStatus::Final,
        AuctionStatus::Settling,
        AuctionStatus::Settled,
        AuctionStatus::Cancelled,
    ] {
        if state != snapshot.state {
            reconciliation_titles.push(topic_title(world_title, snapshot.sequence, state));
        }
        // 无前缀的上一版状态标题只保留当时 50 字符边界内的实际可发布形式。
        let previous_title = format!(
            "{world_title} Equipment Auction - Session {:03} ({})",
            snapshot.sequence,
            topic_state(state)
        );
        if previous_title.chars().count() <= 50 {
            reconciliation_titles.push(previous_title);
        }
        // 升级前的短标题仍是只读核对候选，不能因改名把未知发帖当成不存在。
        reconciliation_titles.push(format!(
            "[Auction] {world_title} #{:03} ({})",
            snapshot.sequence,
            topic_state(state)
        ));
    }
    let sequence_width = (snapshot.sequence.ilog10() as usize + 1).max(3);
    let previous_title_width = "[Auction] ".len()
        + world_title.len()
        + " Equipment Auction - Session ".len()
        + sequence_width;
    // 更早的无状态标题沿用当时 50 字符边界；不补造或截断历史身份。
    if previous_title_width <= 50 {
        reconciliation_titles.push(format!(
            "[Auction] {world_title} Equipment Auction - Session {:03}",
            snapshot.sequence
        ));
    }
    let digest = Sha256::digest(snapshot.auction_id.as_uuid().as_bytes());
    reconciliation_titles.push(format!(
        "[Auction] HV#{} {} {:02x}{:02x}{:02x}{:02x}",
        snapshot.sequence,
        snapshot.world.as_str(),
        digest[0],
        digest[1],
        digest[2],
        digest[3]
    ));
    let description = snapshot.scheduled_end_at.map_or_else(
        || {
            format!(
                "Bid Start:{} / Bid End:Not scheduled",
                format_forum_time(snapshot.scheduled_open_at)
            )
        },
        |scheduled_end_at| {
            format!(
                "Bid Start:{} / Bid End:{}",
                format_forum_time(snapshot.scheduled_open_at),
                format_forum_time(scheduled_end_at)
            )
        },
    );
    if title.len() > MAX_TITLE_BYTES
        || title.chars().count() > MAXIMUM_FORUM_TITLE_RUNES
        || reconciliation_titles
            .iter()
            .any(|candidate| candidate.chars().count() > MAXIMUM_FORUM_TITLE_RUNES)
        || description.len() > MAX_TITLE_BYTES
    {
        return Err(ForumRenderError::InvalidSnapshot);
    }
    Ok((title, description, reconciliation_titles))
}

fn topic_title(world: &str, sequence: i64, state: AuctionStatus) -> String {
    format!("[Auction] {world} Equipment Auction - Session {sequence:03} ({})", topic_state(state))
}

fn topic_state(state: AuctionStatus) -> &'static str {
    match state {
        AuctionStatus::Draft => "Draft",
        AuctionStatus::Preview => "Preview",
        AuctionStatus::Live => "Live",
        AuctionStatus::Final => "Final",
        AuctionStatus::Settling => "Settling",
        AuctionStatus::Settled => "Settled",
        AuctionStatus::Cancelled => "Cancelled",
    }
}
