//! Worker 推进 recovery 的工作项、结果与存储端口。

use auction_domain::{CommandId, FulfillmentExecutionState, RecoveryStage, SettlementId};
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use crate::ports::core::ApplicationFuture;
use crate::ports::core::RequestHash;

/// 动作已派发或只是在等外部结果时的释放码。
pub const RECOVERY_EVIDENCE_NOT_OBSERVED: &str = "recovery_evidence_not_observed";

/// 买家当前不可收信、付款提醒暂不寄出时的释放码；宽限届满后由违约判定自动接续。
pub const RECOVERY_RECIPIENT_INELIGIBLE: &str = "recovery_recipient_ineligible";

/// 属于正常等待的释放码：不累计连续失败次数，也不计入恢复健康的失败计数。
pub const RECOVERY_WAITING_CODES: [&str; 2] =
    [RECOVERY_EVIDENCE_NOT_OBSERVED, RECOVERY_RECIPIENT_INELIGIBLE];

/// 动作连续释放重试达到该次数仍未成功时，计入恢复健康的失败计数并告警。只用于让运维看见，
/// 不改变领取、退避与重试。
pub const RECOVERY_ACTION_RETRY_ALERT_THRESHOLD: i32 = 10;

/// Worker 推进 recovery case 后返回的安全摘要。
/// 该摘要不包含 claim token、外部邮件正文或 delivery payload；它只用于记录本轮推进结果，
/// 真正的 recovery action 仍由 recovery owner 的后续端口领取和执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryCaseAdvance {
    pub recovery_id: SettlementId,
    pub stage: RecoveryStage,
    pub reminder_count: i32,
    pub state_version: i64,
    pub completed: bool,
}

/// Worker 推进 recovery relist/refund resolution 后返回的安全摘要。
/// 重挂本身和退款闭合都必须由 recovery owner 在数据库事务内完成；Worker 只记录结果，不能
/// 根据这份摘要自行修改 recovery、lot 或 obligation。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryResolutionAdvance {
    pub recovery_id: SettlementId,
    pub stage: RecoveryStage,
    pub resolution: Option<String>,
    pub relisted_auction_id: Option<Uuid>,
    pub relisted_lot_id: Option<Uuid>,
    pub state_version: i64,
    pub completed: bool,
}

/// Worker 记录一封结算退回邮件后返回的安全摘要。
/// recovery 只会把已由 mail processor 解析并持久化的证据与 obligation 重新比对；摘要不携带
/// 邮件正文、装备 key 或外部凭据。证据不匹配（内容不符，或收件时间不在结算时刻窗口内）时仍会
/// 记录退回邮件并以 `evidence_mismatch` 阻断转人工，但不会创建可执行 action。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReturnAdvance {
    pub recovery_id: SettlementId,
    pub return_mail_id: Uuid,
    pub stage: RecoveryStage,
    pub blocking_code: Option<String>,
    pub action_kinds: Vec<String>,
    pub state_version: i64,
    pub recorded_at: Timestamp,
}

/// Worker 判定一条恢复记录付款违约后返回的安全摘要；违约时刻、召回动作与审计已同事务写入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryPaymentDefault {
    pub recovery_id: SettlementId,
    pub state_version: i64,
    pub declared_at: Timestamp,
}

/// Worker 领取的一条 recovery action。
/// `recipient` 是买家当前的 MM 名称，可能为空，表示 Users owner 没有可用名称；这种确定性事实必须
/// 进入 manual reconcile，而不能由 Worker 猜测或静默丢弃 action。`recipient_eligible` 是 Users
/// owner 在同一读取投影中给出的 active 状态：只约束寄给买家的付款提醒（prepare/activation 前必须
/// 为 true）；收回退件与召回付款邮件操作的是 Bot 自己的邮箱，不受买家状态影响——买家被拉黑后其
/// 名下其他恢复记录仍须收回。已经 enqueued 的 action 观察结果时不再用它回滚外部事实。
/// `recipient_state_version` 用于校验这份 Users 安全投影确实来自有效的用户事实。
/// `source_external_mail_id` 是动作作用的邮件：收回动作为已消费退件的入站 MID，`payment_recall`
/// 为原付款邮件的 Sent MID。
/// `Debug` 隐去 `recipient` 与 `claim_token`。
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryActionClaim {
    pub action_id: SettlementId,
    pub recovery_id: SettlementId,
    pub kind: String,
    pub world_id: String,
    pub buyer_user_id: Uuid,
    pub recipient: Option<String>,
    pub recipient_eligible: bool,
    pub recipient_state_version: i64,
    pub payment_reference: String,
    pub source_external_mail_id: Option<String>,
    pub expected_credits: i64,
    pub expected_cod: i64,
    pub expected_attachment_ids: Vec<String>,
    /// buyer_blacklist 创建时冻结的公开理由；历史 action 为空。
    pub reason: Option<String>,
    pub execution_state: FulfillmentExecutionState,
    pub delivery_id: Option<Uuid>,
    pub prepare_command_id: Option<CommandId>,
    pub prepare_request_hash: Option<RequestHash>,
    pub activate_command_id: Option<CommandId>,
    pub activate_request_hash: Option<RequestHash>,
    pub state_version: i64,
    pub claim_token: Uuid,
    pub lease_until: Timestamp,
    pub fencing_version: i64,
    pub retry_count: u32,
    pub worker_id: String,
    pub claimed_at: Timestamp,
    pub created_at: Timestamp,
}

auction_domain::redacted_debug!(RecoveryActionClaim |v| {
    action_id,
    recovery_id,
    kind,
    world_id,
    buyer_user_id,
    "recipient" => v.recipient.as_ref().map(|_| "[REDACTED]"),
    recipient_eligible,
    recipient_state_version,
    payment_reference,
    source_external_mail_id,
    expected_credits,
    expected_cod,
    expected_attachment_ids,
    reason,
    execution_state,
    delivery_id,
    state_version,
    "claim_token" => "[REDACTED]",
    lease_until,
    fencing_version,
    retry_count,
    worker_id,
    claimed_at,
    created_at,
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryActionOutcome {
    /// delivery 尚未完成，action 已被释放并等待下一次观察。
    Retry,
    /// delivery 已成功，action 已写入可审计证明。
    Satisfied { proof_kind: String, proof_reference: String },
    /// delivery 确定失败，action 已终止。
    Failed { failure_code: String },
    /// 外部结果未知或事实冲突，action 已转人工复核。
    ManualReconcile { failure_code: String },
}

/// PostgreSQL 在同一 Serializable 事务中锁定 due case、检查结算履约事实、推进阶段并
/// 创建 payment reminder action，不以内存定时器替代持久事实。
pub trait RecoveryWorkStore: Send + Sync {
    /// 记录一封尚未消费、来源可证明为系统 `[RTS]` 的退件（只认恢复记录的付款或交付义务），
    /// 并在同一事务中创建后续 recovery action。
    fn record_due_return(
        &self,
        now: Timestamp,
    ) -> ApplicationFuture<'_, Option<RecoveryReturnAdvance>>;

    /// 消费一封恢复流程不处理的结算退件：货款、退款、流拍/撤拍寄回、无恢复记录的付款，以及
    /// 来源无法证明的历史退件。按 [`crate::settlement::SettlementReturnFacts::classify`] 追加
    /// 唯一证据与消费事实，对应未终结履约同事务转人工对账；不领取、不退回、不重发，也不改变
    /// 资金。与 [`Self::record_due_return`] 的分区互斥，同一封退件只消费一次；没有待消费退件时
    /// 返回 `None`。复用 recovery 循环的退件阶段与存储句柄，不新增 Worker 装配。
    fn consume_due_settlement_return(
        &self,
        now: Timestamp,
    ) -> ApplicationFuture<'_, Option<crate::ports::settlement::SettlementReturnConsumption>>;

    /// 推进一个当前可处理的 case；没有 due 工作时返回 `None`。
    fn advance_due_case(
        &self,
        now: Timestamp,
    ) -> ApplicationFuture<'_, Option<RecoveryCaseAdvance>>;

    /// 判定一条到期的付款违约：`payment_overdue` 的记录在逾期提醒寄出后宽限期内仍未付款时，
    /// 同事务写入违约时刻并创建 `payment_recall` 动作（召回原付款邮件）。对全部已冻结策略版本
    /// 生效；没有到期记录时返回 `None`。
    fn declare_due_payment_default(
        &self,
        now: Timestamp,
    ) -> ApplicationFuture<'_, Option<RecoveryPaymentDefault>>;

    /// 领取一条 payment reminder 或后续 recovery action；返回值必须来自数据库 fence。
    fn claim_due_action(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> ApplicationFuture<'_, Option<RecoveryActionClaim>>;

    /// 将已准备的 delivery 与 pending action 原子关联；关联时刻取数据库时钟。
    fn link_action_preparation(
        &self,
        claim: RecoveryActionClaim,
        delivery_id: Uuid,
        command_id: CommandId,
        request_hash: RequestHash,
    ) -> ApplicationFuture<'_, RecoveryActionClaim>;

    /// 以 activation identity 将 prepared action 推进为 enqueued；激活时刻取数据库时钟。
    fn mark_action_enqueued(
        &self,
        claim: RecoveryActionClaim,
        activate_command_id: CommandId,
        activate_request_hash: RequestHash,
    ) -> ApplicationFuture<'_, RecoveryActionClaim>;

    /// 记录 Users owner 已成功完成的非邮件 action，并以当前 claim fence 写入 proof。
    fn mark_action_satisfied(
        &self,
        claim: RecoveryActionClaim,
        proof_kind: String,
        proof_reference: String,
        proof_digest: [u8; 32],
        observed_at: Timestamp,
    ) -> ApplicationFuture<'_, ()>;

    /// 读取 delivery 结果并在同一 fencing 条件下推进 action。
    fn observe_action(
        &self,
        claim: RecoveryActionClaim,
        observed_at: Timestamp,
    ) -> ApplicationFuture<'_, RecoveryActionOutcome>;

    /// 外部 owner 暂时不可用时释放 action 并设置持久化退避。
    fn release_action(
        &self,
        claim: RecoveryActionClaim,
        retry_at: Timestamp,
        failure_code: String,
    ) -> ApplicationFuture<'_, ()>;

    /// 记录确定性的 owner/事实缺失，阻止 action 被无限重试。
    fn mark_action_manual_reconcile(
        &self,
        claim: RecoveryActionClaim,
        failure_code: String,
    ) -> ApplicationFuture<'_, ()>;
}

/// `relist_pending` 的目标拍卖可能暂时不存在，因此重挂事务必须支持持久化退避；`refunding`
/// 只能依据已提交的完成事实闭合：buyer refund fulfillment 已满足，或退款邮件被退回、经退件案件
/// 精确领回后代管结案。两项操作都不能由内存计时器代替。
pub trait RecoveryResolutionStore: Send + Sync {
    /// 推进一个到期的 guarded relist；没有 due 工作时返回 `None`。
    fn advance_due_relist(
        &self,
        now: Timestamp,
        retry_after: Duration,
    ) -> ApplicationFuture<'_, Option<RecoveryResolutionAdvance>>;

    /// 闭合一个 refunding case：buyer refund fulfillment 已满足，或退款权益已转为退件案件的代管
    /// （各自追加独立的完成事实，代管不冒充退款已完成）。
    fn complete_due_refund(
        &self,
        now: Timestamp,
    ) -> ApplicationFuture<'_, Option<RecoveryResolutionAdvance>>;

    /// 推进已取回装备的 COD 退回：未达冻结上限时重发 COD；达到上限或买家已付款违约时把装备
    /// 退回卖家并收口原成交。
    fn advance_due_cod_return(
        &self,
        now: Timestamp,
    ) -> ApplicationFuture<'_, Option<RecoveryResolutionAdvance>>;
}

#[cfg(test)]
mod tests {
    use auction_domain::{FulfillmentExecutionState, SettlementId};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::RecoveryActionClaim;

    #[test]
    fn recovery_action_claim_debug_redacts_recipient_and_claim_token() {
        let now = Timestamp::from_ymd_hms(2026, 11, 1, 0, 0, 0).expect("固定时间");
        let claim_token = Uuid::from_u128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);
        let claim = RecoveryActionClaim {
            action_id: SettlementId::from_uuid(Uuid::from_u128(1)),
            recovery_id: SettlementId::from_uuid(Uuid::from_u128(2)),
            kind: "payment_reminder".to_owned(),
            world_id: "main".to_owned(),
            buyer_user_id: Uuid::from_u128(3),
            recipient: Some("SecretBuyerName".to_owned()),
            recipient_eligible: true,
            recipient_state_version: 1,
            payment_reference: "ref-1".to_owned(),
            source_external_mail_id: None,
            expected_credits: 0,
            expected_cod: 0,
            expected_attachment_ids: Vec::new(),
            reason: None,
            execution_state: FulfillmentExecutionState::Pending,
            delivery_id: None,
            prepare_command_id: None,
            prepare_request_hash: None,
            activate_command_id: None,
            activate_request_hash: None,
            state_version: 1,
            claim_token,
            lease_until: now,
            fencing_version: 1,
            retry_count: 0,
            worker_id: "worker-1".to_owned(),
            claimed_at: now,
            created_at: now,
        };
        let text = format!("{claim:?}");
        assert!(!text.contains("SecretBuyerName"));
        assert!(!text.contains(&claim_token.to_string()));
        assert!(text.contains("[REDACTED]"));
    }
}
