//! 人工 Sent 证明的准入规则：两种互斥准入（发送结果未知、Admin 对账失败后更正）与
//! 冻结身份/时间窗/资金占用检查。
//!
//! 存储层按固定锁序读取并投影成本结构；本模块只做纯判定，不访问数据库、不写日志。
//! 阻断项文案是 CLI 与运维契约，不能被静默改写。

use std::fmt;

use auction_time::Timestamp;
use serde::Deserialize;
use uuid::Uuid;

use crate::ports::delivery::{
    DeliverySendExpectation, ManualSentEvidence, SentObservedAttachments,
};

/// 冻结载荷的装备 secret 引用。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentSecretRef {
    pub kind: String,
    pub id: Uuid,
}

/// 冻结载荷变量；未列出的键不参与判定，形状由投递创建侧与数据库约束固定。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentPayloadVariables {
    #[serde(default)]
    pub reference: Option<Uuid>,
    #[serde(default)]
    pub amount: Option<String>,
    #[serde(default)]
    pub item_name: Option<String>,
}

/// 冻结投递载荷。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentPayload {
    pub schema_version: u16,
    pub operation: String,
    pub world: String,
    pub template: String,
    pub variables: SentPayloadVariables,
    pub credits: i64,
    pub cod: i64,
    pub equipment_secret_refs: Vec<SentSecretRef>,
}

/// 投递结果元数据中与准入相关的键。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentResultMetadata {
    pub write_started: Option<bool>,
    pub retired: Option<bool>,
    pub resolution: Option<String>,
}

/// 待确认投递的冻结事实。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SentDelivery {
    pub id: Uuid,
    pub status: String,
    pub failure_code: Option<String>,
    pub fencing_version: i64,
    pub origin_kind: String,
    pub external_reference: Option<String>,
    pub lease_token: Option<String>,
    pub lease_expires_at: Option<Timestamp>,
    pub recipient: String,
    pub command_id: Uuid,
    pub request_digest: Option<String>,
    pub activation_command_id: Option<Uuid>,
    pub activation_request_digest: Option<String>,
    pub sending_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
    pub activated_at: Option<Timestamp>,
    pub result_metadata: SentResultMetadata,
    /// 只有结算发送邮件的载荷形状能投影成 [`SentPayload`]；提醒、账号回信等其他投递的载荷
    /// 形状不同，投影为 `None`，由 [`SentAdmissionBlocker::UnsupportedDeliveryScope`] 失败关闭，
    /// 而不是让预览与确认以反序列化错误中止。
    #[serde(deserialize_with = "settlement_payload")]
    pub payload: Option<SentPayload>,
}

impl fmt::Debug for SentDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentDelivery")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("fencing_version", &self.fencing_version)
            .field("origin_kind", &self.origin_kind)
            .field("lease_token", &self.lease_token.as_ref().map(|_| "[REDACTED]"))
            .field("recipient", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// 宽松投影冻结载荷：形状不符时返回 `None`，准入判定据此给出闭集阻断项。
fn settlement_payload<'de, D>(deserializer: D) -> Result<Option<SentPayload>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// 原结算义务的冻结身份与金额。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SentObligation {
    pub id: Uuid,
    pub lot_id: Uuid,
    pub auction_id: Uuid,
    pub equipment_id: Uuid,
    pub world_id: String,
    pub obligation_kind: String,
    pub business_state: String,
    pub amount: i64,
    pub carrier_credit: i32,
    pub recipient_user_id: Option<String>,
    pub recipient_game_identity: Option<String>,
    pub prerequisite_obligation_id: Option<Uuid>,
}

impl fmt::Debug for SentObligation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentObligation")
            .field("id", &self.id)
            .field("obligation_kind", &self.obligation_kind)
            .field(
                "recipient_game_identity",
                &self.recipient_game_identity.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
}

/// 原义务的履约状态；两种准入只接受各自的状态组合。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SentFulfillment {
    pub execution_state: String,
    pub last_error_code: Option<String>,
    pub delivery_id: Option<Uuid>,
    pub delivery_operation: String,
    pub dispatch_world: String,
    pub claim_token: Option<String>,
    pub claim_expires_at: Option<Timestamp>,
    pub proof_kind: Option<String>,
    pub proof_reference: Option<String>,
    pub proof_digest: Option<String>,
    pub proof_observed_at: Option<Timestamp>,
    pub prepare_command_id: Option<Uuid>,
    pub prepare_request_digest: Option<String>,
    pub activate_command_id: Option<Uuid>,
    pub activate_request_digest: Option<String>,
}

impl fmt::Debug for SentFulfillment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentFulfillment")
            .field("execution_state", &self.execution_state)
            .field("delivery_id", &self.delivery_id)
            .field("claim_token", &self.claim_token.as_ref().map(|_| "[REDACTED]"))
            .finish_non_exhaustive()
    }
}

/// 恢复 case 的并存处置。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SentRecovery {
    pub stage: Option<String>,
    pub resolution: Option<String>,
    pub blocking_code: Option<String>,
    pub manual_reconcile_delivery_id: Option<Uuid>,
    pub claim_token: Option<String>,
}

impl fmt::Debug for SentRecovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentRecovery")
            .field("stage", &self.stage)
            .field("claim_token", &self.claim_token.as_ref().map(|_| "[REDACTED]"))
            .finish_non_exhaustive()
    }
}

/// Admin 失败对账命令的结果 fence；只用于确认“失败结论之后投递再无变化”。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentAdminFailure {
    pub command_id: Uuid,
    pub command_kind: String,
    pub status: Option<String>,
    pub fencing_version: Option<i64>,
    pub failure_code: Option<String>,
}

/// 卖方现金的未知占用及其原始收款 lot。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SentFundingAllocation {
    pub id: Uuid,
    pub uid: String,
    pub lot_id: Uuid,
    pub obligation_id: Uuid,
    pub delivery_id: Uuid,
    pub purpose: String,
    pub state: String,
    pub amount: i64,
}

impl fmt::Debug for SentFundingAllocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentFundingAllocation")
            .field("id", &self.id)
            .field("uid", &"[REDACTED]")
            .field("purpose", &self.purpose)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SentFundingLot {
    pub lot_id: Uuid,
    pub uid: String,
    pub source_kind: String,
    pub disposition: String,
    pub payment_obligation_id: Option<Uuid>,
}

impl fmt::Debug for SentFundingLot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentFundingLot")
            .field("lot_id", &self.lot_id)
            .field("uid", &"[REDACTED]")
            .field("source_kind", &self.source_kind)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentLot {
    pub auction_id: Uuid,
    pub equipment_id: Uuid,
}

/// 原义务装备行的投影；`id` 与义务的 `equipment_id` 绑定，`name` 是货款正文写明装备名时的
/// 唯一期望来源。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentEquipment {
    pub id: Uuid,
    pub world_id: String,
    pub external_equipment_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentSettlement {
    pub buyer_amount: i64,
    pub seller_amount: i64,
}

/// 冻结凭据的当前状态与版本；只保留独占判定需要的字段。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SentCredential {
    pub id: Option<Uuid>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub scope: Option<String>,
    pub version: Option<i64>,
}

/// 资金账户的最小投影。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SentFundingAccount {
    pub uid: String,
    pub status: String,
}

impl fmt::Debug for SentFundingAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentFundingAccount")
            .field("uid", &"[REDACTED]")
            .field("status", &self.status)
            .finish()
    }
}

/// 已按锁序读取的人工 Sent 准入快照。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SentAdmissionSnapshot {
    pub delivery: SentDelivery,
    pub obligation: Option<SentObligation>,
    pub fulfillment: Option<SentFulfillment>,
    pub recovery: Option<SentRecovery>,
    pub admin_failure: Option<SentAdminFailure>,
    pub funding_allocation: Option<SentFundingAllocation>,
    pub funding_lot: Option<SentFundingLot>,
    pub lot: Option<SentLot>,
    pub equipment: Option<SentEquipment>,
    pub settlement: Option<SentSettlement>,
    pub credential: Option<SentCredential>,
    pub accounts: Vec<SentFundingAccount>,
    pub player_name: Option<String>,
    pub cash_reservation: bool,
    pub prior_unbound: bool,
    pub conflict: bool,
    pub sending_fencing_version: i64,
    /// 由 `delivery_current_send_attempt` 冻结的期待；缺失时失败关闭。
    pub expectation: Option<DeliverySendExpectation>,
    /// 存储层从本次所选的 Worker 观察提取，不能由请求填入。
    #[serde(skip)]
    pub observed_attachments: SentObservedAttachments,
}

impl fmt::Debug for SentAdmissionSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentAdmissionSnapshot")
            .field("delivery", &self.delivery)
            .field("obligation", &self.obligation)
            .field("fulfillment", &self.fulfillment)
            .field("recovery", &self.recovery)
            .field("funding_allocation", &self.funding_allocation)
            .field("funding_lot", &self.funding_lot)
            .field("accounts", &self.accounts)
            .field("player_name", &self.player_name.as_ref().map(|_| "[REDACTED]"))
            .field("expectation", &self.expectation.as_ref().map(|_| "[REDACTED]"))
            .finish_non_exhaustive()
    }
}

/// 准入阻断项闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentAdmissionBlocker {
    UnsupportedDeliveryScope,
    RequiresUnclaimedWriteUnknownOrAdminFailure,
    FulfillmentIdentityOrClaimConflict,
    ConflictingRecoveryDisposition,
    ExistingBindingRetirementOrConflictingAttempt,
    RequiresUniqueReadySenderFundingAccount,
    SenderPlayerNameMismatch,
    FrozenCredentialRetiredOrChanged,
    SentMinuteOutsideFrozenWindow,
    RequiresExactUnknownSellerReservation,
    FrozenIdentityBodyMoneyOrAssetsMismatch,
    MissingObservedEquipmentIds,
    ObservedEquipmentIdsMismatch,
}

impl SentAdmissionBlocker {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedDeliveryScope => "unsupported_delivery_scope",
            Self::RequiresUnclaimedWriteUnknownOrAdminFailure => {
                "requires_unclaimed_write_unknown_or_admin_failure"
            }
            Self::FulfillmentIdentityOrClaimConflict => "fulfillment_identity_or_claim_conflict",
            Self::ConflictingRecoveryDisposition => "conflicting_recovery_disposition",
            Self::ExistingBindingRetirementOrConflictingAttempt => {
                "existing_binding_retirement_or_conflicting_attempt"
            }
            Self::RequiresUniqueReadySenderFundingAccount => {
                "requires_unique_ready_sender_funding_account"
            }
            Self::SenderPlayerNameMismatch => "sender_player_name_mismatch",
            Self::FrozenCredentialRetiredOrChanged => "frozen_credential_retired_or_changed",
            Self::SentMinuteOutsideFrozenWindow => "sent_minute_outside_frozen_window",
            Self::RequiresExactUnknownSellerReservation => {
                "requires_exact_unknown_seller_reservation"
            }
            Self::FrozenIdentityBodyMoneyOrAssetsMismatch => {
                "frozen_identity_body_money_or_assets_mismatch"
            }
            Self::MissingObservedEquipmentIds => "missing_observed_equipment_ids",
            Self::ObservedEquipmentIdsMismatch => "observed_equipment_ids_mismatch",
        }
    }
}

/// 准入结论；预览与提交事务共用同一判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentAdmission {
    pub eligible: bool,
    pub blockers: Vec<SentAdmissionBlocker>,
    pub expected_fencing_version: i64,
    pub requires_attempt_history_acceptance: bool,
    pub prior_unbound_attempts: bool,
    pub sent_before_current_attempt: bool,
    pub corrects_admin_failure: bool,
}

pub(super) fn check(
    blockers: &mut Vec<SentAdmissionBlocker>,
    condition: bool,
    blocker: SentAdmissionBlocker,
) {
    if !condition {
        blockers.push(blocker);
    }
}

impl SentAdmissionSnapshot {
    /// 计算准入结论；同一快照、证据与事务读取时刻的结论唯一。
    pub fn evaluate(&self, evidence: &ManualSentEvidence, now: Timestamp) -> SentAdmission {
        let delivery = &self.delivery;
        let admin_failed = self.current_admin_failure();
        // 被判失败的邮件可能早于当前冻结尝试；早于当前尝试即须显式接受旧尝试关联。
        let sent_before_current_attempt = admin_failed
            && delivery.sending_at.is_some_and(|start| {
                evidence
                    .sent_minute
                    .checked_add_signed(auction_time::Duration::minutes(1))
                    .is_none_or(|upper| upper <= start)
            });
        let mut blockers = self.delivery_blockers(admin_failed);
        check(
            &mut blockers,
            self.accounts.len() == 1
                && self.accounts.first().is_some_and(|account| {
                    account.uid == evidence.sender_uid && account.status == "ready"
                }),
            SentAdmissionBlocker::RequiresUniqueReadySenderFundingAccount,
        );
        check(
            &mut blockers,
            // 冻结凭据没有预期玩家名时无法核对发件人身份，按失败关闭处理（与退件领取同一口径）。
            self.player_name.as_ref().is_some_and(|name| *name == evidence.sender_name),
            SentAdmissionBlocker::SenderPlayerNameMismatch,
        );
        check(
            &mut blockers,
            self.frozen_credential_matches(),
            SentAdmissionBlocker::FrozenCredentialRetiredOrChanged,
        );
        check(
            &mut blockers,
            self.sent_window(admin_failed).is_some_and(|(start, end)| {
                evidence.sent_minute <= end
                    && (if admin_failed {
                        evidence.sent_minute >= start
                    } else {
                        evidence
                            .sent_minute
                            .checked_add_signed(auction_time::Duration::minutes(1))
                            .is_some_and(|upper| upper > start)
                    })
                    && evidence.observed_at >= end
                    && evidence.observed_at <= now
            }),
            SentAdmissionBlocker::SentMinuteOutsideFrozenWindow,
        );
        if self.obligation.as_ref().is_some_and(|o| o.obligation_kind == "seller_payout") {
            // 只消除原始卖方支出的未知占用；正常税款等分配保留，不能因支持现金而豁免资金身份冲突。
            check(
                &mut blockers,
                self.seller_reservation_matches(evidence),
                SentAdmissionBlocker::RequiresExactUnknownSellerReservation,
            );
        }
        check(
            &mut blockers,
            self.frozen_identity_matches(evidence) && self.sending_fencing_version > 0,
            SentAdmissionBlocker::FrozenIdentityBodyMoneyOrAssetsMismatch,
        );
        if let Some(blocker) = self.expectation.as_ref().and_then(|expected| {
            self.observed_attachments.blocker(evidence, &expected.equipment_ids)
        }) {
            blockers.push(blocker);
        }
        SentAdmission {
            eligible: blockers.is_empty(),
            blockers,
            expected_fencing_version: delivery.fencing_version,
            requires_attempt_history_acceptance: self.prior_unbound || sent_before_current_attempt,
            prior_unbound_attempts: self.prior_unbound,
            sent_before_current_attempt,
            corrects_admin_failure: admin_failed,
        }
    }

    fn seller_reservation_matches(&self, evidence: &ManualSentEvidence) -> bool {
        let (Some(obligation), Some(allocation), Some(funded_lot)) =
            (&self.obligation, &self.funding_allocation, &self.funding_lot)
        else {
            return false;
        };
        allocation.uid == evidence.sender_uid
            && allocation.lot_id == obligation.lot_id
            && allocation.obligation_id == obligation.id
            && allocation.delivery_id == self.delivery.id
            && allocation.purpose == "seller"
            && allocation.state == "unknown"
            && allocation.amount > 0
            && allocation.amount == obligation.amount
            && self.cash_reservation
            && funded_lot.lot_id == obligation.lot_id
            && funded_lot.uid == evidence.sender_uid
            && funded_lot.source_kind == "collected"
            && funded_lot.disposition == "seller"
            && obligation.prerequisite_obligation_id.is_some()
            && funded_lot.payment_obligation_id == obligation.prerequisite_obligation_id
    }

    /// 冻结期待必须与证据的收件人、主题、正文摘要、金额与装备逐一一致。
    fn frozen_identity_matches(&self, evidence: &ManualSentEvidence) -> bool {
        let (Some(expected), Some(payload)) = (&self.expectation, &self.delivery.payload) else {
            return false;
        };
        let item_name = payload.variables.item_name.as_deref().unwrap_or("");
        if !evidence.matches_frozen(expected, item_name)
            || expected.credential.is_none()
            || expected.world_id != payload.world
            || expected.recipient != self.delivery.recipient
            || expected.credits != payload.credits
            || expected.cod != payload.cod
        {
            return false;
        }
        let (Some(obligation), Some(lot), Some(equipment), Some(settlement)) =
            (&self.obligation, &self.lot, &self.equipment, &self.settlement)
        else {
            return false;
        };
        match obligation.obligation_kind.as_str() {
            "seller_payout" => {
                // 货款正文后来写明装备名：带名称的载荷，期望值只取该义务对应装备行的名称，
                // 绝不复制待验证载荷里的名称；不带名称的是加入前的旧形状（不变量 6）。
                let item_name =
                    payload.variables.item_name.as_ref().map(|_| equipment.name.clone());
                expected.credits > 0
                    && expected.cod == 0
                    && expected.equipment_ids.is_empty()
                    && obligation.amount == expected.credits
                    && obligation.carrier_credit == 0
                    && obligation.recipient_user_id.is_none()
                    && obligation.recipient_game_identity.as_ref() == Some(&expected.recipient)
                    && lot.auction_id == obligation.auction_id
                    && lot.equipment_id == obligation.equipment_id
                    && equipment.id == obligation.equipment_id
                    && equipment.world_id == "main"
                    && settlement.seller_amount == obligation.amount
                    && *payload
                        == SentPayload {
                            schema_version: 1,
                            operation: "send".to_owned(),
                            world: "main".to_owned(),
                            template: "settlement_seller_payout".to_owned(),
                            variables: SentPayloadVariables {
                                reference: Some(obligation.id),
                                amount: Some(expected.credits.to_string()),
                                item_name,
                            },
                            credits: expected.credits,
                            cod: 0,
                            equipment_secret_refs: Vec::new(),
                        }
            }
            kind @ ("winner_equipment_cod" | "unsold_return" | "withdrawn_return") => {
                // 单件义务必须恰好期待一个 EID；多出的编号会随期待写入证据却不参与核对。
                let single_equipment = expected.equipment_ids.len() == 1
                    && expected
                        .equipment_ids
                        .first()
                        .is_some_and(|id| equipment.external_equipment_id == *id);
                let secret_ref = payload.equipment_secret_refs.as_slice()
                    == [SentSecretRef {
                        kind: "auction_equipment_key".to_owned(),
                        id: obligation.equipment_id,
                    }];
                let template_matches = match kind {
                    "winner_equipment_cod" => {
                        payload.template == "settlement_winner_equipment_cod"
                            && obligation.amount == expected.cod
                            && expected.credits == 0
                    }
                    _ => {
                        payload.template == "settlement_equipment_handoff"
                            && expected.cod == 0
                            && expected.credits == 0
                    }
                };
                let variable_shape_matches = payload.schema_version == 1
                    && payload.operation == "send"
                    && payload.variables.reference == Some(obligation.id)
                    && payload.variables.item_name.as_deref() == Some(equipment.name.as_str())
                    && if kind == "winner_equipment_cod" {
                        payload.variables.amount.as_deref()
                            == Some(expected.cod.to_string().as_str())
                    } else {
                        payload.variables.amount.is_none()
                    };
                single_equipment && secret_ref && template_matches && variable_shape_matches
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        SentAdmissionSnapshot, SentDelivery, SentFulfillment, SentFundingAccount,
        SentFundingAllocation, SentFundingLot, SentObligation, SentRecovery, SentResultMetadata,
    };
    use crate::ports::delivery::{DeliverySendExpectation, SentObservedAttachments};

    #[test]
    fn sent_admission_snapshot_debug_redacts_identities_uids_and_tokens() {
        let snapshot = SentAdmissionSnapshot {
            delivery: SentDelivery {
                id: Uuid::from_u128(1),
                status: "failed".to_owned(),
                failure_code: None,
                fencing_version: 1,
                origin_kind: "settlement".to_owned(),
                external_reference: None,
                lease_token: Some("lease-token-secret".to_owned()),
                lease_expires_at: None,
                recipient: "SecretRecipient".to_owned(),
                command_id: Uuid::from_u128(2),
                request_digest: None,
                activation_command_id: None,
                activation_request_digest: None,
                sending_at: None,
                completed_at: None,
                activated_at: None,
                result_metadata: SentResultMetadata {
                    write_started: None,
                    retired: None,
                    resolution: None,
                },
                payload: None,
            },
            obligation: Some(SentObligation {
                id: Uuid::from_u128(3),
                lot_id: Uuid::from_u128(4),
                auction_id: Uuid::from_u128(5),
                equipment_id: Uuid::from_u128(6),
                world_id: "main".to_owned(),
                obligation_kind: "seller_payout".to_owned(),
                business_state: "pending".to_owned(),
                amount: 100,
                carrier_credit: 0,
                recipient_user_id: None,
                recipient_game_identity: Some("SecretObligationIdentity".to_owned()),
                prerequisite_obligation_id: None,
            }),
            fulfillment: Some(SentFulfillment {
                execution_state: "enqueued".to_owned(),
                last_error_code: None,
                delivery_id: Some(Uuid::from_u128(1)),
                delivery_operation: "send".to_owned(),
                dispatch_world: "main".to_owned(),
                claim_token: Some("fulfillment-claim-secret".to_owned()),
                claim_expires_at: None,
                proof_kind: None,
                proof_reference: None,
                proof_digest: None,
                proof_observed_at: None,
                prepare_command_id: None,
                prepare_request_digest: None,
                activate_command_id: None,
                activate_request_digest: None,
            }),
            recovery: Some(SentRecovery {
                stage: None,
                resolution: None,
                blocking_code: None,
                manual_reconcile_delivery_id: None,
                claim_token: Some("recovery-claim-secret".to_owned()),
            }),
            admin_failure: None,
            funding_allocation: Some(SentFundingAllocation {
                id: Uuid::from_u128(7),
                uid: "111222333".to_owned(),
                lot_id: Uuid::from_u128(4),
                obligation_id: Uuid::from_u128(3),
                delivery_id: Uuid::from_u128(1),
                purpose: "seller".to_owned(),
                state: "unknown".to_owned(),
                amount: 100,
            }),
            funding_lot: Some(SentFundingLot {
                lot_id: Uuid::from_u128(4),
                uid: "444555666".to_owned(),
                source_kind: "collected".to_owned(),
                disposition: "seller".to_owned(),
                payment_obligation_id: None,
            }),
            lot: None,
            equipment: None,
            settlement: None,
            credential: None,
            accounts: vec![SentFundingAccount {
                uid: "777888999".to_owned(),
                status: "ready".to_owned(),
            }],
            player_name: Some("SecretPlayerAccountName".to_owned()),
            cash_reservation: false,
            prior_unbound: false,
            conflict: false,
            sending_fencing_version: 1,
            expectation: Some(DeliverySendExpectation {
                world_id: "main".to_owned(),
                recipient: "SecretExpectationRecipient".to_owned(),
                subject: "Settlement".to_owned(),
                body_digest: [9; 32],
                credits: 100,
                cod: 0,
                equipment_ids: Vec::new(),
                credential: None,
            }),
            observed_attachments: SentObservedAttachments::default(),
        };
        let text = format!("{snapshot:?}");
        for secret in [
            "lease-token-secret",
            "SecretRecipient",
            "SecretObligationIdentity",
            "fulfillment-claim-secret",
            "recovery-claim-secret",
            "111222333",
            "444555666",
            "777888999",
            "SecretPlayerAccountName",
            "SecretExpectationRecipient",
        ] {
            assert!(!text.contains(secret), "{secret} leaked in {text}");
        }
        assert!(text.contains("[REDACTED]"));
    }
}
