//! 资产对账与偿付能力报告的窄端口与稳定报告模型。
//!
//! 报告只读取数据库投影与只读外部观察：不领取工作项、不发送邮件、不转移余额或装备，
//! 也不授权任何资金/资产动作（`asset_actions_authorized` 恒为 false）。外部 Armory 观察
//! 采用与发送前库存证明相同的七类 organize 页面；未观察到的装备只表示“本轮未在 Armory
//! 看到”，不是装备丢失或可处置的结论。
//!
//! v2 报告把已成功寄出的资产按持久寄出事实单列为“在途”：装备不再计为缺失，已支出且寄出不晚于
//! 余额观察的货款与退款不再计入应付；寄出后履约转人工核对或失败的另列为“在途待核对”，不重新
//! 计入待付或应在 Armory。v1 报告没有这些字段，读取时按 0/空列表补齐，不重算历史报告。

use auction_domain::SettlementWorld;
use auction_time::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ports::core::ApplicationFuture;

/// 一次 Armory 只读观察；`complete` 为 false 时不参与差异结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetArmoryObservation {
    pub world: SettlementWorld,
    pub observed_at: Timestamp,
    /// 七个 organize 分类中观察到的外部装备 ID 并集；由观察方去重。
    pub equipment_ids: Vec<String>,
    /// 全部七类页面都通过结构校验时为 true；任一分类失败即 false。
    pub complete: bool,
    /// 固定失败码；不接受外部原始错误、URL 或 Cookie。
    pub failure_code: Option<&'static str>,
}

impl AssetArmoryObservation {
    /// 报告使用的稳定观察状态。
    pub const fn status(&self) -> &'static str {
        if self.complete { "observed" } else { "unavailable" }
    }

    /// 校验 ID 闭集与时间边界；不合法观察不得进入报告。
    #[must_use]
    pub fn validate(&self) -> bool {
        self.observed_at.timestamp_nanos_opt().is_some()
            && self.equipment_ids.len() <= 100_000
            && self
                .equipment_ids
                .iter()
                .all(|id| crate::ports::settlement::valid_external_positive_id(id))
            && self.equipment_ids.windows(2).all(|ids| ids[0] < ids[1])
            && (self.complete || self.failure_code.is_some())
            && self.failure_code.is_none_or(|code| code.len() <= 64)
    }
}

/// 单件应持装备的固定原因码；只暴露数据库业务标识。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustodyMissingSample {
    pub external_equipment_id: String,
    pub reason: String,
}

/// 一类在途装备的件数；原因只来自固定前缀加义务种类（如 `obligation_unsold_return`），在途待核对
/// 另加履约状态（如 `obligation_unsold_return_manual_reconcile`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustodyInTransitReason {
    pub reason: String,
    pub count: i64,
}

/// 一类在途待核对现金的笔数与金额；原因只来自固定前缀加义务种类与履约状态
/// （如 `obligation_seller_payout_manual_reconcile`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SolvencyInTransitReason {
    pub reason: String,
    pub count: i64,
    pub credits: i64,
}

/// 单个 world 的装备持有核对结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustodyWorldReport {
    pub world: String,
    /// `observed` 或 `unavailable`；不可用时计数保持 0 且不产生差异结论。
    pub observation: String,
    /// 应在 Armory 的装备件数；已成功寄出的在途与在途待核对装备不计入。
    pub expected_count: i64,
    pub observed_count: i64,
    pub missing_count: i64,
    /// 已寄出、等待收件人领取且本轮未在 Armory 观察到的装备件数（v2）；不计入缺失。
    #[serde(default)]
    pub in_transit_count: i64,
    /// 在途装备按原因类别的件数（v2），按原因排序；合计等于 `in_transit_count`。
    #[serde(default)]
    pub in_transit_reasons: Vec<CustodyInTransitReason>,
    /// 已成功寄出、但履约转 `manual_reconcile`/`failed` 待核对，且本轮未在 Armory 观察到的
    /// 装备件数（v2）：按寄出事实不计入缺失或应持，对应义务仍在履约人工核对中可见。
    #[serde(default)]
    pub in_transit_review_count: i64,
    /// 在途待核对装备按原因的件数（v2），按原因排序；合计等于 `in_transit_review_count`。
    #[serde(default)]
    pub in_transit_review_reasons: Vec<CustodyInTransitReason>,
    /// 数据库已知、但不属于当前拍卖相关应持集合的普通库存。
    pub stock_count: i64,
    /// 数据库未知、已确认属于个人装备的观察项；不参与拍卖对账差异。
    pub personal_count: i64,
    /// 保留字段；当前拍卖对账不再把未知个人装备视为异常，恒为 0。
    pub unexpected_count: i64,
    pub missing_samples: Vec<CustodyMissingSample>,
    pub unexpected_samples: Vec<String>,
    pub samples_truncated: bool,
    pub failure_code: Option<String>,
}

/// 装备持有核对报告；追加保存到 `audit_records`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustodyReconciliationReport {
    pub format: String,
    pub report_id: Uuid,
    pub database_name: String,
    pub completed_at: Timestamp,
    pub sample_limit_per_world: i64,
    pub complete: bool,
    pub consistent: bool,
    pub worlds: Vec<CustodyWorldReport>,
    pub failure_code: Option<String>,
    pub asset_actions_authorized: bool,
}

/// 单个 world 的偿付能力结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SolvencyWorldReport {
    pub world: String,
    /// 仍需由余额支付的卖方货款；v2 起不含下方的在途与在途待核对货款。已寄出、但寄出晚于余额
    /// 观察（或时刻缺失）的仍计入：观察到的余额可能还含这笔钱。
    pub pending_seller_payout_count: i64,
    pub pending_seller_payout_credits: i64,
    /// 仍需由余额支付的买方退款；口径同上。
    pub pending_refund_count: i64,
    pub pending_refund_credits: i64,
    /// 已寄出等待领取、资金分配已 `spent` 且寄出不晚于余额观察的卖方货款（v2）：观察到的余额
    /// 已扣除这笔 Credits，不计入应付。
    #[serde(default)]
    pub in_transit_seller_payout_count: i64,
    #[serde(default)]
    pub in_transit_seller_payout_credits: i64,
    /// 同口径的在途买方退款（v2）。
    #[serde(default)]
    pub in_transit_refund_count: i64,
    #[serde(default)]
    pub in_transit_refund_credits: i64,
    /// 同样已寄出、已支出且寄出不晚于余额观察，但履约转 `manual_reconcile`/`failed` 待核对的
    /// 货款与退款（v2）：按寄出事实不计入应付，对应义务仍在履约人工核对中可见。
    #[serde(default)]
    pub in_transit_review_count: i64,
    #[serde(default)]
    pub in_transit_review_credits: i64,
    /// 在途待核对现金按原因的笔数与金额（v2），按原因排序；合计等于上面两项。
    #[serde(default)]
    pub in_transit_review_reasons: Vec<SolvencyInTransitReason>,
    /// 结算退件领回后替原权利人代管的货款与退款（v3）：原权利人的应收不消失，按代管负债计入
    /// 所需余额，且不再计入上面的待付（二选一计数），也不归为 Bot 自有资金。
    #[serde(default)]
    pub custody_count: i64,
    #[serde(default)]
    pub custody_credits: i64,
    /// 余额观察早于本世界最近一次现金领回证明（v3）：观察到的余额尚不含领回的 Credits，结论
    /// 只能是 `unknown`，等下一次余额观察对齐后再判定。
    #[serde(default)]
    pub balance_before_take: bool,
    pub pending_outbound_mail_count: i64,
    pub postage_estimate_credits: i64,
    pub required_credits: i64,
    pub balance_credits: Option<i64>,
    pub balance_observed_at: Option<Timestamp>,
    pub balance_status: String,
    pub evidence_status: String,
    /// `sufficient`、`shortfall` 或 `unknown`；余额缺失/过期时不得声称足够。
    pub verdict: String,
    pub shortfall_credits: i64,
}

/// 偿付能力报告；只报告不改账，个人消费与 Bot 共用账号时不做余额漂移归因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SolvencyReport {
    pub format: String,
    pub report_id: Uuid,
    pub database_name: String,
    pub completed_at: Timestamp,
    /// 每条待发出站邮件的估算邮资；金额未核实前保持 0 并标记 `postage_rate_verified=false`。
    pub postage_rate_credits: i64,
    pub postage_rate_verified: bool,
    pub complete: bool,
    pub solvent: bool,
    pub worlds: Vec<SolvencyWorldReport>,
    pub failure_code: Option<String>,
    pub asset_actions_authorized: bool,
}

impl SolvencyReport {
    /// 所有 world 都有可判定余额且无缺口时为 solvent；未知余额不能当作足够。
    pub fn is_solvent(&self) -> bool {
        self.complete && self.worlds.iter().all(|world| world.verdict == "sufficient")
    }
}

/// 最近一份追加报告的安全摘要；仪表盘与告警只读取该投影。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AssetReportSummary {
    pub custody: Option<CustodyReconciliationReport>,
    pub solvency: Option<SolvencyReport>,
}

/// 数据库 owner：读取应持装备与负债投影，并把报告追加为审计事实。
pub trait AssetReconciliationStore: Send + Sync {
    fn reconcile_custody(
        &self,
        observations: Vec<AssetArmoryObservation>,
    ) -> ApplicationFuture<'_, CustodyReconciliationReport>;

    /// `balance_evidence_max_age_seconds` 必须来自当前有效的 recovery 配置；
    /// 报告不能用固定常量替代运行配置。
    fn report_solvency(
        &self,
        balance_evidence_max_age_seconds: u64,
    ) -> ApplicationFuture<'_, SolvencyReport>;

    /// 只读取最近追加的两类报告；缺失返回 None，不伪造空报告。
    fn latest_asset_reports(&self) -> ApplicationFuture<'_, AssetReportSummary>;
}

/// 只读 Armory 观察端口；实现必须使用既有只读凭据会话，不得执行资产动作。
pub trait AssetInventoryReader: Send + Sync {
    fn read_inventory(
        &self,
        world: SettlementWorld,
        observed_at: Timestamp,
    ) -> ApplicationFuture<'_, AssetArmoryObservation>;
}

/// 对账观察的 world 闭集；顺序参与报告字段顺序，必须稳定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReconciliationConfig {
    pub worlds: Vec<SettlementWorld>,
    /// 余额证据在报告时的最大可信年龄；必须与 Worker recovery 的有效配置一致。
    pub balance_evidence_max_age_seconds: u64,
}

impl AssetReconciliationConfig {
    /// 只接受 1–2 个不重复且按名称递增的 world，避免同一轮重复观察或随机顺序。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.worlds.is_empty()
            || self.worlds.len() > 2
            || self
                .worlds
                .iter()
                .any(|world| !matches!(world, SettlementWorld::Main | SettlementWorld::Isekai))
            || self.worlds.windows(2).any(|pair| pair[0].as_str() >= pair[1].as_str())
        {
            return Err("资产对账 world 配置无效");
        }
        if self.balance_evidence_max_age_seconds == 0
            || self.balance_evidence_max_age_seconds > 86_400
        {
            return Err("资产对账余额证据时效配置无效");
        }
        Ok(())
    }
}

/// 一次完整对账的执行结果；任一步失败都通过 `ApplicationError` 明确返回。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReconciliationOutcome {
    pub custody: CustodyReconciliationReport,
    pub solvency: SolvencyReport,
}

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;

    use super::{AssetArmoryObservation, SettlementWorld};

    // 不变量 6：不合法观察（乱序/重复 ID、超限、完整性与失败码矛盾）不得进入报告。
    #[test]
    fn armory_observation_validation_fails_closed() {
        let ok = AssetArmoryObservation {
            world: SettlementWorld::Main,
            observed_at: Timestamp::from_ymd_hms(2026, 11, 1, 0, 0, 0).expect("time"),
            equipment_ids: vec!["10".to_owned(), "11".to_owned()],
            complete: true,
            failure_code: None,
        };
        assert!(ok.validate());
        assert_eq!(ok.status(), "observed");
        let incomplete = AssetArmoryObservation { complete: false, ..ok.clone() };
        assert!(!incomplete.validate(), "incomplete without failure code");
        let failed = AssetArmoryObservation { failure_code: Some("page_invalid"), ..incomplete };
        assert!(failed.validate());
        assert_eq!(failed.status(), "unavailable");
        let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        for (label, bad) in [
            (
                "descending",
                AssetArmoryObservation { equipment_ids: ids(&["11", "10"]), ..ok.clone() },
            ),
            (
                "duplicate",
                AssetArmoryObservation { equipment_ids: ids(&["10", "10"]), ..ok.clone() },
            ),
            ("not numeric", AssetArmoryObservation { equipment_ids: ids(&["1x"]), ..ok.clone() }),
            (
                "over limit",
                AssetArmoryObservation {
                    equipment_ids: (1..=100_001).map(|id| id.to_string()).collect(),
                    ..ok.clone()
                },
            ),
            (
                "long failure code",
                AssetArmoryObservation { failure_code: Some("x".repeat(65).leak()), ..ok },
            ),
        ] {
            assert!(!bad.validate(), "{label}");
        }
    }
}
