//! 三种真实邮箱列表的有界完整扫描；列表身份与页数一起缓存，缺页不会伪装为完整。

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::{Arc, Mutex as StdMutex};

use auction_time::Timestamp;
use tokio::sync::OnceCell;
use tokio::sync::OwnedSemaphorePermit;

use super::scope::read_unavailable;
use crate::clients::mooglemail::client::MoogleMailClient;
use crate::clients::mooglemail::parser::{MoogleMailSentSummary, MoogleMailSummary};
use crate::clients::mooglemail::{
    MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation, MoogleMailWorld,
};
use crate::safe_diagnostics;

mod incoming;
mod segments;
mod sent;
mod sent_since;

/// 每次持有成员关系读锁的最大页数；段间必须释放，详情 GET 才有机会推进。
const INCOMING_SCAN_SEGMENT_PAGES: usize = 4;

type ListCell<T> = Arc<OnceCell<Arc<T>>>;

/// 计入字节预算的列表摘要行。
pub(super) trait ListRow {
    /// 行内字符串实际持有的堆字节数。
    fn heap_bytes(&self) -> usize;
}

impl ListRow for MoogleMailSummary {
    fn heap_bytes(&self) -> usize {
        self.external_mail_id.capacity()
            + self.sender.capacity()
            + self.subject.capacity()
            + self.received_minute_raw.capacity()
    }
}

impl ListRow for MoogleMailSentSummary {
    fn heap_bytes(&self) -> usize {
        self.external_mail_id.capacity() + self.recipient.capacity() + self.subject.capacity()
    }
}

/// 一批摘要行的字符串载荷字节数。
pub(super) fn payload_bytes<T: ListRow>(rows: &[T]) -> usize {
    rows.iter().map(ListRow::heap_bytes).sum()
}

/// 列表扫描持有的字节预算凭证。
///
/// 以 0 字节起步：0 字节不必申请配额，只有真正计入的字节才占用与合并凭证。
#[derive(Default)]
pub(super) struct ListBytes {
    permit: Option<OwnedSemaphorePermit>,
}

impl ListBytes {
    /// 计入一页实际持有的字节数；0 字节不占配额，也不产生必然失败的申请。
    pub(super) fn reserve(
        &mut self,
        client: &MoogleMailClient,
        bytes: usize,
        world: MoogleMailWorld,
    ) -> Result<(), MoogleMailError> {
        if bytes == 0 {
            return Ok(());
        }
        let permit = client.retain_list_bytes(bytes, world)?;
        self.permit = Some(match self.permit.take() {
            Some(mut held) => {
                held.merge(permit);
                held
            }
            None => permit,
        });
        Ok(())
    }

    /// 计入一页保留下来的行：字符串载荷加结果数组本次新增的容量。
    pub(super) fn reserve_rows<T: ListRow>(
        &mut self,
        client: &MoogleMailClient,
        payload: usize,
        grown: usize,
        world: MoogleMailWorld,
    ) -> Result<(), MoogleMailError> {
        self.reserve(client, payload + grown * size_of::<T>(), world)
    }
}

#[derive(Default)]
pub(super) struct ListCells {
    sent: StdMutex<HashMap<usize, ListCell<MoogleMailSentList>>>,
    incoming: StdMutex<HashMap<(bool, usize, u64), ListCell<MoogleMailIncomingList>>>,
}

pub(crate) struct MoogleMailSentList {
    pub(crate) summaries: Vec<MoogleMailSentSummary>,
    pub(crate) pages_scanned: usize,
    pub(crate) complete: bool,
    _bytes: ListBytes,
}

/// 只枚举比基线边界更新的 Sent 前缀；`bounded` 表示更旧的邮件全部已在基线中。
pub(crate) struct MoogleMailSentPrefix {
    pub(crate) summaries: Vec<MoogleMailSentSummary>,
    pub(crate) bounded: bool,
    /// 当前列表中实际命中的基线 MID 时间；None 表示未找到基线行。
    pub(crate) anchor_sent_at: Option<Timestamp>,
    _bytes: ListBytes,
}

pub(crate) struct MoogleMailIncomingList {
    pub(crate) summaries: Vec<MoogleMailSummary>,
    pub(crate) pages_scanned: usize,
    pub(crate) complete: bool,
    _bytes: ListBytes,
}

/// 从持久水位继续的有界前缀；`anchor_found` 才表示“更新的邮件已全部枚举”。
/// 本结果只用于缩小观察窗口，永远不是收取、已读或发送证明。
pub(crate) struct MoogleMailIncomingPrefix {
    pub(crate) summaries: Vec<MoogleMailSummary>,
    pub(crate) anchor_found: bool,
    pub(crate) newest: Option<auction_application::mail::MailScanWatermark>,
    /// 回退原因；调用方据此记录指标并完整扫描。
    pub(crate) issue: Option<auction_application::mail::MailScanReason>,
    pub(crate) pages_scanned: usize,
    _bytes: ListBytes,
}

impl MoogleMailClient {
    pub(super) fn retain_list_bytes(
        &self,
        bytes: usize,
        world: MoogleMailWorld,
    ) -> Result<OwnedSemaphorePermit, MoogleMailError> {
        let bytes = u32::try_from(bytes).map_err(safe_diagnostics::warn_map_world(
            "mooglemail_read",
            "convert_body_budget",
            world.as_str(),
            || read_unavailable(world),
        ))?;
        Arc::clone(&self.reads.bytes).try_acquire_many_owned(bytes).map_err(
            safe_diagnostics::warn_map_world(
                "mooglemail_read",
                "reserve_body_budget",
                world.as_str(),
                || read_unavailable(world),
            ),
        )
    }
}

pub(super) fn validate_pages(
    maximum_pages: usize,
    world: MoogleMailWorld,
    operation: MoogleMailOperation,
) -> Result<(), MoogleMailError> {
    if !(1..=100).contains(&maximum_pages) {
        return Err(MoogleMailError::terminal(
            operation,
            world,
            MoogleMailErrorCategory::Configuration,
        ));
    }
    Ok(())
}
