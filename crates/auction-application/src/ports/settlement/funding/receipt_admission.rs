//! COD 实收资金化准入：同账号 Sent 收据、冻结业务金额与付款边界。
//!
//! 存储层按既有锁序投影成本结构；本模块只做纯判定，数据库查询仍是不可绕过的最后约束。
//!
//! 付款边界（`sending_at > 付款来源建立时间`）作为显式阻断项返回而不是在 SQL 中过滤成“无行”，
//! 日志保持同一拒绝码，便于按 `safe_kind`/`stage` 直接定位“投递早于资金初始化/对账”的原因。
//! 边界取“无预留边界”：追加额度的对账来源若已为这笔付款登记收款预留（同一义务、派发、寄出时刻与
//! 面额），它的容量检查已把这笔面额从观察现金里扣出，不再充当这笔付款的边界；没有预留事实的付款
//! 仍以最近一次 opening 来源为边界（不变量 6）。

use auction_domain::{
    SETTLEMENT_PPM, SettlementId, SettlementLine, SettlementMode, SettlementObligationKind, World,
};
use auction_time::Timestamp;
use serde::Deserialize;
use uuid::Uuid;

use crate::ports::settlement::FundingCollectedReceipt;

/// 冻结载荷变量；缺省字段必须保持 `None` 才能与旧载荷逐字段相等。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodReceiptVariables {
    pub reference: String,
    pub amount: String,
    #[serde(default)]
    pub item_name: Option<String>,
    #[serde(default)]
    pub pricing_mode: Option<String>,
    #[serde(default)]
    pub hold_ppm: Option<String>,
    #[serde(default)]
    pub adjustment_ppm: Option<String>,
    #[serde(default)]
    pub winning_bid: Option<String>,
    #[serde(default)]
    pub adjusted_price: Option<String>,
    #[serde(default)]
    pub pool_credit: Option<String>,
    /// 正文展示的付款期限（UTC 秒精度）；载荷带该键时必须等于恢复记录的首寄期限 D0。
    #[serde(default)]
    pub payment_deadline: Option<String>,
}

/// 冻结载荷中的装备 secret 引用。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodReceiptSecretRef {
    pub kind: String,
    pub id: String,
}

/// 版本化发送载荷；未知键、缺键或类型变化都视为载荷不符。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodReceiptPayload {
    pub schema_version: u16,
    pub operation: String,
    pub world: String,
    pub template: String,
    pub variables: CodReceiptVariables,
    pub credits: i64,
    pub cod: i64,
    pub equipment_secret_refs: Vec<CodReceiptSecretRef>,
}

/// 投递结果元数据中与资金化相关的键；其余键不参与判定。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CodReceiptResultMetadata {
    pub proof: Option<String>,
    pub sent_verified: Option<bool>,
    pub settlement_obligation_id: Option<String>,
    pub operation: Option<String>,
    pub template: Option<String>,
    pub external_reference_proven: Option<bool>,
}

/// 已锁定的 COD 收据行投影；金额与明细来自冻结结算事实，不信任载荷自报数值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodReceiptSnapshot {
    pub obligation_kind: String,
    pub obligation_amount: i64,
    pub carrier_credit: i64,
    pub equipment_id: Uuid,
    pub equipment_name: String,
    /// 投递载荷本身是冻结的版本化 JSON 契约；业务比较先反序列化为 [`CodReceiptPayload`]。
    pub payload: serde_json::Value,
    pub recipient: String,
    pub result_metadata: CodReceiptResultMetadata,
    pub settlement_line: Option<SettlementLine>,
    pub settlement_mode: Option<String>,
    pub frozen_sent_proven: bool,
    pub sending_at: Option<Timestamp>,
    /// 本 UID 最近一次 opening 来源的建立时刻；只用来判断账户是否已有 opening 来源。
    pub funding_source_boundary: Option<Timestamp>,
    /// 无预留边界：没有为这笔付款的当前派发登记收款预留的 opening 来源中最晚的建立时刻。没有任何
    /// 预留事实时等于 `funding_source_boundary`。
    pub funding_uncovered_boundary: Option<Timestamp>,
    /// 付款义务所在恢复记录的首寄期限 D0（创建时刻加冻结策略版本的付款期限），与生成方取同一
    /// 来源；用于重建正文期限变量。重寄会重新起算恢复记录的当前期限，但冻结正文不变，不能用它。
    pub initial_payment_deadline_at: Option<Timestamp>,
}

/// 阻断项闭集；顺序即拒绝优先级，调用方取第一项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodReceiptBlocker {
    SentMissing,
    SnapshotInvalid,
    PaymentMismatch,
    BuyerMismatch,
    SentUidMismatch,
    SentWorldMismatch,
    CashUnexpected,
    CashMissing,
    CashWorldMismatch,
    CashUidMismatch,
    MailIdInvalid,
    OpeningSourceMissing,
    SendingTimeMissing,
    SendBeforeFundingBoundary,
    KindInvalid,
    CarrierInvalid,
    CodOverflow,
    AmountMismatch,
    BuyerNonpositive,
    RecipientMismatch,
    SubjectMismatch,
    PricingEndPriceMissing,
    PricingLineInvalid,
    PricingBuyerMismatch,
    PricingHoldInvalid,
    PricingModeInvalid,
    PricingPoolInvalid,
    PricingAdjustedOverflow,
    PayloadMismatch,
    OperationMismatch,
    TemplateMismatch,
    ReferenceUnproven,
    SentProofUnproven,
}

/// 期望载荷；与冻结载荷逐字段比较，不做宽松归一化。
struct ExpectedPayload {
    template: &'static str,
    variables: CodReceiptVariables,
    credits: i64,
    cod: i64,
    equipment_secret_refs: Vec<CodReceiptSecretRef>,
}

/// 证据身份与账号绑定判定；数据库时钟时效另由存储层在同一事务内复核。
pub fn evaluate_cod_receipt_evidence(
    receipt: &FundingCollectedReceipt<'_>,
    payment: Uuid,
    buyer: i64,
    account_uid: &str,
    records_only: bool,
) -> Result<(), CodReceiptBlocker> {
    let evidence = receipt.evidence;
    let Some(sent) = evidence.sent_collection.as_ref() else {
        return Err(CodReceiptBlocker::SentMissing);
    };
    if !evidence.validate() {
        return Err(CodReceiptBlocker::SnapshotInvalid);
    }
    if receipt.payment_obligation_id != payment {
        return Err(CodReceiptBlocker::PaymentMismatch);
    }
    if receipt.buyer_credits != buyer {
        return Err(CodReceiptBlocker::BuyerMismatch);
    }
    if sent.binding.authenticated_uid != account_uid {
        return Err(CodReceiptBlocker::SentUidMismatch);
    }
    if sent.binding.world != World::Main {
        return Err(CodReceiptBlocker::SentWorldMismatch);
    }
    let cash = evidence.main_cash.as_ref();
    if records_only {
        if cash.is_some() {
            return Err(CodReceiptBlocker::CashUnexpected);
        }
    } else {
        let cash = cash.ok_or(CodReceiptBlocker::CashMissing)?;
        if cash.binding.world != World::Main {
            return Err(CodReceiptBlocker::CashWorldMismatch);
        }
        if cash.binding.authenticated_uid != account_uid {
            return Err(CodReceiptBlocker::CashUidMismatch);
        }
    }
    if !crate::ports::settlement::valid_external_positive_id(&sent.external_mail_id) {
        return Err(CodReceiptBlocker::MailIdInvalid);
    }
    Ok(())
}

impl CodReceiptSnapshot {
    /// 完整纯判定：先证据身份，再行内业务事实。
    pub fn evaluate(
        &self,
        receipt: &FundingCollectedReceipt<'_>,
        payment: Uuid,
        buyer: i64,
        account_uid: &str,
        records_only: bool,
    ) -> Result<(), CodReceiptBlocker> {
        let Some(sent) = receipt.evidence.sent_collection.as_ref() else {
            return Err(CodReceiptBlocker::SentMissing);
        };
        evaluate_cod_receipt_evidence(receipt, payment, buyer, account_uid, records_only)?;
        self.evaluate_row(payment, &sent.recipient, &sent.subject, buyer)
    }

    /// 行内业务判定；调用方须已通过证据身份与数据库时钟时效校验。
    pub fn evaluate_row(
        &self,
        payment: Uuid,
        sent_recipient: &str,
        sent_subject: &str,
        buyer: i64,
    ) -> Result<(), CodReceiptBlocker> {
        let sending_at = self.sending_at.ok_or(CodReceiptBlocker::SendingTimeMissing)?;
        self.funding_source_boundary.ok_or(CodReceiptBlocker::OpeningSourceMissing)?;
        // 全部 opening 来源都登记了这笔付款的预留（含开户来源）不是代码会写出的状态：失败关闭。
        let boundary =
            self.funding_uncovered_boundary.ok_or(CodReceiptBlocker::OpeningSourceMissing)?;
        if sending_at <= boundary {
            return Err(CodReceiptBlocker::SendBeforeFundingBoundary);
        }
        let (kind, template) = match self.obligation_kind.as_str() {
            "winner_equipment_cod" if self.carrier_credit == 0 => {
                (SettlementObligationKind::WinnerEquipmentCod, "settlement_winner_equipment_cod")
            }
            "winner_payment_carrier_cod" if self.carrier_credit == 1 => {
                (SettlementObligationKind::WinnerPaymentCarrierCod, "settlement_payment_carrier")
            }
            "winner_equipment_cod" | "winner_payment_carrier_cod" => {
                return Err(CodReceiptBlocker::CarrierInvalid);
            }
            _ => return Err(CodReceiptBlocker::KindInvalid),
        };
        let cod = buyer.checked_add(self.carrier_credit).ok_or(CodReceiptBlocker::CodOverflow)?;
        if self.obligation_amount != buyer {
            return Err(CodReceiptBlocker::AmountMismatch);
        }
        if buyer <= 0 {
            return Err(CodReceiptBlocker::BuyerNonpositive);
        }
        // HV 玩家名大小写不敏感；冻结载荷仍在下方按原文逐字核对。
        if !self.recipient.eq_ignore_ascii_case(sent_recipient) {
            return Err(CodReceiptBlocker::RecipientMismatch);
        }
        if crate::ports::settlement::canonical_settlement_fulfillment_subject(
            kind,
            SettlementId::from_uuid(payment),
        )
        .as_deref()
            != Some(sent_subject)
        {
            return Err(CodReceiptBlocker::SubjectMismatch);
        }
        let expected = self.expected_payload(template, payment, buyer, cod)?;
        let payload: CodReceiptPayload = serde_json::from_value(self.payload.clone())
            .ok()
            .ok_or(CodReceiptBlocker::PayloadMismatch)?;
        if payload.schema_version != 1
            || payload.operation != "send"
            || payload.world != "main"
            || payload.template != expected.template
            || payload.credits != expected.credits
            || payload.cod != expected.cod
            || payload.variables != expected.variables
            || payload.equipment_secret_refs != expected.equipment_secret_refs
        {
            return Err(CodReceiptBlocker::PayloadMismatch);
        }
        let metadata = &self.result_metadata;
        if metadata.operation.as_deref() != Some("send") {
            return Err(CodReceiptBlocker::OperationMismatch);
        }
        if metadata.template.as_deref() != Some(template) {
            return Err(CodReceiptBlocker::TemplateMismatch);
        }
        if metadata.external_reference_proven != Some(true) {
            return Err(CodReceiptBlocker::ReferenceUnproven);
        }
        // 恢复证明必须关联不可变发送尝试及唯一 MID，不能只凭 proof 标签资金化。
        let exact = (metadata.proof.as_deref() == Some("sent_exact_payload_v1")
            && metadata.sent_verified == Some(true)
            && metadata.settlement_obligation_id.as_deref() == Some(payment.to_string().as_str()))
            || self.frozen_sent_proven;
        if !exact {
            return Err(CodReceiptBlocker::SentProofUnproven);
        }
        Ok(())
    }

    /// 由冻结结算事实重建期望变量；缺列、越界或与买方金额不符都失败关闭。
    fn expected_payload(
        &self,
        template: &'static str,
        payment: Uuid,
        buyer: i64,
        cod: i64,
    ) -> Result<ExpectedPayload, CodReceiptBlocker> {
        let mut variables = CodReceiptVariables {
            reference: payment.to_string(),
            amount: cod.to_string(),
            item_name: None,
            pricing_mode: None,
            hold_ppm: None,
            adjustment_ppm: None,
            winning_bid: None,
            adjusted_price: None,
            pool_credit: None,
            payment_deadline: None,
        };
        let equipment_secret_refs = if self.carrier_credit == 0 {
            variables.item_name = Some(self.equipment_name.clone());
            self.apply_pricing(&mut variables, buyer)?;
            vec![CodReceiptSecretRef {
                kind: "auction_equipment_key".to_owned(),
                id: self.equipment_id.to_string(),
            }]
        } else {
            // 载体付款正文后来才写明装备名：带该键的载荷必须等于冻结装备名，旧两变量载荷不带。
            // 生成方只会在写明装备名的同时写期限，只有期限没有装备名的组合不是已发布形状。
            if self.payload_has_variable("item_name") {
                variables.item_name = Some(self.equipment_name.clone());
            } else if self.payload_has_variable("payment_deadline") {
                return Err(CodReceiptBlocker::PayloadMismatch);
            }
            Vec::new()
        };
        variables.payment_deadline = self.expected_payment_deadline()?;
        Ok(ExpectedPayload {
            template,
            variables,
            credits: self.carrier_credit,
            cod,
            equipment_secret_refs,
        })
    }

    /// 新明细变量只从同一事务的冻结结算事实重建；旧三变量载荷保持原证明。
    fn apply_pricing(
        &self,
        variables: &mut CodReceiptVariables,
        buyer: i64,
    ) -> Result<(), CodReceiptBlocker> {
        let legacy = variables.item_name.is_some()
            && variables.pricing_mode.is_none()
            && variables.hold_ppm.is_none()
            && variables.adjustment_ppm.is_none()
            && variables.winning_bid.is_none()
            && variables.adjusted_price.is_none()
            && variables.pool_credit.is_none()
            && self.payload_variables_are_legacy();
        if legacy {
            return Ok(());
        }
        let line =
            self.settlement_line.as_ref().ok_or(CodReceiptBlocker::PricingEndPriceMissing)?;
        let hold_ppm = line.hold_ppm;
        let adjustment_ppm = line.adjustment_ppm;
        if line.buyer_amount.value() != buyer {
            return Err(CodReceiptBlocker::PricingBuyerMismatch);
        }
        if !(0..=SETTLEMENT_PPM).contains(&hold_ppm) {
            return Err(CodReceiptBlocker::PricingHoldInvalid);
        }
        let mode =
            SettlementMode::from_name(self.settlement_mode.as_deref().unwrap_or("hold_curve_v1"))
                .ok_or(CodReceiptBlocker::PricingModeInvalid)?;
        line.validate_for_mode(mode).ok().ok_or(CodReceiptBlocker::PricingLineInvalid)?;
        if mode == SettlementMode::HoldCurveV2 {
            variables.pricing_mode = Some("hold_curve_v2".to_owned());
        }
        variables.hold_ppm = Some(hold_ppm.to_string());
        variables.adjustment_ppm = Some(adjustment_ppm.to_string());
        variables.winning_bid = Some(line.end_price.value().to_string());
        let pool_credit =
            line.buyer_pool_credit().ok().ok_or(CodReceiptBlocker::PricingPoolInvalid)?;
        let adjusted_price = buyer
            .checked_add(pool_credit.value())
            .ok_or(CodReceiptBlocker::PricingAdjustedOverflow)?;
        variables.adjusted_price = Some(adjusted_price.to_string());
        variables.pool_credit = Some(pool_credit.value().to_string());
        Ok(())
    }

    /// 只有原三个变量键才允许省略新明细；完整载荷等值校验仍拒绝缺项、未知项与数值漂移。旧三
    /// 变量形状早于正文期限，带期限的不算旧形状，按价格明细重建后判为不符。
    fn payload_variables_are_legacy(&self) -> bool {
        !self.payload_has_variable("payment_deadline")
            && serde_json::from_value::<CodReceiptVariables>(self.payload_variables_value())
                .is_ok_and(|variables| {
                    variables.item_name.is_some()
                        && variables.pricing_mode.is_none()
                        && variables.hold_ppm.is_none()
                        && variables.adjustment_ppm.is_none()
                        && variables.winning_bid.is_none()
                        && variables.adjusted_price.is_none()
                        && variables.pool_credit.is_none()
                })
    }

    fn payload_variables_value(&self) -> serde_json::Value {
        self.payload.get("variables").cloned().unwrap_or(serde_json::Value::Null)
    }

    /// 付款期限只是正文展示：载荷带该键时，期望值用生成方同一格式化函数由首寄期限 D0 重建，
    /// 恢复记录缺 D0 即失败关闭；不带该键的是期限写入正文之前生成的旧载荷，按原形状比较。
    /// 重寄后的当前期限不参与：重寄沿用首次冻结的载荷，用当前期限会把已付款的重寄 COD 拒之门外。
    fn expected_payment_deadline(&self) -> Result<Option<String>, CodReceiptBlocker> {
        if !self.payload_has_variable("payment_deadline") {
            return Ok(None);
        }
        self.initial_payment_deadline_at
            .map(|deadline| Some(crate::services::public::format_deadline(deadline)))
            .ok_or(CodReceiptBlocker::PayloadMismatch)
    }

    fn payload_has_variable(&self, key: &str) -> bool {
        self.payload
            .get("variables")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|variables| variables.contains_key(key))
    }
}
