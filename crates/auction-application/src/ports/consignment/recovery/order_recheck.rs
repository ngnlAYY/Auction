//! 订单复核工作的 Worker 端口：领取一条未完成的复核工作并列出待核对项，按租约写完成结果。
//!
//! 复核只针对该订单“已起写、无终局证据”的派发尝试（起写无 Sent 绑定）与已起写未证的 Take（起写无结论性
//! 证明），按原 attempt 重读 MoogleMail 核对；查到时经既有证据写口补记（派发 `record_evidence` 的 Sent 绑定、
//! Take 的证明与消费），本端口既不写证据，也不产生任何起写或外写许可（不变量 4）。工作、租约 / fence、
//! 领取快照、完成时刻与结果都持久（不变量 5）。
//!
//! 自动只读补证的候选读口（`unbound_dispatch_attempts`）同样只读：它列出“停在 `sending`、租约已过、
//! 未作废、没有 Sent 绑定”的当前尝试，供复核循环空闲时按原 attempt 再查一次 Sent。

use auction_domain::World;
use auction_domain::consignment::OriginalMailKey;
use auction_domain::consignment::returns::ReturnLeg;
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::consignment::errors::ConsignmentFuture;
use crate::ports::delivery::{DeliverySendCredentialBinding, DeliverySendExpectation};

auction_domain::closed_enum! {
    [all, parse = parse]
    /// 复核结果闭集；与 000137 ⑳ 的结果 CHECK 逐项对应。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum OrderRecheckOutcome {
        /// 领取快照里的每一项此刻都已有终局证据。
        Bound => "bound",
        /// 快照里至少一项仍无终局证据；不重发，留待人工处置。
        StillUnknown => "still_unknown",
        /// 领取时没有待核对项。
        NothingToCheck => "nothing_to_check",
    }
}

/// 一次领取的身份：完成时按它核对当前租约。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderRecheckLease {
    /// 复核工作 ID（Admin `recheck` 回执里的 work ID）。
    pub work_id: Uuid,
    /// 本次领取的 token。
    pub claim_token: Uuid,
    /// 本次领取的 fence。
    pub fence: u64,
}

/// 已起写、无 Sent 绑定的派发尝试：按原 attempt 核对所需的冻结事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecheckDispatchAttempt {
    pub attempt_id: Uuid,
    pub round_id: Uuid,
    pub obligation_id: Uuid,
    pub round: u32,
    /// 派发腿持久码（`original`、`carrier`、`cash_payout`、`cash_refund`）。
    pub leg: String,
    pub delivery_id: Uuid,
    /// 起写时的 fence。
    pub fence: u64,
    pub bot_uid: String,
    pub world: World,
    /// 起写时冻结的 Send 身份（收件人、主题、正文摘要、金额、装备与凭据绑定）。
    pub expectation: DeliverySendExpectation,
    /// Sent 核对基线：起写事务冻结的 `sending_at`，Sent 列表只在它之后查找。
    pub sending_at: Timestamp,
    pub started_at: Timestamp,
}

/// 已起写、无结论性证明的 Take：按原 attempt 核对所需的事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecheckReturnTake {
    pub intake_id: Uuid,
    /// 接管的首次决定 ID。
    pub decision_id: Uuid,
    pub leg: ReturnLeg,
    /// 被接管的原信键 K（RTS 来信）。
    pub mail_key: OriginalMailKey,
    pub work_id: Uuid,
    pub delivery_id: Uuid,
    /// 原起写 attempt。
    pub attempt_id: Uuid,
    pub fence: u64,
    /// 原 attempt 的凭据绑定。
    pub credential: DeliverySendCredentialBinding,
    /// 原 attempt 的证据会话。
    pub session_id: Uuid,
    /// 原 attempt 的预期摘要。
    pub expected_digest: [u8; 32],
    /// Take 工作冻结的清单摘要。
    pub manifest_digest: [u8; 32],
    pub started_at: Timestamp,
}

/// 一次领取：订单、租约与领取时冻结的待核对项快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderRecheckClaim {
    pub lease: OrderRecheckLease,
    pub contract_id: Uuid,
    /// 排队时的合同版本。
    pub contract_version: u64,
    /// 租约到期时刻（数据库时钟）。
    pub lease_until: Timestamp,
    /// 已起写、无 Sent 绑定的派发尝试。
    pub dispatch_attempts: Vec<RecheckDispatchAttempt>,
    /// 已起写、无结论性证明的 Take。
    pub return_takes: Vec<RecheckReturnTake>,
}

/// 订单复核工作的持久领取与完成。
pub trait OrderRecheckWorkStore: Send + Sync {
    /// 以 `SKIP LOCKED` 领取一条未完成、租约空闲或已过期的复核工作，换新 token 并把 fence 加一，同事务冻结
    /// 待核对项快照；没有可领工作时返回 `None`。不改任何订单、投递或证据事实。
    fn claim_due_order_recheck(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> ConsignmentFuture<'_, Option<OrderRecheckClaim>>;

    /// 按租约写完成结果并返回它：结果由存储按领取快照与此刻的证据推导，不接受调用方声明。同一租约重复
    /// 完成返回原结果；旧 token、旧 fence 或过租为 `LeaseLost`。
    fn complete_order_recheck(
        &self,
        lease: OrderRecheckLease,
    ) -> ConsignmentFuture<'_, OrderRecheckOutcome>;

    /// 自动只读补证的候选：投递停在 `sending`、围栏就是该尝试、投递租约已过，且该尝试既无 Sent 绑定
    /// 也未作废；按 `(started_at, attempt_id)` 升序取游标 `after` 之后的至多 `limit` 条。早于作废表
    /// 迁移登记时刻起写的存量尝试不列入（它们只经人工触发的订单复核处理）。只读，不改任何事实。
    ///
    /// 默认实现返回空集：没有覆盖本方法的存储不补证（不变量 6：失败关闭）。
    fn unbound_dispatch_attempts(
        &self,
        _after: Option<(Timestamp, Uuid)>,
        _limit: u32,
    ) -> ConsignmentFuture<'_, Vec<RecheckDispatchAttempt>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// 被存量闸门挡在自动补证之外的尝试条数（停在 `sending`、无 Sent 绑定、早于闸门起写），只用于
    /// 启动时的运维日志。默认实现返回 0。
    fn legacy_unbound_dispatch_count(&self) -> ConsignmentFuture<'_, u64> {
        Box::pin(async { Ok(0) })
    }
}
