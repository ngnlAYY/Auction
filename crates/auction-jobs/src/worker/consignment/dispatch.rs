//! 寄售派发 executor（W-5）：领取寄售义务 → 衔接并领取轮投递 → 起写前只读准备 → 登记尝试 →
//! 持久起写（拿到一次性许可才 POST）→ 经投递传输发送并读 Sent → 追加 Sent 绑定证据。
//!
//! 保护不变量 1、4、5、6：
//! - POST 许可只由 `DispatchService::mark_write_started` 在存储报告“首次提交”后铸造，以值交给传输
//!   执行一次；重放、提交结果未知都拿不到许可，零 POST。本循环不缓存、不重建许可。每个投递至多一条
//!   未作废的起写：新 fence 只有在旧起写已被作废之后才可能再次得到“首次提交”。
//! - 起写之后的结果未知（远端无法证明、Sent 读不到、证据没能落库）一律留在“已起写、无终局证据”的
//!   持久状态转人工核对，绝不再发：投递已进入 `sending`，重启或并发领取者衔接时只得到“已终结”。
//! - 作废只来自传输给出的系统证明（本次许可没有让任何写信页请求越过发出边界）：以同一命令 ID 有界
//!   重试提交作废，换来的只是同一轮、同一投递以新 fence 重新起写的资格；超时、余额或人工推断都不作废，
//!   作废没有结论时仍按未知收口。
//! - 领取之后、起写提交之前的失败按持有的 token 与 fence 释放履约 claim 并写持久退避，让出队首；
//!   起写提交结果未知或已提交之后绝不释放。
//! - 待办、租约、退避与 fence 全部来自数据库；内存只做唤醒与退避。
//!
//! 日志只记种类与错误码，不含收件人、装备、预约码或凭据。

use std::any::Any;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, DispatchService, PostPermit, RecordEvidenceInput,
    VoidBasis, VoidReceipt, WriteStart,
};
use auction_application::delivery::DeliverySendCredentialBinding;
use auction_application::operations::{
    CriticalWriteKind, ExternalWriteActivity, ExternalWriteLifecycle,
};
use auction_application::settlement::SettlementInternalEvidenceSnapshot;
use auction_domain::consignment::dispatch::{
    AttemptKey, DispatchRoundKey, EvidenceCategory, FrozenDispatchIdentity,
};
use auction_observability::WorkerResult;
use auction_time::Timestamp;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use super::{commit_headroom, error_code};
use crate::worker::loop_control::{LoopWait, run_wake_loop};

const IDLE_POLL: Duration = Duration::from_secs(5);

/// 作废提交失败后的重试间隔：连同首次共 5 次调用，合计等待不超过 7.2 秒，远小于关键段的排空截止。
/// 零写证明只在本进程内存里，作废提交不成就再无出口，所以不能一次失败就按未知收口。
const VOID_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// 一项已领取的寄售派发工作：寄售义务的履约 claim 与要派发的轮。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchWork {
    /// 被派发的寄售义务。
    pub obligation_id: Uuid,
    /// 义务领取写在履约行上的 token。
    pub claim_token: Uuid,
    /// 义务领取写在履约行上的 fence。
    pub claim_fencing: i64,
    pub key: DispatchRoundKey,
    /// 轮上冻结的派发身份。
    pub frozen: FrozenDispatchIdentity,
}

/// 履约行衔接到轮投递并领取该投递的结果（与存储 `RoundLease` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchLease {
    /// 取得投递租约：以尝试键与租约 token 登记尝试并提交起写。
    Leased {
        /// 投递与 fence。
        attempt: AttemptKey,
        /// 投递租约 token。
        claim_token: Uuid,
    },
    /// 投递已有未过期的租约（并发领取者）：本轮不动，过租后再试。
    Busy,
    /// 投递已起写或已终结：不再发，结果由证据与人工核对收口。
    Settled,
    /// 履约 claim 失效、轮或投递不符、受益人保留权利：失败关闭。
    Rejected,
}

/// 寄售派发工作的持久来源；实现方只委托存储，不在内存里保存领取状态。
pub trait DispatchWorkSource: Send + Sync {
    /// 领取下一项待派发的寄售义务；没有时返回 `None`。持有者由领取 token 与 fencing 区分。
    fn claim_next(&self, lease: Duration) -> ConsignmentFuture<'_, Option<DispatchWork>>;

    /// 把义务的履约行衔接到轮投递并领取该投递。
    fn lease_round<'a>(&'a self, work: &'a DispatchWork) -> ConsignmentFuture<'a, DispatchLease>;

    /// 起写提交之前失败：按 `work` 持有的 token 与 fence 释放履约 claim，记下原因码。`penalize`
    /// 为真时累加重试次数并按退避序列延后下次领取；为假（停机让出）只释放。返回是否改到了行：
    /// claim 已被他人接管或已过期重领时为 `false`，行不变。
    fn defer<'a>(
        &'a self,
        work: &'a DispatchWork,
        code: &'static str,
        penalize: bool,
    ) -> ConsignmentFuture<'a, bool>;
}

/// 起写前只读准备的结果：发送所用的 active 凭据绑定、现金腿的同会话资金证据与只能交回同一传输的不透明句柄。
pub struct PreparedDispatch {
    /// 起写事务锁验并冻结的凭据绑定。
    pub credential: DeliverySendCredentialBinding,
    /// 现金腿（冻结 Credits 大于零）在发信会话里取得的新鲜资金证据，起写事务按通用现金门核对；
    /// 非现金腿为 `None`。现金腿缺证据时存储失败关闭，不发许可。
    pub cash_evidence: Option<SettlementInternalEvidenceSnapshot>,
    /// 传输自己的发送句柄；执行时由同一传输取回。
    pub handle: Box<dyn Any + Send>,
}

/// Sent 箱里读到的本次写入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentObservation {
    /// 唯一 Sent MID。
    pub sent_mid: String,
    /// 观察时刻。
    pub observed_at: Timestamp,
    /// 产出该观察的验证器版本。
    pub validator_version: String,
    pub evidence_digest: [u8; 32],
}

/// 持许可执行一次 POST 并读 Sent 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchExecution {
    /// Sent 箱证明了本次写入。
    Proven(SentObservation),
    /// 传输证明本次许可没有让任何写信页请求越过发出边界：可作废这次起写；`code` 是固定原因码。
    NotWritten {
        /// 零写的原因码（小写蛇形固定词）。
        code: &'static str,
    },
    /// 写入已开始但结果无法证明（超时、断连、Sent 读不到）：转人工核对，不重发。
    Unknown,
}

/// 寄售派发的外写传输；与通用投递共用同一 MoogleMail 发信入口与凭据独占锁。
pub trait DispatchTransport: Send + Sync {
    /// 起写前的只读准备（凭据、compose 空闲、现金腿的同会话资金证据等），不写远端；`None` 表示当前
    /// 不可发，本轮不起写、不登记尝试。`claim_token` 是投递租约 token，资金证据绑定它与尝试键。
    fn prepare<'a>(
        &'a self,
        work: &'a DispatchWork,
        attempt: AttemptKey,
        claim_token: Uuid,
    ) -> ConsignmentFuture<'a, Option<PreparedDispatch>>;

    /// 以一次性许可执行唯一一次 POST 并读 Sent；许可以值移入。只有能证明没有任何写信页请求发出时
    /// 才返回 `NotWritten`，其余结果不明一律 `Unknown`。
    fn execute(
        &self,
        prepared: PreparedDispatch,
        permit: PostPermit,
    ) -> ConsignmentFuture<'_, DispatchExecution>;
}

/// 单轮结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchRound {
    /// 没有待派发的义务。
    Idle,
    /// 投递正被别人持有或传输暂不可发：稍后再试。
    Deferred,
    /// 已起写、已终结或被拒：本 executor 不再对它外写。
    Closed,
    /// 本轮唯一一次 POST 已由 Sent 证明并落库。
    Sent,
    /// 本次起写已凭零写证明作废：投递回到待领取，按持久退避以新 fence 重试同一封信。
    Voided,
    /// 本轮 POST 结果未知：留在已起写状态转人工核对。
    Unknown,
}

/// 起写已首次提交、可以执行唯一一次 POST 的上下文。
struct Started {
    attempt: AttemptKey,
    claim_token: Uuid,
    prepared: PreparedDispatch,
    permit: PostPermit,
    activity: ExternalWriteActivity,
}

/// 作废提交的结论。
enum VoidOutcome {
    /// 作废已提交（含同命令重放得到原结果）。
    Voided,
    /// 存储确定拒绝（现金腿、租约 token 不符等）：按未知收口。
    Refused,
    /// 有界重试内始终没有结论：按未知收口，且不得释放关键外写守卫的“已完成”。
    Unconfirmed,
}

/// 派发 executor 的运行参数。
pub struct ConsignmentDispatchRuntime {
    pub work: Arc<dyn DispatchWorkSource>,
    /// 派发写用例（许可的唯一铸造点）。
    pub service: Arc<DispatchService>,
    pub transport: Arc<dyn DispatchTransport>,
    /// 每次领取义务的持久租约时长。
    pub lease_duration: Duration,
    /// 外部访问暂停快照；暂停时不领取、不外写。
    pub paused: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ConsignmentDispatchRuntime {
    /// 处理一项工作（无关键外写守卫版本，供独立测试调用）。
    pub async fn run_once(&self) -> Result<DispatchRound, ConsignmentError> {
        self.run_once_with_lifecycle(&ExternalWriteLifecycle::default()).await
    }

    /// 处理一项工作：从租约时长减去安全提交余量派生截止，并在起写围栏前接入
    /// `ExternalWriteLifecycle::enter_critical()`。只有本次起写首次提交时才 POST，且只 POST 一次。
    pub async fn run_once_with_lifecycle(
        &self,
        lifecycle: &ExternalWriteLifecycle,
    ) -> Result<DispatchRound, ConsignmentError> {
        let Some(work) = self.work.claim_next(self.lease_duration).await? else {
            return Ok(DispatchRound::Idle);
        };
        let budget = self.lease_duration.saturating_sub(commit_headroom(self.lease_duration));
        let deadline = Instant::now() + budget;
        let Started { attempt, claim_token, prepared, permit, activity } =
            match self.start_write(&work, deadline, lifecycle).await? {
                ControlFlow::Continue(started) => started,
                ControlFlow::Break(round) => return Ok(round),
            };
        // 自此起写已提交：任何出口都不得释放履约 claim 或写退避（不变量 4）。
        let executed =
            match tokio::time::timeout_at(deadline, self.transport.execute(prepared, permit)).await
            {
                Ok(result) => result?,
                Err(elapsed) => {
                    // 许可已提交：超时按未知处理，绝不重发（不变量 4）。Future 已被放弃，不采信任何分类。
                    tracing::warn!(
                        code = "dispatch_execute_timeout",
                        error = %elapsed,
                        "寄售派发发送达到租约截止，结果未知"
                    );
                    DispatchExecution::Unknown
                }
            };
        let round = match executed {
            DispatchExecution::Proven(sent) => {
                self.service
                    .record_evidence(RecordEvidenceInput {
                        attempt,
                        category: EvidenceCategory::SentBinding,
                        remote_observation_id: sent.sent_mid,
                        observed_at: sent.observed_at,
                        validator_version: sent.validator_version,
                        evidence_digest: sent.evidence_digest,
                    })
                    .await
                    .inspect_err(|error| {
                        // 已证发出却没能落库：投递已在 sending，不会再发；观察只在本进程内存里，
                        // 由人工核对按 Sent 箱补证。
                        tracing::warn!(code = error_code(*error), "寄售派发已证发出但证据未落库");
                    })?;
                DispatchRound::Sent
            }
            DispatchExecution::NotWritten { code } => {
                match self.void_with_retry(&work, attempt, claim_token, code).await {
                    VoidOutcome::Voided => DispatchRound::Voided,
                    VoidOutcome::Refused => DispatchRound::Unknown,
                    // 作废没有结论：与“未收口”的丢弃语义一致，不报告关键外写已完成。
                    VoidOutcome::Unconfirmed => return Ok(DispatchRound::Unknown),
                }
            }
            DispatchExecution::Unknown => {
                tracing::warn!(code = "dispatch_write_unknown", "寄售派发结果未知，转人工核对");
                DispatchRound::Unknown
            }
        };
        activity.complete();
        Ok(round)
    }

    /// 领取成功之后、起写提交之前的全部步骤：衔接、只读准备、登记尝试、关键外写登记与持久起写。
    ///
    /// 不变量 4、5：这一段的每个失败出口都先按持有的 token 与 fence 释放履约 claim 并写持久退避
    /// （停机让出只释放），失败项不再回到队首挡住后面的义务。唯一的例外是起写提交结果未知——若其实
    /// 已提交，投递已在 `sending`，不能当作未起写处理。存储不可用类错误释放之后仍原样上抛。
    async fn start_write(
        &self,
        work: &DispatchWork,
        deadline: Instant,
        lifecycle: &ExternalWriteLifecycle,
    ) -> Result<ControlFlow<DispatchRound, Started>, ConsignmentError> {
        let (attempt, claim_token) = match self.work.lease_round(work).await {
            Ok(DispatchLease::Leased { attempt, claim_token }) => (attempt, claim_token),
            // 别人持有或投递已不可领：履约 claim 留给租约过期，不计失败。
            Ok(DispatchLease::Busy) => return Ok(ControlFlow::Break(DispatchRound::Deferred)),
            Ok(DispatchLease::Settled) => return Ok(ControlFlow::Break(DispatchRound::Closed)),
            Ok(DispatchLease::Rejected) => {
                tracing::warn!(code = "dispatch_lease_rejected", "寄售派发衔接被拒，失败关闭");
                self.defer(work, "dispatch_lease_rejected", true).await;
                return Ok(ControlFlow::Break(DispatchRound::Closed));
            }
            Err(error) => return self.fail_before_write(work, error).await,
        };
        let prepared = match tokio::time::timeout_at(
            deadline,
            self.transport.prepare(work, attempt, claim_token),
        )
        .await
        {
            Ok(Ok(Some(prepared))) => Some(prepared),
            // 尚未起写：不产生任何外写。
            Ok(Ok(None)) => None,
            Ok(Err(error)) => return self.fail_before_write(work, error).await,
            Err(elapsed) => {
                tracing::warn!(
                    code = "dispatch_prepare_timeout",
                    error = %elapsed,
                    "寄售派发写前准备达到租约预算上限，延后重试"
                );
                None
            }
        };
        let Some(prepared) = prepared.filter(|_| Instant::now() < deadline) else {
            self.defer(work, "dispatch_not_ready", true).await;
            return Ok(ControlFlow::Break(DispatchRound::Deferred));
        };
        if let Err(error) =
            self.service.start_attempt(work.key, attempt, claim_token, work.frozen.clone()).await
        {
            return self.fail_before_write(work, error).await;
        }
        let credential = Some(prepared.credential.clone());
        // 起写围栏前登记关键外写守卫：停机先赢时不进入 sending 围栏，零外写让出。
        let activity = lifecycle.activity(CriticalWriteKind::DeliverySend);
        if !activity.enter_critical() {
            // 停机不是这项义务的失败：只释放，不计重试、不延后。
            self.defer(work, "dispatch_shutdown", false).await;
            return Ok(ControlFlow::Break(DispatchRound::Deferred));
        }
        // 现金腿把同会话资金证据借给起写事务核对；证据只决定首次提交，不进摘要（不变量 4、6）。
        let started = match &prepared.cash_evidence {
            Some(evidence) => {
                self.service
                    .mark_cash_write_started(attempt, claim_token, credential, evidence)
                    .await
            }
            None => self.service.mark_write_started(attempt, claim_token, credential).await,
        };
        match started {
            Ok(WriteStart::FirstCommitted { permit, .. }) => Ok(ControlFlow::Continue(Started {
                attempt,
                claim_token,
                prepared,
                permit,
                activity,
            })),
            Ok(WriteStart::AlreadyCommitted(_)) => {
                activity.complete();
                Ok(ControlFlow::Break(DispatchRound::Closed))
            }
            // 提交结果未知：可能已进入 sending，绝不释放、不退避（不变量 4）。
            Err(ConsignmentError::OutcomeUnknown) => Err(ConsignmentError::OutcomeUnknown),
            // 其余错误可以放心释放：该更新只动履约 claim，即使起写其实已提交，`sending` 的投递也不可再领。
            Err(error) => self.fail_before_write(work, error).await,
        }
    }

    /// 起写提交前的失败出口：先释放并退避，再按错误种类收口。存储不可用与结果未知原样上抛（循环照旧
    /// 全局退避，真实存储错误不被吞掉）；确定拒绝只延后这一项，不占用全局退避。
    async fn fail_before_write<T>(
        &self,
        work: &DispatchWork,
        error: ConsignmentError,
    ) -> Result<ControlFlow<DispatchRound, T>, ConsignmentError> {
        self.defer(work, error_code(error), true).await;
        match error {
            ConsignmentError::Unavailable | ConsignmentError::OutcomeUnknown => Err(error),
            _ => {
                tracing::warn!(code = error_code(error), "寄售派发起写前被拒，延后重试");
                Ok(ControlFlow::Break(DispatchRound::Deferred))
            }
        }
    }

    /// 释放履约 claim 并写退避；自身失败只记日志，由租约过期兜底（不变量 5：不在内存里补记）。
    async fn defer(&self, work: &DispatchWork, code: &'static str, penalize: bool) {
        match self.work.defer(work, code, penalize).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    code = "dispatch_defer_stale",
                    "寄售派发履约 claim 已不归本次领取，未写退避"
                );
            }
            Err(error) => {
                tracing::warn!(
                    code = "dispatch_defer_failed",
                    error_code = error_code(error),
                    "寄售派发失败退避未落库，由租约过期兜底"
                );
            }
        }
    }

    /// 以同一命令 ID、同一请求有界重试提交作废（不变量 1：上一次其实已提交而回包丢失时，重放得到原结果）。
    ///
    /// 重试不受租约截止约束：投递在 `sending` 时别人拿不到新租约，作废只核对租约 token。存储不可用与
    /// 结果未知继续重试；确定拒绝立即停止并按未知收口（不变量 4、6：没有作废事实就绝不重发）。
    async fn void_with_retry(
        &self,
        work: &DispatchWork,
        attempt: AttemptKey,
        claim_token: Uuid,
        code: &'static str,
    ) -> VoidOutcome {
        for round in 0..=VOID_RETRY_DELAYS.len() {
            if let Some(delay) = round.checked_sub(1).and_then(|index| VOID_RETRY_DELAYS.get(index))
            {
                tokio::time::sleep(*delay).await;
            }
            match self
                .service
                .void_attempt(attempt, VoidBasis::ExecutorNoWrite, code, Some(claim_token))
                .await
            {
                Ok(VoidReceipt::Voided { escalated, replayed, .. }) => {
                    tracing::warn!(
                        code = "dispatch_attempt_voided",
                        basis_code = code,
                        escalated,
                        replayed,
                        "寄售派发本次起写未写信，已作废"
                    );
                    return VoidOutcome::Voided;
                }
                Err(ConsignmentError::Unavailable | ConsignmentError::OutcomeUnknown) => {}
                Err(error) => {
                    // 现金腿（冻结 Credits 大于零）不作废：只有 Sent 得证一个出口。
                    let refused = if work.frozen.credits > 0 {
                        "dispatch_void_cash_leg"
                    } else {
                        error_code(error)
                    };
                    tracing::warn!(
                        code = refused,
                        basis_code = code,
                        "寄售派发零写作废被拒，按结果未知转人工核对"
                    );
                    return VoidOutcome::Refused;
                }
            }
        }
        tracing::error!(
            code = "dispatch_void_unconfirmed",
            basis_code = code,
            "寄售派发零写作废在有界重试内未能确认，按结果未知转人工核对"
        );
        VoidOutcome::Unconfirmed
    }
}

/// 运行派发 executor，直到 drain 或 owner 离开，并在每次外写期间持关键排空守卫。
pub async fn run_with_lifecycle(
    runtime: Arc<ConsignmentDispatchRuntime>,
    drain: watch::Receiver<bool>,
    lifecycle: ExternalWriteLifecycle,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_wake_loop(drain, IDLE_POLL, Some(runtime.paused.as_ref()), &observe, || async {
        let outcome = match runtime.run_once_with_lifecycle(&lifecycle).await {
            Ok(DispatchRound::Sent | DispatchRound::Voided | DispatchRound::Unknown) => {
                (WorkerResult::Success, LoopWait::Immediate)
            }
            // 被持有、已终结或被拒的项仍会被来源返回：按空闲等待，避免以查询速率空转。
            Ok(DispatchRound::Idle | DispatchRound::Deferred | DispatchRound::Closed) => {
                (WorkerResult::Success, LoopWait::Idle)
            }
            Err(error) => {
                tracing::warn!(code = error_code(error), "寄售派发一轮未确认完成");
                (WorkerResult::Error, LoopWait::Backoff)
            }
        };
        ControlFlow::Continue(outcome)
    })
    .await;
}
