//! 退件接管 Take 工作的持久领取端口：只领退件接管（`return_intake`）建立的唯一 Take 工作。
//!
//! 寄售处置领取（[`DispositionWorkStore`](super::DispositionWorkStore)）排除这些工作；两条领取路径
//! 互不重叠，Take 的 POST 许可仍只由退件起写（`ReturnService::start_take`）首次提交时铸造。
//!
//! 保护不变量 4、5：领取只推进持久 fence 与租约并登记 attempt，不起写、不外写；已有成功起写或已消费的
//! 接管不再被领取（之后只由恢复路径按原 attempt 只读核对），内存状态不是工作来源。
//!
//! 写前准备失败（零 POST、未起写）按“结论来自哪里”分三路（[`route_return_take_failure`]）：暂时性
//! 失败带普通退避放回；没有读到可判定页面的失败带长退避放回、永不终局；只有对一张已读出的原信
//! 页面作出的否定结论才转人工核对。退避时刻持久化在投递上，内存等待只用于唤醒。

use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use super::frozen_manifest::{
    ConsignmentNotSent, ConsignmentNotSentReason, DispositionReconcileReason, DispositionWorkClaim,
    disposition_retry_at,
};
use crate::ports::consignment::{ConsignmentFuture, DispositionAction};

/// 长退避的起点：15 分钟。
const UNREADABLE_BACKOFF_BASE_SECONDS: i64 = 15 * 60;
/// 长退避的上限：6 小时（稳态每条卡住的工作每天至多 4 次读取与 4 条 attempt 行）。
const UNREADABLE_BACKOFF_MAXIMUM_SECONDS: i64 = 6 * 60 * 60;

/// 退件 Take 写前准备失败的去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnTakeFailureRoute {
    /// 暂时性失败：普通退避后放回重领。
    Retry,
    /// 没有读到可判定的原信页面：长退避后放回重领，永不终局。
    Backoff,
    /// 对已读出页面的否定结论：转人工核对。
    Reconcile(DispositionReconcileReason),
}

/// 按失败的结论来源决定退件 Take 的去向；全部发生在起写之前，零外部写入。
///
/// 保护不变量 4、6：转人工核对没有重新排队的出口，且未起写的人工核对会被视为“原件 Take 已终止”
/// 而打开灭失办理；所以只有页面读得出来、与冻结清单或动作前提确凿不符时才终局。协议漂移、超大
/// 响应、身份未证明、凭据撤换、请求形状不合法都不能说明“信变了”，只多读几次（可逆方向）。
#[must_use]
pub fn route_return_take_failure(not_sent: &ConsignmentNotSent) -> ReturnTakeFailureRoute {
    // 读不出页面多半是远端形状变了而非瞬时抖动：普通退避会每 5 分钟重读并各留一条 attempt。
    if not_sent.reason == ConsignmentNotSentReason::PageUnreadable {
        ReturnTakeFailureRoute::Backoff
    } else if not_sent.reason.is_retryable() {
        ReturnTakeFailureRoute::Retry
    } else if not_sent.page_verdict {
        ReturnTakeFailureRoute::Reconcile(not_sent.reason.reconcile_reason())
    } else {
        ReturnTakeFailureRoute::Backoff
    }
}

/// 放回重领的持久到期时刻；`route` 为 [`ReturnTakeFailureRoute::Reconcile`] 时没有重领时刻。
///
/// 普通退避沿用寄售处置的曲线（5 秒起倍增、上限 5 分钟）；长退避 15 分钟起倍增、上限 6 小时。
/// 不变量 5：到期时刻由存储持久化，内存定时器只负责唤醒；时刻溢出取最晚可表示时刻，宁可晚领。
#[must_use]
pub fn return_take_retry_at(
    now: Timestamp,
    attempt_count: u32,
    route: ReturnTakeFailureRoute,
) -> Option<Timestamp> {
    match route {
        ReturnTakeFailureRoute::Retry => Some(disposition_retry_at(now, attempt_count)),
        ReturnTakeFailureRoute::Backoff => {
            let exponent = attempt_count.saturating_sub(1).min(5);
            let seconds = UNREADABLE_BACKOFF_BASE_SECONDS
                .saturating_mul(1_i64 << exponent)
                .min(UNREADABLE_BACKOFF_MAXIMUM_SECONDS);
            Some(now.checked_add_signed(Duration::seconds(seconds)).unwrap_or(Timestamp::MAX_UTC))
        }
        ReturnTakeFailureRoute::Reconcile(_) => None,
    }
}

/// 一次退件 Take 领取：接管 ID 与沿用寄售处置形状的工作领取（冻结清单即 RTS 观察清单）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnTakeClaim {
    pub intake_id: Uuid,
    /// 该接管唯一 Take 工作的当前领取。
    pub work: DispositionWorkClaim,
}

impl ReturnTakeClaim {
    /// 校验存储适配器返回的形状：接管非空、动作只能是 Take，工作领取本身合法。
    #[must_use]
    pub fn validate(&self) -> bool {
        !self.intake_id.is_nil()
            && self.work.action == DispositionAction::Take
            && self.work.validate()
    }
}

/// 重读一次领取所需的身份；存储据此核对它仍是当前领取。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReturnTakeLease {
    pub intake_id: Uuid,
    /// 本次 attempt。
    pub attempt_id: Uuid,
    /// 领取时的 fence。
    pub fence: u64,
    /// 领取时的 claim token。
    pub claim_token: Uuid,
}

/// 退件 Take 工作的存储端口；实现方只委托持久事实，不在内存保存领取状态。
pub trait ReturnTakeWorkStore: Send + Sync {
    /// 领取一条到期、尚未起写且接管未消费的退件 Take 工作；没有时返回 `None`。
    ///
    /// 与寄售处置领取同一写法：推进 fence 与租约、绑定当前世界就绪会话登记 attempt；世界未就绪时
    /// 失败关闭（`MailUnavailable`），不推进任何持久状态。
    fn claim_due_return_take(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> ConsignmentFuture<'_, Option<ReturnTakeClaim>>;

    /// 只读重读当前领取（起写前准备用）：租约仍有效且 attempt、fence、token 都是当前值时返回，
    /// 否则返回 `None`，调用方本轮不起写。
    fn load_current_return_take(
        &self,
        lease: ReturnTakeLease,
    ) -> ConsignmentFuture<'_, Option<ReturnTakeClaim>>;

    /// 写前准备失败后把当前领取放回 `prepared` 并持久化重领时刻 `retry_at`。
    ///
    /// 不是当前领取、租约已过，或该工作已有起写事实时返回 `LeaseLost`、不改任何行
    /// （不变量 4：已起写的工作不得回到可执行状态）。
    fn release_return_take(
        &self,
        lease: ReturnTakeLease,
        retry_at: Timestamp,
    ) -> ConsignmentFuture<'_, ()>;

    /// 写前准备得到页面结论后把当前领取转人工核对（`manual_reconcile`），此后不再被领取。
    ///
    /// 不是当前领取或租约已过时返回 `LeaseLost`。
    fn reconcile_return_take(
        &self,
        lease: ReturnTakeLease,
        reason: DispositionReconcileReason,
    ) -> ConsignmentFuture<'_, ()>;
}

#[cfg(test)]
mod tests {
    use auction_time::{Duration, Timestamp};

    use super::{ReturnTakeFailureRoute, return_take_retry_at, route_return_take_failure};
    use crate::services::mail::maintenance::frozen_manifest::{
        ConsignmentNotSent, ConsignmentNotSentReason, DispositionReconcileReason,
    };

    const REASONS: [ConsignmentNotSentReason; 9] = [
        ConsignmentNotSentReason::ManifestChanged,
        ConsignmentNotSentReason::IdentityChanged,
        ConsignmentNotSentReason::ActionUnavailable,
        ConsignmentNotSentReason::DeadlineExpired,
        ConsignmentNotSentReason::PermitMismatch,
        ConsignmentNotSentReason::WriteNotStarted,
        ConsignmentNotSentReason::RequestInvalid,
        ConsignmentNotSentReason::PageUnreadable,
        ConsignmentNotSentReason::TemporaryUnavailable,
    ];

    fn route(reason: ConsignmentNotSentReason, page_verdict: bool) -> ReturnTakeFailureRoute {
        route_return_take_failure(&ConsignmentNotSent {
            reason,
            observed_manifest_digest: None,
            page_verdict,
        })
    }

    /// 全部原因 × 是否页面结论的全表：暂时性原因恒为普通退避，读不出页面恒为长退避；其余只有页面
    /// 结论才转人工核对。
    #[test]
    fn failure_routes_cover_every_reason_and_verdict() {
        use ConsignmentNotSentReason as Reason;
        use DispositionReconcileReason as Reconcile;
        for reason in REASONS {
            let (unread, verdict) = (route(reason, false), route(reason, true));
            let expected_verdict = match reason {
                Reason::TemporaryUnavailable | Reason::DeadlineExpired => {
                    assert_eq!(unread, ReturnTakeFailureRoute::Retry, "{reason:?}");
                    ReturnTakeFailureRoute::Retry
                }
                Reason::PageUnreadable => {
                    assert_eq!(unread, ReturnTakeFailureRoute::Backoff, "{reason:?}");
                    ReturnTakeFailureRoute::Backoff
                }
                Reason::ManifestChanged => {
                    ReturnTakeFailureRoute::Reconcile(Reconcile::ManifestChanged)
                }
                Reason::IdentityChanged => {
                    ReturnTakeFailureRoute::Reconcile(Reconcile::IdentityChanged)
                }
                Reason::ActionUnavailable => {
                    ReturnTakeFailureRoute::Reconcile(Reconcile::ActionUnavailable)
                }
                Reason::WriteNotStarted => {
                    ReturnTakeFailureRoute::Reconcile(Reconcile::WriteNotStarted)
                }
                Reason::PermitMismatch | Reason::RequestInvalid => {
                    ReturnTakeFailureRoute::Reconcile(Reconcile::RequestInvalid)
                }
            };
            assert_eq!(verdict, expected_verdict, "{reason:?}");
            if !reason.is_retryable() {
                assert_eq!(unread, ReturnTakeFailureRoute::Backoff, "{reason:?}");
            }
        }
    }

    /// 两条曲线的起点、倍增与上限；转人工核对没有重领时刻。
    #[test]
    fn retry_curves_start_double_and_cap() {
        let now = Timestamp::UNIX_EPOCH;
        let after = |attempt, route| {
            return_take_retry_at(now, attempt, route).map(|at| (at - now).num_seconds())
        };
        let retry = ReturnTakeFailureRoute::Retry;
        assert_eq!(after(0, retry), Some(5));
        assert_eq!(after(1, retry), Some(5));
        assert_eq!(after(2, retry), Some(10));
        assert_eq!(after(7, retry), Some(300));
        assert_eq!(after(u32::MAX, retry), Some(300));
        let backoff = ReturnTakeFailureRoute::Backoff;
        assert_eq!(after(0, backoff), Some(900));
        assert_eq!(after(1, backoff), Some(900));
        assert_eq!(after(2, backoff), Some(1_800));
        assert_eq!(after(5, backoff), Some(14_400));
        assert_eq!(after(6, backoff), Some(21_600));
        assert_eq!(after(u32::MAX, backoff), Some(21_600));
        let reconcile =
            ReturnTakeFailureRoute::Reconcile(DispositionReconcileReason::ManifestChanged);
        assert_eq!(after(1, reconcile), None);
        // 时刻溢出取最晚可表示时刻，宁可晚领。
        assert_eq!(
            return_take_retry_at(Timestamp::MAX_UTC - Duration::seconds(1), 9, backoff),
            Some(Timestamp::MAX_UTC)
        );
    }
}
