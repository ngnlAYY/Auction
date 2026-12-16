//! Public 竞价日志查询端口。

use auction_domain::AuctionStatus;
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::core::ApplicationFuture;

/// 公开竞价日志兼容页允许的最大 offset。
pub const MAX_PUBLIC_BID_LOG_OFFSET: i64 = 10_000;
/// Public 竞价日志单页的最大条数，与公开分页契约一致。
pub const MAX_PUBLIC_BID_LOG_LIMIT: i64 = 200;
/// 世界筛选文本允许的最大字节数；HTTP 边界共用同一常量。
pub const MAX_PUBLIC_BID_LOG_WORLD_FILTER_BYTES: usize = 64;
/// lot code 筛选文本允许的最大字节数；HTTP 边界共用同一常量。
pub const MAX_PUBLIC_BID_LOG_LOT_FILTER_BYTES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicBidLogListRequest {
    pub auction_id: Uuid,
    pub world_id: Option<String>,
    pub lot_id: Option<Uuid>,
    /// 人类可读 lot code 的大小写不敏感全局筛选；与 UUID 精确筛选互斥。
    pub lot_code: Option<String>,
    pub limit: i64,
    pub offset: i64,
    pub cursor: Option<PublicBidLogCursor>,
}

impl PublicBidLogListRequest {
    /// 在应用端口边界校验资源标识、筛选文本和两种分页模式的互斥关系。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.auction_id.is_nil()
            || self.world_id.as_deref().is_some_and(|world| {
                world.is_empty()
                    || world.len() > MAX_PUBLIC_BID_LOG_WORLD_FILTER_BYTES
                    || world != world.trim()
            })
            || self.lot_id.is_some_and(|lot_id| lot_id.is_nil())
            || self.lot_id.is_some() && self.lot_code.is_some()
            || self.lot_code.as_deref().is_some_and(|lot_code| {
                lot_code.is_empty()
                    || lot_code.len() > MAX_PUBLIC_BID_LOG_LOT_FILTER_BYTES
                    || lot_code != lot_code.trim()
                    || !lot_code.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
            || self.limit < 1
            || self.limit > MAX_PUBLIC_BID_LOG_LIMIT
            || self.offset < 0
            || self.offset > MAX_PUBLIC_BID_LOG_OFFSET
            || self.cursor.is_some() && self.offset != 0
        {
            return Err("公开竞价日志分页参数无效");
        }
        if let Some(PublicBidLogCursor::Boundary {
            created_at,
            lot_id,
            accepted_state_version,
            fact_index,
            id,
        }) = self.cursor.as_ref()
            && (created_at.timestamp_micros() == 0
                || lot_id.is_nil()
                || *accepted_state_version <= 0
                || *fact_index <= 0
                || id.is_nil())
        {
            return Err("公开竞价日志游标无效");
        }
        Ok(())
    }
}

/// 公开竞价日志的完整降序 keyset 边界。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicBidLogCursor {
    Start,
    Boundary {
        created_at: Timestamp,
        lot_id: Uuid,
        accepted_state_version: i64,
        fact_index: i32,
        id: Uuid,
    },
}

/// 公开竞价日志条目；不包含代理模式、生效中代理的上限、Cookie 或其他私有竞价状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicBidLogEntry {
    pub id: Uuid,
    pub auction_id: Uuid,
    pub lot_id: Uuid,
    pub lot_number: i64,
    pub amount: i64,
    pub equipment_name: String,
    pub equipment_category: String,
    pub bidder_name: String,
    /// 展示来源闭集：论坛普通出价为 `forum`，所有代理事实统一为 `proxy`。
    pub source: Option<String>,
    /// 论坛普通出价对应的真实楼层号；历史无法证明时保持为空。
    pub source_post_number: Option<i32>,
    /// 论坛普通出价的主题 ID；只供 HTTP 边界生成受限的帖子链接。
    pub source_thread_id: Option<String>,
    /// 论坛普通出价的帖子 ID；只供 HTTP 边界生成受限的帖子链接。
    pub source_post_id: Option<String>,
    pub valid: bool,
    pub accepted_state_version: i64,
    pub fact_index: i32,
    pub mechanism: String,
    pub created_at: Timestamp,
    /// 本条出价所在的新建代理命令里被排位击败（`ranked_below`）的代理；只挂在该命令的
    /// 第 1 条事实上。
    pub defeated_proxy: Option<PublicDefeatedProxy>,
}

/// 代理对代理竞争中落败、已耗尽的授权。胜者出价按它的上限计算，所以以代理出价的形式随该
/// 出价公开：不公开就会出现同一人连续抬价、价格无故跳升的假象。快慢模式一视同仁且不公开——
/// 慢速代理（含正在等待反击的）与新代理竞争时同样当场决出。仍生效的代理不在此列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicDefeatedProxy {
    pub bidder_name: String,
    /// 落败时的授权上限。
    pub maximum_amount: i64,
}

/// 公开竞价日志分页结果；cursor 页不计算全量 total。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicBidLogPage {
    /// 拍卖聚合状态；只用于 HTTP 缓存策略，不进入公开 DTO。
    pub auction_status: AuctionStatus,
    pub entries: Vec<PublicBidLogEntry>,
    pub total: Option<i64>,
    pub limit: i64,
    pub offset: i64,
    pub next_cursor: Option<PublicBidLogCursor>,
    pub has_more: bool,
}

/// Public 竞价日志只读端口。
pub trait PublicBidLogReader: Send + Sync {
    fn list_public_bid_log(
        &self,
        request: PublicBidLogListRequest,
    ) -> ApplicationFuture<'_, Option<PublicBidLogPage>>;
}
