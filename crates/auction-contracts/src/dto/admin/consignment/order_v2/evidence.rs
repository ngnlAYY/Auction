//! Admin 订单证据分页：各轮、尝试、退件接管、观察、现金用途与阻断。

use auction_time::Timestamp;
use serde::Deserialize;
use uuid::Uuid;

use crate::DeliveryStageV2;
use crate::LegStageV2;
use crate::ListingPage;
use crate::OrderResolveActionV2;
use crate::dto::public::consignment::wire::json_object;
use crate::dto::public::consignment::wire::optional_uuid;
use crate::dto::public::consignment::wire::timestamp;
use crate::dto::public::consignment::wire::uuid;
use crate::dto::public::consignment::wire_v2::positive_version;
use crate::dto::public::consignment::wire_v2::serialize_positive_version;
use crate::dto::public::consignment::wire_v2::sha256_hex;
use crate::dto::public::consignment::wire_v2::string_enum;

/// 证据分页，页壳与挂单分页一致。
pub type OrderEvidencePageV2 = ListingPage<OrderEvidenceItemV2>;

/// 现金腿金额上限：标价上限十亿再加载体本金 1。
const CASH_AMOUNT_MAX: i64 = 1_000_000_001;

string_enum! {
    /// 派发轮所属的腿。
    pub enum EvidenceLegV2 {
        Original => "original",
        Carrier => "carrier",
        Payout => "payout",
        Refund => "refund",
    }
}

string_enum! {
    /// 被退回的资产腿，与持久退件接管的闭集一致。
    pub enum ReturnLegV2 {
        Original => "original",
        /// 未付载体装备。
        Carrier => "carrier",
        /// 现金退款。
        CashRefund => "cash_refund",
        /// 现金卖款。
        CashPayout => "cash_payout",
        /// 未付载体本金。
        CashPrincipal => "cash_principal",
    }
}

string_enum! {
    /// 退件接管的进度。
    pub enum ReturnTakeStateV2 {
        /// 已建接管，尚未起写。
        Pending => "pending",
        /// 已起写，等待精确 Take 证明。
        WriteStarted => "write_started",
        /// 已证精确 Take，尚未消费。
        Taken => "taken",
        Consumed => "consumed",
        /// 证据不足，持续核对。
        Reconcile => "reconcile",
    }
}

string_enum! {
    /// 远端观察的类别。
    pub enum ObservationCategoryV2 {
        Sent => "sent",
        /// Take 明细。
        Take => "take",
        Rts => "rts",
        Payment => "payment",
        Claim => "claim",
    }
}

string_enum! {
    /// 观察对应的结论。观察本身不自动成为有效结论。
    pub enum ObservationConclusionV2 {
        /// 尚未结论。
        Pending => "pending",
        Accepted => "accepted",
        Rejected => "rejected",
        Conflict => "conflict",
    }
}

string_enum! {
    /// 现金用途。
    pub enum CashPurposeV2 {
        Seller => "seller",
        Fee => "fee",
        Carrier => "carrier",
        Refund => "refund",
        Retained => "retained",
    }
}

string_enum! {
    /// 阻断类别。
    pub enum BlockerKindV2 {
        /// 本 UID 现金 opening 阻断。
        OpeningUidBlock => "opening_uid_block",
        /// 相反付款仍然开放。
        OppositePaymentOpen => "opposite_payment_open",
        /// 资金边界不明。
        FundingBoundary => "funding_boundary",
        /// 存在结果未知的外写。
        UnknownExternalWrite => "unknown_external_write",
    }
}

string_enum! {
    /// Sale 封闭事实的种类。
    pub enum SaleClosureKindV2 {
        /// 买家从未付款、从未确领，购买被取消。
        CancelledUnpaid => "cancelled_unpaid",
        /// 已付款但退款已由资金写端转换。
        RefundClosed => "refund_closed",
    }
}

/// 键必须出现；值可以为 null，非空值是正的安全整数。
fn required_option_positive<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Positive(#[serde(deserialize_with = "positive_version")] i64);

    Option::<Positive>::deserialize(deserializer).map(|value| value.map(|value| value.0))
}

/// 序列化前复验可空的正安全整数。
fn serialize_option_positive<S: serde::Serializer>(
    value: &Option<i64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => serialize_positive_version(value, serializer),
        None => serializer.serialize_none(),
    }
}

json_object! {
    ()
    /// 退件接管条目的资产腿，与订单处置表单要填的消费、处置 ID。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ReturnEvidenceV2 {
        pub leg: ReturnLegV2,
        /// 退件消费 ID；未消费时为 null。原件腿的是处置动作 `refund_returned` 的依据。
        #[serde(deserialize_with = "optional_uuid")] pub consumption_id: Option<Uuid>,
        /// 退回处置 ID；未处置时为 null。处置动作 `cancel_unpaid` 与 `retain_entitlement` 的依据。
        #[serde(deserialize_with = "optional_uuid")] pub disposition_id: Option<Uuid>,
    }
}

/// 未请求时省略；出现时必须是对象，不接受 null。
fn present_return_evidence<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ReturnEvidenceV2>, D::Error> {
    ReturnEvidenceV2::deserialize(deserializer).map(Some)
}

json_object! {
    (tag = "kind", rename_all = "snake_case")
    /// 订单证据条目。只含 ID、阶段、金额、摘要与时刻，不含预约码、装备 key 与原信正文。
    #[derive(Debug, Clone, PartialEq)]
    pub enum OrderEvidenceItemV2 {
        Round {
            #[serde(deserialize_with = "uuid")] round_id: Uuid,
            #[serde(deserialize_with = "positive_version", serialize_with = "serialize_positive_version")]
            round_number: i64,
            leg: EvidenceLegV2,
            delivery_stage: DeliveryStageV2,
            #[serde(deserialize_with = "timestamp")] created_at: Timestamp,
        },
        /// 派发尝试及其 fence。
        Attempt {
            #[serde(deserialize_with = "uuid")] attempt_id: Uuid,
            #[serde(deserialize_with = "uuid")] round_id: Uuid,
            #[serde(deserialize_with = "positive_version", serialize_with = "serialize_positive_version")]
            fence: i64,
            write_started: bool,
            delivery_stage: DeliveryStageV2,
        },
        ReturnTake {
            #[serde(deserialize_with = "uuid")] intake_id: Uuid,
            #[serde(deserialize_with = "uuid")] work_id: Uuid,
            #[serde(deserialize_with = "uuid")] original_round_id: Uuid,
            #[serde(deserialize_with = "required_option_positive", serialize_with = "serialize_option_positive")]
            fence: Option<i64>,
            state: ReturnTakeStateV2,
            /// 只在请求带 `include=return_evidence` 时输出；缺省响应保持已发布的字段集合。
            #[serde(
                default,
                skip_serializing_if = "Option::is_none",
                deserialize_with = "present_return_evidence"
            )]
            return_evidence: Option<ReturnEvidenceV2>,
        },
        /// 远端观察及其结论。
        Observation {
            #[serde(deserialize_with = "uuid")] observation_id: Uuid,
            category: ObservationCategoryV2,
            conclusion: ObservationConclusionV2,
            #[serde(deserialize_with = "sha256_hex")] digest: String,
            #[serde(deserialize_with = "timestamp")] observed_at: Timestamp,
        },
        CashUse {
            purpose: CashPurposeV2,
            state: LegStageV2,
            amount: i64,
        },
        Blocker {
            blocker: BlockerKindV2,
            #[serde(deserialize_with = "timestamp")] since: Timestamp,
            resolved: bool,
        },
        /// Sale 封闭事实（恢复段）。
        Closure {
            closure_kind: SaleClosureKindV2,
            #[serde(deserialize_with = "timestamp")] closed_at: Timestamp,
        },
        /// Admin 处置记录（恢复段）。
        Resolution {
            #[serde(deserialize_with = "uuid")] resolution_id: Uuid,
            action: OrderResolveActionV2,
            #[serde(deserialize_with = "uuid")] evidence_id: Uuid,
            #[serde(deserialize_with = "timestamp")] resolved_at: Timestamp,
        },
        /// Admin 排入的复核工作（恢复段）。
        Recheck {
            #[serde(deserialize_with = "uuid")] work_id: Uuid,
            #[serde(deserialize_with = "timestamp")] requested_at: Timestamp,
        },
    } => validate
}

impl OrderEvidenceItemV2 {
    fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Attempt { write_started, delivery_stage, .. } => {
                // 起写事实先于 POST：未起写只能是 prepared，起写后不得回到未开始。
                let started_stage = !matches!(
                    delivery_stage,
                    DeliveryStageV2::NotStarted | DeliveryStageV2::Prepared
                );
                if *write_started != started_stage {
                    return Err("尝试的起写标记与交割阶段不一致");
                }
            }
            Self::ReturnTake { fence, state, return_evidence, .. } => {
                if fence.is_none() != (*state == ReturnTakeStateV2::Pending) {
                    return Err("退件接管只有未起写时才没有 fence");
                }
                if let Some(evidence) = return_evidence {
                    let consumed = evidence.consumption_id.is_some();
                    if consumed != (*state == ReturnTakeStateV2::Consumed)
                        || (evidence.disposition_id.is_some() && !consumed)
                    {
                        return Err("退件接管的消费或处置 ID 与状态不一致");
                    }
                }
            }
            Self::CashUse { state, amount, .. } => {
                if *state == LegStageV2::NotApplicable || !(0..=CASH_AMOUNT_MAX).contains(amount) {
                    return Err("现金用途的阶段或金额超出范围");
                }
            }
            Self::Round { .. }
            | Self::Observation { .. }
            | Self::Blocker { .. }
            | Self::Closure { .. }
            | Self::Resolution { .. }
            | Self::Recheck { .. } => {}
        }
        Ok(())
    }
}
