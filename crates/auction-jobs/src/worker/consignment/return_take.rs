//! 退件 Take executor（W-6）：领取接管的唯一 Take 工作 → 起写前只读准备（会话绑定与写前清单）→
//! `start_take`（拿到一次性许可才 POST）→ 读精确 Take 证明 → `consume`。
//!
//! 保护不变量 4、5、6：
//! - POST 许可只由 `ReturnService::start_take` 在存储报告“首次提交”后铸造，以值交给传输执行一次；
//!   重放、新 fence、提交结果未知都拿不到许可，零 POST。
//! - 起写之后结果未知、证明未获证（验证器未签收或证据不足，消费事务保留核对）都不再 Take：
//!   同一工作已有成功起写，之后只能得到“已提交”。
//! - 本循环不比对主题，只认工作、投递、尝试、fence 与写前冻结清单摘要；主题由传输的写前重读按
//!   观察持久的主题摘要精确比对。证明是否就是这封原件由消费事务在锁内按持久事实判定。
//! - Take 已证明而消费遇到暂时性失败时，凭同一份内存证明有界重试消费：消费命令由输入确定性派生，
//!   原样重放幂等，重试只重投本地写、不再 Take。重试用尽后证明随本轮丢弃，已起写的工作不再被
//!   领取，只留告警供按原 attempt 人工核对；现金腿阻断只随消费解除，没有旁路。
//! - 写前准备失败（未起写、零 POST）不再整轮让出等租约过期：去向由应用层
//!   `route_return_take_failure` 按结论来源决定，经工作来源落库——暂时性失败与读不出页面的失败带
//!   持久化的重领时刻放回，对已读出页面的否定结论转人工核对。下一次领取时刻以持久化的重领时刻
//!   为准，本循环的内存等待只用于唤醒（不变量 5）。
//!
//! 日志只记错误码与工作、投递、尝试的内部标识，不含身份、装备或凭据。

use std::any::Any;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, ConsumeReceipt, ConsumeReturnInput,
    DepositBusinessRejection, PostPermit, ReturnService, StartTakeInput, WriteStart,
};
use auction_application::mail::{
    ConsignmentNotSent, ConsignmentNotSentReason, ReturnTakeFailureRoute, route_return_take_failure,
};
use auction_application::operations::{CriticalWriteKind, ExternalWriteLifecycle};
use auction_observability::WorkerResult;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use super::{commit_headroom, error_code};
use crate::worker::loop_control::{LoopWait, run_wake_loop};

const IDLE_POLL: Duration = Duration::from_secs(5);
/// 消费遇到暂时性失败时的总尝试次数（含首次）与首次重试前的等待；等待逐次翻倍。
const CONSUME_ATTEMPTS: u32 = 3;
const CONSUME_RETRY_INITIAL: Duration = Duration::from_secs(1);

/// 一项已领取的 Take 工作：接管、工作、投递与本次尝试的领取身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimedTake {
    pub intake_id: Uuid,
    /// 唯一 Take 工作。
    pub work_id: Uuid,
    /// 该工作的 Take 投递。
    pub delivery_id: Uuid,
    /// 本次 attempt。
    pub attempt_id: Uuid,
    /// 当前 fence。
    pub fence: u64,
    /// 当前 claim token。
    pub claim_token: Uuid,
}

/// Take 工作的持久来源；实现方只委托存储，不在内存里保存领取状态。
pub trait ReturnTakeWorkSource: Send + Sync {
    /// 领取下一项待执行的 Take 工作；没有时返回 `None`。
    fn claim_next<'a>(
        &'a self,
        worker_id: &'a str,
        lease: Duration,
    ) -> ConsignmentFuture<'a, Option<ClaimedTake>>;

    /// 把写前准备失败的领取按 `route` 落库：放回并持久化重领时刻，或转人工核对。
    ///
    /// 返回落库时该领取的尝试次数（只用于日志）。已不是当前领取、租约已过或已有起写事实时返回
    /// `LeaseLost`、不改任何行（不变量 4）。
    fn settle_unprepared<'a>(
        &'a self,
        take: &'a ClaimedTake,
        route: ReturnTakeFailureRoute,
    ) -> ConsignmentFuture<'a, u32>;
}

/// 起写前只读准备的三态结果。
pub enum TakePreparation {
    /// 可以起写。
    Ready(PreparedTake),
    /// 本轮让出、不写库：领取已不是当前值，或本地预算在任何读取之前就已用尽。
    Deferred,
    /// 写前失败（零 POST）；去向由应用层按结论来源决定。
    NotSent(ConsignmentNotSent),
}

/// 起写前只读准备成功的结果。
pub struct PreparedTake {
    /// 证据会话绑定摘要。
    pub session_binding_digest: [u8; 32],
    /// 写前读到的冻结清单摘要。
    pub expected_manifest_digest: [u8; 32],
    /// 传输自己的执行句柄；执行时由同一传输取回。
    pub handle: Box<dyn Any + Send>,
}

/// 精确 Take 证明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeProof {
    pub observation_id: Uuid,
    /// 验证器版本。
    pub validator_version: String,
    pub proof_digest: [u8; 32],
}

/// 持许可执行一次 Take 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeExecution {
    /// 读到精确 Take 证明。
    Proven(TakeProof),
    /// Take 已发出但结果无法证明：转人工核对，不重做。
    Unknown,
}

/// 退件 Take 的外写传输；与处置执行共用同一 MoogleMail 会话与凭据独占锁。
pub trait ReturnTakeTransport: Send + Sync {
    /// 起写前的只读准备；只有 [`TakePreparation::Ready`] 才起写。
    fn prepare<'a>(&'a self, take: &'a ClaimedTake) -> ConsignmentFuture<'a, TakePreparation>;

    /// 在指定外部截止前完成只读准备，确保外层读取与清单重读受租约预算约束；默认委托 [`ReturnTakeTransport::prepare`]。
    fn prepare_until<'a>(
        &'a self,
        take: &'a ClaimedTake,
        _deadline: std::time::Instant,
    ) -> ConsignmentFuture<'a, TakePreparation> {
        self.prepare(take)
    }

    /// 以一次性许可执行唯一一次 Take 并读证明；许可以值移入，结果不明一律 `Unknown`。
    fn execute(
        &self,
        prepared: PreparedTake,
        permit: PostPermit,
    ) -> ConsignmentFuture<'_, TakeExecution>;
}

/// 单轮结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeRound {
    /// 没有待执行的 Take。
    Idle,
    /// 本轮让出：未起写、未写库，租约到期后重领。
    Deferred,
    /// 写前暂时性失败：已带普通退避放回，未起写。
    Retried,
    /// 写前没有读到可判定的原信页面：已带长退避放回，未起写、不终局。
    BackedOff,
    /// 写前对已读出页面得到否定结论：已转人工核对，未起写。
    Reconciled,
    /// 已有成功起写：本 executor 不再 Take。
    Closed,
    /// Take 已证明并消费。
    Consumed,
    /// 证明未获证，消费事务保留核对。
    Unproven,
    /// Take 结果未知，转人工核对。
    Unknown,
}

/// Take executor 的运行参数。
pub struct ReturnTakeRuntime {
    pub work: Arc<dyn ReturnTakeWorkSource>,
    /// 退件接管用例（许可的唯一铸造点）。
    pub service: Arc<ReturnService>,
    pub transport: Arc<dyn ReturnTakeTransport>,
    /// 当前 Worker 实例名。
    pub worker_id: String,
    /// 每次领取的持久租约时长。
    pub lease_duration: Duration,
    /// 外部访问暂停快照；暂停时不领取、不外写。
    pub paused: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ReturnTakeRuntime {
    /// 处理一项 Take 工作（无关键外写守卫版本，供独立测试调用）。
    pub async fn run_once(&self) -> Result<TakeRound, ConsignmentError> {
        self.run_once_with_lifecycle(&ExternalWriteLifecycle::default()).await
    }

    /// 处理一项 Take 工作：从租约时长减去安全提交余量派生截止，并在 `start_take` 围栏前接入
    /// `ExternalWriteLifecycle::enter_critical()`。只有本次起写首次提交时才 Take，且只 Take 一次。
    pub async fn run_once_with_lifecycle(
        &self,
        lifecycle: &ExternalWriteLifecycle,
    ) -> Result<TakeRound, ConsignmentError> {
        let Some(take) = self.work.claim_next(&self.worker_id, self.lease_duration).await? else {
            return Ok(TakeRound::Idle);
        };
        let budget = self.lease_duration.saturating_sub(commit_headroom(self.lease_duration));
        let deadline = Instant::now() + budget;
        let prepared = match tokio::time::timeout_at(
            deadline,
            self.transport.prepare_until(&take, deadline.into_std()),
        )
        .await
        {
            Ok(Ok(TakePreparation::Ready(prepared))) => prepared,
            Ok(Ok(TakePreparation::Deferred)) => return Ok(TakeRound::Deferred),
            Ok(Ok(TakePreparation::NotSent(not_sent))) => {
                return self.settle_unprepared(&take, &not_sent).await;
            }
            Ok(Err(error)) => return Err(error),
            Err(elapsed) => {
                tracing::warn!(
                    code = "take_prepare_timeout",
                    error = %elapsed,
                    "退件 Take 写前准备达到租约预算上限，延后重试"
                );
                // 截止已过而未起写：按暂时性失败带普通退避放回（提交余量内租约仍有效）。
                let expired = ConsignmentNotSent {
                    reason: ConsignmentNotSentReason::DeadlineExpired,
                    observed_manifest_digest: None,
                    page_verdict: false,
                };
                return self.settle_unprepared(&take, &expired).await;
            }
        };
        if Instant::now() >= deadline {
            return Ok(TakeRound::Deferred);
        }
        // 起写围栏前登记关键外写守卫：停机先赢时不发起 `start_take`，零 Take 让出。
        let activity = lifecycle.activity(CriticalWriteKind::DeliveryTake);
        if !activity.enter_critical() {
            return Ok(TakeRound::Deferred);
        }
        let started = self
            .service
            .start_take(StartTakeInput {
                intake_id: take.intake_id,
                work_id: take.work_id,
                delivery_id: take.delivery_id,
                attempt_id: take.attempt_id,
                fence: take.fence,
                claim_token: take.claim_token,
                session_binding_digest: prepared.session_binding_digest,
                expected_manifest_digest: prepared.expected_manifest_digest,
            })
            .await?;
        let permit = match started {
            WriteStart::FirstCommitted { permit, .. } => permit,
            WriteStart::AlreadyCommitted(_) => {
                activity.complete();
                return Ok(TakeRound::Closed);
            }
        };
        let execution =
            match tokio::time::timeout_at(deadline, self.transport.execute(prepared, permit)).await
            {
                Ok(result) => result?,
                Err(elapsed) => {
                    tracing::warn!(
                        code = "take_execute_timeout",
                        error = %elapsed,
                        "退件 Take 执行达到租约截止，结果未知"
                    );
                    TakeExecution::Unknown
                }
            };
        let proof = match execution {
            TakeExecution::Proven(proof) => proof,
            TakeExecution::Unknown => {
                tracing::warn!(code = "take_write_unknown", "退件 Take 结果未知，转人工核对");
                activity.complete();
                return Ok(TakeRound::Unknown);
            }
        };
        let consumed = self
            .consume_with_retry(ConsumeReturnInput {
                intake_id: take.intake_id,
                original_attempt_id: take.attempt_id,
                fence: take.fence,
                observation_id: proof.observation_id,
                validator_version: proof.validator_version,
                proof_digest: proof.proof_digest,
            })
            .await;
        match consumed {
            Ok(_) => {
                activity.complete();
                Ok(TakeRound::Consumed)
            }
            Err(ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven)) => {
                tracing::warn!(code = "evidence_unproven", "退件 Take 证明未获证，保留核对");
                activity.complete();
                Ok(TakeRound::Unproven)
            }
            Err(error @ (ConsignmentError::Unavailable | ConsignmentError::OutcomeUnknown)) => {
                // 不变量 4：Take 已发生且已证明，绝不重做；消费是否提交无法确认，不在内存里补记。
                tracing::warn!(
                    code = "take_consume_unconfirmed",
                    cause = error_code(error),
                    intake_id = %take.intake_id,
                    work_id = %take.work_id,
                    delivery_id = %take.delivery_id,
                    attempt_id = %take.attempt_id,
                    fence = take.fence,
                    attempts = CONSUME_ATTEMPTS,
                    "退件 Take 已证明但消费未确认，重试用尽；该接管不会再被领取，需按原 attempt 人工核对"
                );
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    /// 写前准备失败的收口：全部发生在起写之前，零外部写入（不变量 4）。
    ///
    /// 去向由应用层纯函数决定，这里只落库与记日志；重领时刻由工作来源按自己的时钟算出并持久化
    /// （不变量 5）。落库时领取已失效按让出处理：租约到期后重领、重新准备，会得到同一分类。
    async fn settle_unprepared(
        &self,
        take: &ClaimedTake,
        not_sent: &ConsignmentNotSent,
    ) -> Result<TakeRound, ConsignmentError> {
        let route = route_return_take_failure(not_sent);
        let attempt_count = match self.work.settle_unprepared(take, route).await {
            Ok(attempt_count) => attempt_count,
            Err(ConsignmentError::LeaseLost) => return Ok(TakeRound::Deferred),
            Err(error) => return Err(error),
        };
        match route {
            ReturnTakeFailureRoute::Retry => {
                tracing::info!(
                    code = "return_take_retry",
                    reason = ?not_sent.reason,
                    attempt_count,
                    work_id = %take.work_id,
                    delivery_id = %take.delivery_id,
                    "退件 Take 写前暂时性失败，已退避放回"
                );
                Ok(TakeRound::Retried)
            }
            ReturnTakeFailureRoute::Backoff => {
                tracing::warn!(
                    code = "return_take_unreadable",
                    reason = ?not_sent.reason,
                    attempt_count,
                    work_id = %take.work_id,
                    delivery_id = %take.delivery_id,
                    "退件 Take 写前没有读到可判定的原信页面，已长退避放回；装备仍在收件箱"
                );
                Ok(TakeRound::BackedOff)
            }
            ReturnTakeFailureRoute::Reconcile(reason) => {
                tracing::warn!(
                    code = "return_take_reconciled",
                    reason = reason.as_str(),
                    attempt_count,
                    work_id = %take.work_id,
                    delivery_id = %take.delivery_id,
                    "退件 Take 写前重读的原信页面与冻结清单确凿不符，已转人工核对"
                );
                Ok(TakeRound::Reconciled)
            }
        }
    }

    /// 凭同一份证明消费；存储暂不可用或提交结果未知时有界重试，其余结果原样返回。
    ///
    /// 不变量 1：消费命令 ID 与请求摘要由输入确定性派生，原样重放要么得到首次回执、要么首次
    /// 提交；消费事务不校验租约，重试跨过租约截止也不影响正确性。证据不被采信等业务拒绝不重试。
    async fn consume_with_retry(
        &self,
        input: ConsumeReturnInput,
    ) -> Result<ConsumeReceipt, ConsignmentError> {
        let mut delay = CONSUME_RETRY_INITIAL;
        let mut attempt = 1;
        loop {
            match self.service.consume(input.clone()).await {
                Err(error @ (ConsignmentError::Unavailable | ConsignmentError::OutcomeUnknown))
                    if attempt < CONSUME_ATTEMPTS =>
                {
                    tracing::warn!(
                        code = "take_consume_retry",
                        cause = error_code(error),
                        attempt,
                        "退件 Take 消费暂时失败，凭同一份证明重试"
                    );
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2);
                    attempt += 1;
                }
                other => return other,
            }
        }
    }
}

/// 运行 Take executor，直到 drain 或 owner 离开，并在每次外写期间持关键排空守卫。
pub async fn run_with_lifecycle(
    runtime: Arc<ReturnTakeRuntime>,
    drain: watch::Receiver<bool>,
    lifecycle: ExternalWriteLifecycle,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_wake_loop(drain, IDLE_POLL, Some(runtime.paused.as_ref()), &observe, || async {
        let outcome = match runtime.run_once_with_lifecycle(&lifecycle).await {
            Ok(TakeRound::Consumed | TakeRound::Unproven | TakeRound::Unknown) => {
                (WorkerResult::Success, LoopWait::Immediate)
            }
            // 写前失败已落库：放回的工作在持久化的重领时刻之前不会被领取查询选中，转人工核对的
            // 不再被领取，立即领下一项不会空转。重领时刻以库为准，这里的等待只是唤醒（不变量 5）。
            Ok(TakeRound::Retried | TakeRound::BackedOff | TakeRound::Reconciled) => {
                (WorkerResult::Success, LoopWait::Immediate)
            }
            // 已起写或暂不可执行的项仍会被来源返回：按空闲等待，避免以查询速率空转。
            Ok(TakeRound::Idle | TakeRound::Deferred | TakeRound::Closed) => {
                (WorkerResult::Success, LoopWait::Idle)
            }
            Err(error) => {
                tracing::warn!(code = error_code(error), "退件 Take 一轮未确认完成");
                (WorkerResult::Error, LoopWait::Backoff)
            }
        };
        ControlFlow::Continue(outcome)
    })
    .await;
}
