//! 三种真实邮箱列表的有界完整扫描；列表身份与页数一起缓存，缺页不会伪装为完整。

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use auction_application::core::diagnostics::{DiagnosticContext, diagnostic_world};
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

/// 每次持有成员关系读锁的最大页数；段间必须释放，详情 GET 才有机会推进。
const INCOMING_SCAN_SEGMENT_PAGES: usize = 4;

type ListCell<T> = Arc<OnceCell<Arc<T>>>;

/// 列表扫描持有的字节预算凭证。
///
/// 以 0 字节起步：Tokio 信号量把 `try_acquire_many_owned(0)` 判为 `InvalidPermits`，
/// 空或零字节页不能直接申请配额；只有真正计入的字节才占用与合并凭证。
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
        let bytes = u32::try_from(bytes).map_err(|diagnostic_cause| {
            safe_diagnostics::warn(
                "mooglemail_read",
                "convert_body_budget",
                safe_diagnostics::project(&diagnostic_cause),
                DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() },
            );
            read_unavailable(world)
        })?;
        Arc::clone(&self.reads.bytes).try_acquire_many_owned(bytes).map_err(|diagnostic_cause| {
            safe_diagnostics::warn(
                "mooglemail_read",
                "reserve_body_budget",
                safe_diagnostics::project(&diagnostic_cause),
                DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() },
            );
            read_unavailable(world)
        })
    }
}

pub(super) fn validate_pages(
    maximum_pages: usize,
    world: MoogleMailWorld,
    operation: MoogleMailOperation,
) -> Result<(), MoogleMailError> {
    if !(1..=100).contains(&maximum_pages) {
        return Err(MoogleMailError::new(
            operation,
            world,
            MoogleMailErrorCategory::Configuration,
            false,
        ));
    }
    Ok(())
}
