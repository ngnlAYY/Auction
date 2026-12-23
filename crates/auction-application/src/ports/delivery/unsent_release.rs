//! 带资金占用且系统已证明未开始外写的投递的占用释放：命令、预览、结果、准入快照与阻断闭集。
//!
//! 只有一档证明：投递 Worker 在发送围栏内写下的持久事实（`failed`、`write_started` 与
//! `outcome_unknown` 都是明确的 JSON `false`）。结果未知、缺键、已有 Sent 观察或退件引用的投递一律
//! 不在范围内；本模块不接受操作者声明“确未寄出”（外部结果未知时绝不自动重发，不变量 4）。
//!
//! 存储层按固定锁序读取并投影成 [`UnsentReleaseSnapshot`]；本模块只做纯判定，预览与提交共用
//! [`UnsentReleaseSnapshot::evaluate`]。阻断码是 CLI 与运维契约，不能被静默改写。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::errors::ApplicationError;
use crate::ports::core::{ApplicationFuture, CliOperatorIdentity, RequestHash};

/// 本轮唯一接受的证明档位，随释放事实持久化。
pub const UNSENT_RELEASE_PROOF_TIER: &str = "system_not_started";

/// 被释放投递退役时写入的失败码；也是处置事实的原因码。
pub const UNSENT_RELEASE_FAILURE_CODE: &str = "funding_released_unsent";

/// 被释放投递退役时写入结果元数据的处置标记。
pub const UNSENT_RELEASE_RESOLUTION: &str = "operator_released_unsent";

auction_domain::closed_enum! {
    /// 释放准入的阻断项闭集。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum UnsentReleaseBlocker {
        /// 目标投递不存在。
        DeliveryNotFound => "delivery_not_found",
        /// 不是拍卖结算的 main 现金 Send，或义务不是卖方货款、买方退款，或属于寄售合同。
        UnsupportedDeliveryScope => "unsupported_delivery_scope",
        /// 投递不带系统写下的“未开始外写且结果确定”事实。
        RequiresSystemUnsentProof => "requires_system_unsent_proof",
        /// 投递 fence 与命令声明的版本不符。
        StaleFencingVersion => "stale_fencing_version",
        /// 投递带远端引用或退信编号。
        RemoteReferencePresent => "remote_reference_present",
        /// 已有 Sent 绑定、人工 Sent 确认或 Sent 观察。
        SentEvidencePresent => "sent_evidence_present",
        /// 投递已被退件案件、资金返还或装备损失绑定。
        ReturnOrLossBound => "return_or_loss_bound",
        /// 该投递是退件案件授权的补寄：案件只凭这一派发的寄出证明收口，退役它会让案件永久停在待补寄。
        ReturnResendDispatch => "return_resend_dispatch",
        /// 指向该投递的分配不是恰好一条等额的 unknown 货款或退款占用，或缺少历史绑定。
        RequiresExactUnknownReservation => "requires_exact_unknown_reservation",
        /// 该投递不是义务履约的当前派发，或履约、义务、恢复记录不允许重派。
        FulfillmentNotCurrentDispatch => "fulfillment_not_current_dispatch",
        /// 占用所属的资金账户不存在或尚未对账。
        RequiresFundingAccount => "requires_funding_account",
    }
}

/// 待释放投递的冻结事实。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct UnsentReleaseDelivery {
    pub id: Uuid,
    pub status: String,
    pub fencing_version: i64,
    pub origin_kind: String,
    pub external_reference: Option<String>,
    /// 租约令牌或租约期限任一非空。
    pub leased: bool,
    pub payload: Value,
    pub result_metadata: Value,
}

auction_domain::redacted_debug!(UnsentReleaseDelivery |v| {
    id,
    status,
    fencing_version,
    origin_kind,
    leased,
    ..
});

/// 原结算义务的种类、状态与金额。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UnsentReleaseObligation {
    pub id: Uuid,
    /// 寄售合同义务没有 lot；这类义务由范围判定拦下，分配匹配也要求 lot 存在。
    pub lot_id: Option<Uuid>,
    pub obligation_kind: String,
    pub business_state: String,
    pub amount: i64,
    /// 寄售合同义务有自己的派发轮状态机，不在本命令范围内。
    pub contract_id: Option<Uuid>,
}

/// 原义务的当前履约行。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UnsentReleaseFulfillment {
    pub execution_state: String,
    pub state_version: i64,
    pub delivery_id: Option<Uuid>,
    pub dispatch_no: i32,
    pub delivery_operation: String,
    pub dispatch_world: String,
}

/// 指针指向该投递的资金分配。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct UnsentReleaseAllocation {
    pub id: Uuid,
    pub uid: String,
    pub purpose: String,
    pub state: String,
    pub amount: i64,
    pub lot_id: Option<Uuid>,
    pub obligation_id: Option<Uuid>,
    pub consignment_contract_id: Option<Uuid>,
}

auction_domain::redacted_debug!(UnsentReleaseAllocation |v| {
    id,
    "uid" => "[REDACTED]",
    purpose,
    state,
    amount,
    ..
});

/// 该投递只追加的历史资金绑定。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct UnsentReleaseBinding {
    pub allocation_id: Uuid,
    pub uid: String,
}

auction_domain::redacted_debug!(UnsentReleaseBinding |v| { allocation_id, "uid" => "[REDACTED]" });

/// 已按锁序读取的释放准入快照。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UnsentReleaseSnapshot {
    pub delivery: UnsentReleaseDelivery,
    pub obligation: Option<UnsentReleaseObligation>,
    pub fulfillment: Option<UnsentReleaseFulfillment>,
    pub allocations: Vec<UnsentReleaseAllocation>,
    pub binding: Option<UnsentReleaseBinding>,
    /// 历史绑定所属资金账户的状态；账户不存在时为空。
    pub account_status: Option<String>,
    /// 存在 Sent 绑定、人工 Sent 确认，或结果元数据带 Sent 观察。
    pub sent_evidence: bool,
    /// 存在绑定该投递的退件案件、资金返还或装备损失。
    pub return_or_loss_bound: bool,
    /// 该投递的派发由退件案件授权，或有待补寄的退件案件指向履约的当前派发编号。
    pub return_resend_dispatch: bool,
    /// 恢复记录仍允许该义务执行。
    pub recovery_allows_execution: bool,
    /// 派发历史中履约当前编号登记的投递。
    pub dispatch_delivery_id: Option<Uuid>,
}

/// 准入通过时确定的释放目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsentReleaseTarget {
    pub obligation_id: Uuid,
    pub allocation_id: Uuid,
    pub uid: String,
    pub amount: i64,
    pub fulfillment_state_version: i64,
    pub dispatch_no: i32,
}

/// 准入结论；预览与提交事务共用同一判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsentReleaseAdmission {
    pub blockers: Vec<UnsentReleaseBlocker>,
    /// 没有阻断项时的释放目标。
    pub target: Option<UnsentReleaseTarget>,
}

fn check(blockers: &mut Vec<UnsentReleaseBlocker>, condition: bool, blocker: UnsentReleaseBlocker) {
    if !condition {
        blockers.push(blocker);
    }
}

fn purpose_for(obligation_kind: &str) -> Option<&'static str> {
    match obligation_kind {
        "seller_payout" => Some("seller"),
        "buyer_refund" => Some("refund"),
        _ => None,
    }
}

impl UnsentReleaseSnapshot {
    /// 计算准入结论。`expected_fencing_version` 只在提交时给出；预览不比较版本。
    ///
    /// 缺键、`null` 或非布尔的 `write_started`、`outcome_unknown` 都按“可能已寄出”处理（不变量 6）。
    pub fn evaluate(&self, expected_fencing_version: Option<i64>) -> UnsentReleaseAdmission {
        let delivery = &self.delivery;
        let payload = &delivery.payload;
        let metadata = &delivery.result_metadata;
        let credits = payload.get("credits").and_then(Value::as_i64).filter(|credits| *credits > 0);
        let purpose = self
            .obligation
            .as_ref()
            .filter(|obligation| obligation.contract_id.is_none())
            .and_then(|obligation| purpose_for(&obligation.obligation_kind));
        let mut blockers = Vec::new();
        check(
            &mut blockers,
            delivery.origin_kind == "settlement"
                && payload.get("operation").and_then(Value::as_str) == Some("send")
                && payload.get("world").and_then(Value::as_str) == Some("main")
                && credits.is_some()
                && payload.get("cod").and_then(Value::as_i64) == Some(0)
                && purpose.is_some(),
            UnsentReleaseBlocker::UnsupportedDeliveryScope,
        );
        check(
            &mut blockers,
            delivery.status == "failed"
                && !delivery.leased
                && metadata.get("write_started") == Some(&Value::Bool(false))
                && metadata.get("outcome_unknown") == Some(&Value::Bool(false))
                && metadata.get("sweep_retries").is_none()
                && metadata.get("resolution").is_none(),
            UnsentReleaseBlocker::RequiresSystemUnsentProof,
        );
        check(
            &mut blockers,
            expected_fencing_version.is_none_or(|expected| expected == delivery.fencing_version),
            UnsentReleaseBlocker::StaleFencingVersion,
        );
        check(
            &mut blockers,
            delivery.external_reference.is_none() && metadata.get("returned_mail_id").is_none(),
            UnsentReleaseBlocker::RemoteReferencePresent,
        );
        check(&mut blockers, !self.sent_evidence, UnsentReleaseBlocker::SentEvidencePresent);
        check(&mut blockers, !self.return_or_loss_bound, UnsentReleaseBlocker::ReturnOrLossBound);
        // 退件案件离开 resend_pending 只认它授权的那一条派发的可信 Sent 证明；释放会把这条派发永久
        // 退役并换号，案件就没有出口了。这类投递失败关闭，不在本命令范围内（不变量 6）。
        check(
            &mut blockers,
            !self.return_resend_dispatch,
            UnsentReleaseBlocker::ReturnResendDispatch,
        );
        let allocation = self.exact_unknown_reservation(purpose, credits);
        check(
            &mut blockers,
            allocation.is_some(),
            UnsentReleaseBlocker::RequiresExactUnknownReservation,
        );
        let fulfillment = self.current_dispatch();
        check(
            &mut blockers,
            fulfillment.is_some(),
            UnsentReleaseBlocker::FulfillmentNotCurrentDispatch,
        );
        // ready 与 frozen 都放行：冻结账户上的未知占用同样要能收口，重寄仍须等账户 ready 才过现金门。
        check(
            &mut blockers,
            matches!(self.account_status.as_deref(), Some("ready" | "frozen")),
            UnsentReleaseBlocker::RequiresFundingAccount,
        );
        let target = match (blockers.is_empty(), &self.obligation, allocation, fulfillment) {
            (true, Some(obligation), Some(allocation), Some(fulfillment)) => {
                Some(UnsentReleaseTarget {
                    obligation_id: obligation.id,
                    allocation_id: allocation.id,
                    uid: allocation.uid.clone(),
                    amount: allocation.amount,
                    fulfillment_state_version: fulfillment.state_version,
                    dispatch_no: fulfillment.dispatch_no,
                })
            }
            _ => None,
        };
        UnsentReleaseAdmission { blockers, target }
    }

    /// 恰好一条指向该投递的分配，且它是本义务等额的 unknown 占用并与历史绑定一致。
    fn exact_unknown_reservation(
        &self,
        purpose: Option<&str>,
        credits: Option<i64>,
    ) -> Option<&UnsentReleaseAllocation> {
        let (Some(obligation), Some(binding), [allocation]) =
            (&self.obligation, &self.binding, self.allocations.as_slice())
        else {
            return None;
        };
        (Some(allocation.purpose.as_str()) == purpose
            && allocation.state == "unknown"
            && Some(allocation.amount) == credits
            && allocation.amount == obligation.amount
            && allocation.obligation_id == Some(obligation.id)
            && obligation.lot_id.is_some()
            && allocation.lot_id == obligation.lot_id
            && allocation.consignment_contract_id.is_none()
            && binding.allocation_id == allocation.id
            && binding.uid == allocation.uid)
            .then_some(allocation)
    }

    /// 该投递仍是义务履约的当前派发，且履约停在确定失败或人工核对。
    fn current_dispatch(&self) -> Option<&UnsentReleaseFulfillment> {
        let (Some(obligation), Some(fulfillment)) = (&self.obligation, &self.fulfillment) else {
            return None;
        };
        (fulfillment.delivery_id == Some(self.delivery.id)
            && matches!(fulfillment.execution_state.as_str(), "failed" | "manual_reconcile")
            && fulfillment.delivery_operation == "send"
            && fulfillment.dispatch_world == "main"
            && fulfillment.dispatch_no >= 1
            && fulfillment.dispatch_no < i32::MAX
            && obligation.business_state == "ready"
            && self.recovery_allows_execution
            && self.dispatch_delivery_id == Some(self.delivery.id))
        .then_some(fulfillment)
    }
}

/// 稳定命令绑定原投递与当前 fence；同 ID 同参重放原结果，同 ID 异参拒绝（不变量 1）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnsentReleaseCommand {
    pub command_id: Uuid,
    pub delivery_id: Uuid,
    pub expected_fencing_version: i64,
    pub actor: String,
    /// 主机身份不改变原命令的幂等摘要。
    #[serde(skip)]
    pub operator_identity: Option<CliOperatorIdentity>,
    pub reason: String,
}

impl UnsentReleaseCommand {
    pub fn validate(&self) -> Result<(), ApplicationError> {
        if self.command_id.is_nil()
            || self.delivery_id.is_nil()
            || self.expected_fencing_version <= 0
            || !auction_domain::valid_text(&self.actor, 128)
            || !auction_domain::valid_text(&self.reason, 2048)
        {
            return Err(ApplicationError::FulfillmentDependencyMismatch);
        }
        Ok(())
    }

    pub fn request_digest(&self) -> Result<[u8; 32], ApplicationError> {
        RequestHash::from_request("delivery_unsent_release_v1", self.command_id, self)
            .map(RequestHash::as_bytes)
            .map_err(ApplicationError::from)
    }
}

/// 无副作用准入预览；提交事务重新读取并判定，不能把预览当作释放依据。
#[derive(Debug, Clone, Serialize)]
pub struct UnsentReleasePreview {
    pub eligible: bool,
    pub blockers: Vec<String>,
    pub delivery_id: Uuid,
    /// 投递当前 fence；投递不存在时为 0。
    pub expected_fencing_version: i64,
    pub proof_tier: &'static str,
    pub obligation_id: Option<Uuid>,
    pub allocation_id: Option<Uuid>,
    pub amount: Option<i64>,
    /// 释放后授权的补寄派发编号。
    pub next_dispatch_no: Option<i32>,
}

/// 原命令结果永久保存，同 ID 同参重放不重复追加事实。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsentReleaseResult {
    pub command_id: Uuid,
    pub delivery_id: Uuid,
    pub obligation_id: Uuid,
    pub allocation_id: Uuid,
    pub amount: i64,
    /// 旧投递退役后的 fence。
    pub retired_fencing_version: i64,
    /// 本次释放授权的补寄派发编号。
    pub released_dispatch_no: i32,
    pub replayed: bool,
}

/// 资金占用释放端口：只有 PostgreSQL 一个实现，CLI 直接调用。
pub trait DeliveryUnsentReleasePort: Send + Sync {
    fn preview_unsent_release(
        &self,
        delivery_id: Uuid,
    ) -> ApplicationFuture<'_, UnsentReleasePreview>;
    fn release_unsent(
        &self,
        command: UnsentReleaseCommand,
    ) -> ApplicationFuture<'_, UnsentReleaseResult>;
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::{
        UnsentReleaseAllocation, UnsentReleaseBinding, UnsentReleaseBlocker, UnsentReleaseCommand,
        UnsentReleaseDelivery, UnsentReleaseFulfillment, UnsentReleaseObligation,
        UnsentReleaseSnapshot,
    };

    const DELIVERY: Uuid = Uuid::from_u128(1);
    const OBLIGATION: Uuid = Uuid::from_u128(2);
    const LOT: Uuid = Uuid::from_u128(3);
    const ALLOCATION: Uuid = Uuid::from_u128(4);

    fn snapshot() -> UnsentReleaseSnapshot {
        UnsentReleaseSnapshot {
            delivery: UnsentReleaseDelivery {
                id: DELIVERY,
                status: "failed".to_owned(),
                fencing_version: 2,
                origin_kind: "settlement".to_owned(),
                external_reference: None,
                leased: false,
                payload: json!({"operation": "send", "world": "main", "credits": 90, "cod": 0}),
                result_metadata: json!({"write_started": false, "outcome_unknown": false}),
            },
            obligation: Some(UnsentReleaseObligation {
                id: OBLIGATION,
                lot_id: Some(LOT),
                obligation_kind: "seller_payout".to_owned(),
                business_state: "ready".to_owned(),
                amount: 90,
                contract_id: None,
            }),
            fulfillment: Some(UnsentReleaseFulfillment {
                execution_state: "failed".to_owned(),
                state_version: 7,
                delivery_id: Some(DELIVERY),
                dispatch_no: 1,
                delivery_operation: "send".to_owned(),
                dispatch_world: "main".to_owned(),
            }),
            allocations: vec![UnsentReleaseAllocation {
                id: ALLOCATION,
                uid: "7321".to_owned(),
                purpose: "seller".to_owned(),
                state: "unknown".to_owned(),
                amount: 90,
                lot_id: Some(LOT),
                obligation_id: Some(OBLIGATION),
                consignment_contract_id: None,
            }],
            binding: Some(UnsentReleaseBinding {
                allocation_id: ALLOCATION,
                uid: "7321".to_owned(),
            }),
            account_status: Some("ready".to_owned()),
            sent_evidence: false,
            return_or_loss_bound: false,
            return_resend_dispatch: false,
            recovery_allows_execution: true,
            dispatch_delivery_id: Some(DELIVERY),
        }
    }

    fn blockers(snapshot: &UnsentReleaseSnapshot) -> Vec<UnsentReleaseBlocker> {
        snapshot.evaluate(Some(2)).blockers
    }

    #[test]
    fn system_unsent_proof_admits_and_names_the_release_target() {
        let admission = snapshot().evaluate(Some(2));
        assert_eq!(admission.blockers, Vec::new());
        let target = admission.target.expect("准入通过必须给出释放目标");
        assert_eq!((target.allocation_id, target.amount), (ALLOCATION, 90));
        assert_eq!((target.fulfillment_state_version, target.dispatch_no), (7, 1));
        // 冻结账户与买方退款同样在范围内；预览不比较版本。
        let mut refund = snapshot();
        refund.account_status = Some("frozen".to_owned());
        refund.obligation.as_mut().unwrap().obligation_kind = "buyer_refund".to_owned();
        refund.allocations[0].purpose = "refund".to_owned();
        refund.fulfillment.as_mut().unwrap().execution_state = "manual_reconcile".to_owned();
        assert_eq!(refund.evaluate(None).blockers, Vec::new());
    }

    #[test]
    fn missing_or_non_boolean_proof_keys_fail_closed() {
        use UnsentReleaseBlocker::RequiresSystemUnsentProof as Proof;

        for metadata in [
            json!({"outcome_unknown": false}),
            json!({"write_started": false}),
            json!({"write_started": null, "outcome_unknown": false}),
            json!({"write_started": "false", "outcome_unknown": false}),
            json!({"write_started": true, "outcome_unknown": false}),
            json!({"write_started": false, "outcome_unknown": true}),
            json!({"write_started": false, "outcome_unknown": false, "sweep_retries": 1}),
            json!({"write_started": false, "outcome_unknown": false,
                   "resolution": "admin_reconciled_failed"}),
            Value::Null,
        ] {
            let mut blocked = snapshot();
            blocked.delivery.result_metadata = metadata.clone();
            assert_eq!(blockers(&blocked), vec![Proof], "{metadata}");
        }
        for (status, leased) in [("manual_reconcile", false), ("sending", false), ("failed", true)]
        {
            let mut blocked = snapshot();
            blocked.delivery.status = status.to_owned();
            blocked.delivery.leased = leased;
            assert_eq!(blockers(&blocked), vec![Proof], "{status} leased={leased}");
        }
    }

    #[test]
    fn each_admission_fact_maps_to_its_own_blocker() {
        use UnsentReleaseBlocker as B;

        type Mutation = Box<dyn Fn(&mut UnsentReleaseSnapshot)>;
        let cases: Vec<(B, Mutation)> = vec![
            (B::StaleFencingVersion, Box::new(|s| s.delivery.fencing_version = 3)),
            (
                B::RemoteReferencePresent,
                Box::new(|s| s.delivery.external_reference = Some("mooglemail:main:send:1".into())),
            ),
            (
                B::RemoteReferencePresent,
                Box::new(|s| s.delivery.result_metadata["returned_mail_id"] = json!("7000001")),
            ),
            (B::SentEvidencePresent, Box::new(|s| s.sent_evidence = true)),
            (B::ReturnOrLossBound, Box::new(|s| s.return_or_loss_bound = true)),
            (B::ReturnResendDispatch, Box::new(|s| s.return_resend_dispatch = true)),
            (
                B::RequiresExactUnknownReservation,
                Box::new(|s| s.allocations[0].state = "spent".into()),
            ),
            (B::RequiresExactUnknownReservation, Box::new(|s| s.allocations[0].amount = 89)),
            (B::RequiresExactUnknownReservation, Box::new(|s| s.allocations.clear())),
            (B::RequiresExactUnknownReservation, Box::new(|s| s.binding = None)),
            (
                B::RequiresExactUnknownReservation,
                Box::new(|s| s.binding.as_mut().unwrap().uid = "9".into()),
            ),
            (
                B::FulfillmentNotCurrentDispatch,
                Box::new(|s| {
                    s.fulfillment.as_mut().unwrap().delivery_id = Some(Uuid::from_u128(9));
                }),
            ),
            (
                B::FulfillmentNotCurrentDispatch,
                Box::new(|s| s.fulfillment.as_mut().unwrap().execution_state = "enqueued".into()),
            ),
            (
                B::FulfillmentNotCurrentDispatch,
                Box::new(|s| s.obligation.as_mut().unwrap().business_state = "blocked".into()),
            ),
            (B::FulfillmentNotCurrentDispatch, Box::new(|s| s.recovery_allows_execution = false)),
            (B::FulfillmentNotCurrentDispatch, Box::new(|s| s.dispatch_delivery_id = None)),
            (B::RequiresFundingAccount, Box::new(|s| s.account_status = None)),
            (
                B::RequiresFundingAccount,
                Box::new(|s| s.account_status = Some("unreconciled".into())),
            ),
        ];
        for (index, (expected, mutate)) in cases.iter().enumerate() {
            let mut blocked = snapshot();
            mutate(&mut blocked);
            let admission = blocked.evaluate(Some(2));
            assert_eq!(admission.blockers, vec![*expected], "用例 {index}");
            assert_eq!(admission.target, None, "用例 {index}");
        }
    }

    #[test]
    fn carrier_consignment_and_non_cash_deliveries_are_out_of_scope() {
        use UnsentReleaseBlocker::{RequiresExactUnknownReservation, UnsupportedDeliveryScope};

        // 载体与寄售义务没有对应的释放用途，分配匹配随之失败。
        let mut carrier = snapshot();
        carrier.obligation.as_mut().unwrap().obligation_kind = "winner_payment_carrier_cod".into();
        carrier.allocations[0].purpose = "carrier".into();
        let mut consignment = snapshot();
        consignment.obligation.as_mut().unwrap().contract_id = Some(Uuid::from_u128(8));
        // 存储层读到的寄售义务没有 lot：快照必须能装下这一形状并给出阻断码，而不是读取失败。
        consignment.obligation.as_mut().unwrap().lot_id = None;
        for blocked in [carrier, consignment] {
            assert_eq!(
                blockers(&blocked),
                vec![UnsupportedDeliveryScope, RequiresExactUnknownReservation]
            );
        }
        for payload in [
            json!({"operation": "take", "world": "main", "credits": 90, "cod": 0}),
            json!({"operation": "send", "world": "isekai", "credits": 90, "cod": 0}),
            json!({"operation": "send", "world": "main", "credits": 90, "cod": 91}),
            json!({"operation": "send", "world": "main", "credits": 90}),
        ] {
            let mut blocked = snapshot();
            blocked.delivery.payload = payload.clone();
            assert_eq!(blockers(&blocked), vec![UnsupportedDeliveryScope], "{payload}");
        }
        let mut origin = snapshot();
        origin.delivery.origin_kind = "mail_intake".into();
        assert_eq!(blockers(&origin), vec![UnsupportedDeliveryScope]);
    }

    #[test]
    fn command_digest_binds_every_declared_field_but_not_the_host_identity() {
        let command = UnsentReleaseCommand {
            command_id: Uuid::from_u128(11),
            delivery_id: DELIVERY,
            expected_fencing_version: 2,
            actor: "operator".to_owned(),
            operator_identity: None,
            reason: "配置错误，系统记录未外写".to_owned(),
        };
        command.validate().expect("命令形状有效");
        let digest = command.request_digest().expect("摘要");
        let mut other_reason = command.clone();
        other_reason.reason = "另一原因".to_owned();
        assert_ne!(other_reason.request_digest().expect("摘要"), digest);
        let mut other_fence = command.clone();
        other_fence.expected_fencing_version = 3;
        assert_ne!(other_fence.request_digest().expect("摘要"), digest);
        let mut invalid = command;
        invalid.reason = "两行\n原因".to_owned();
        assert!(invalid.validate().is_err());
    }
}
