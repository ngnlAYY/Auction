//! 预览的恢复动作段：未收口的恢复动作，以及在途收款 lot 上召回派生项的归类。
//!
//! 实收入不了账时付款履约停在 `enqueued`，付款违约随后建立召回；买家已付款时召回在写入前确定
//! 失败。召回动作只在付款入账后收口，入账又要求账户 `ready` 且额度足够，所以这些派生项与
//! `payment_collection_unclosed` 同属在途收款：与它一样只挡首次开户，不挡追加额度与零额复核，
//! 预留已由该 lot 的 COD 面额覆盖（追加额度时随该 lot 登记），不另加预留。归类只依据持久事实，不解析阻断字符串（不变量 6）。

use std::collections::{HashMap, HashSet};

use auction_application::settlement::FundingError;
use serde_json::Value;
use sqlx::Postgres;

use super::blockers::{BlockerClass, Blockers};
use crate::database::TrackedTransaction as Transaction;

pub(super) async fn query(tx: &mut Transaction<'_, Postgres>) -> Result<Value, FundingError> {
    super::array(
        tx,
        r#"SELECT COALESCE(jsonb_agg(to_jsonb(x) ORDER BY x.id),'[]')
           FROM (
               SELECT id,
                      recovery_id,
                      kind,
                      execution_state,
                      state_version,
                      expected_credits,
                      expected_cod,
                      delivery_id,
                      proof_kind,
                      proof_digest,
                      last_error_code
               FROM public.settlement_recovery_actions
           ) x"#,
    )
    .await
}

/// 恢复动作按恢复记录的索引，连同两类已分类的投递集合。
pub(super) struct ActionIndex<'a> {
    by_recovery: HashMap<&'a str, Vec<&'a Value>>,
    /// `delivery_id` 在动作表上唯一，一条投递至多对应一个动作。
    by_delivery: HashMap<&'a str, &'a Value>,
    unwritten_recalls: &'a HashSet<String>,
    assetless_failures: &'a HashSet<String>,
}

impl<'a> ActionIndex<'a> {
    pub(super) fn new(
        actions: &'a [Value],
        unwritten_recalls: &'a HashSet<String>,
        assetless_failures: &'a HashSet<String>,
    ) -> Self {
        let mut by_recovery: HashMap<&str, Vec<&Value>> = HashMap::new();
        let mut by_delivery: HashMap<&str, &Value> = HashMap::new();
        for action in actions {
            if let Some(delivery_id) = action["delivery_id"].as_str() {
                by_delivery.insert(delivery_id, action);
            }
            if let Some(recovery_id) = action["recovery_id"].as_str() {
                by_recovery.entry(recovery_id).or_default().push(action);
            }
        }
        Self { by_recovery, by_delivery, unwritten_recalls, assetless_failures }
    }

    fn delivery_in(action: &Value, set: &HashSet<String>) -> bool {
        action["delivery_id"].as_str().is_some_and(|id| set.contains(id))
    }

    /// 带载体现金的恢复投递（isekai 付款载体的违约召回与取消领回）已由动作凭证明收口：动作以它为
    /// 投递、状态 `satisfied`，动作种类、投递操作与证明种类三者对应，冻结的现金与 COD 预期等于
    /// 投递载荷。召回只让原邮件退回收件箱，领回的载体现金回到余额后不进任何用途分配、也不计入
    /// 自有额度，对应的成交已取消，没有责任需要它隔离。
    ///
    /// 不变量 6：只认这两种动作与下列证明。未收口、失败、转人工、因“付款已成立”收口（与投递成功
    /// 相矛盾）、金额不符的，以及其他种类的恢复动作，继续按去向不明阻断。
    pub(super) fn settled_cash_action(
        &self,
        delivery: &Value,
        credits: Option<i64>,
        cod: Option<i64>,
    ) -> bool {
        let Some(action) = delivery["id"].as_str().and_then(|id| self.by_delivery.get(id)) else {
            return false;
        };
        let proven = matches!(
            (
                action["kind"].as_str(),
                delivery["operation"].as_str(),
                action["proof_kind"].as_str()
            ),
            (
                Some("payment_recall"),
                Some("return"),
                Some("delivery_recovery_recall_succeeded" | "recovery_recall_return_recorded"),
            ) | (
                Some("cancel_carrier_take"),
                Some("take"),
                Some("delivery_recovery_take_succeeded")
            )
        );
        proven
            && delivery["origin_kind"] == "settlement_recovery_action"
            && action["execution_state"] == "satisfied"
            && credits.is_some()
            && cod.is_some()
            && action["expected_credits"].as_i64() == credits
            && action["expected_cod"].as_i64() == cod
    }

    /// 确定没有外写就失败的付款召回。
    fn unwritten_recall(&self, action: &Value) -> bool {
        action["kind"] == "payment_recall"
            && action["execution_state"] == "failed"
            && Self::delivery_in(action, self.unwritten_recalls)
    }

    /// 尚未有结果或确定未外写的付款召回；结果未知（`manual_reconcile`）的不算。
    fn collection_recall(&self, action: &Value) -> bool {
        action["kind"] == "payment_recall"
            && (matches!(action["execution_state"].as_str(), Some("prepared" | "enqueued"))
                || self.unwritten_recall(action))
    }

    /// 终态失败的零资产付款提醒：没有资产去向需要核对。
    fn assetless_failed_reminder(&self, action: &Value) -> bool {
        action["kind"] == "payment_reminder"
            && action["execution_state"] == "failed"
            && Self::delivery_in(action, self.assetless_failures)
    }

    /// 该 lot 的 `recovery_blocked` 是否只由在途收款派生：阻断码是恢复投递失败、没有待人工核对
    /// 的投递与动作，且每个失败动作都是确定未外写的召回或零资产提醒的终态失败。其余阻断码
    /// （`send_unattributed`、`evidence_mismatch` 等）与结果未知一律不算。
    pub(super) fn blocked_by_collection_only(&self, lot: &Value) -> bool {
        if lot["blocking_code"] != "recovery_delivery_failed"
            || !lot["manual_reconcile_delivery_id"].is_null()
        {
            return false;
        }
        let Some(actions) = lot["recovery_id"].as_str().and_then(|id| self.by_recovery.get(id))
        else {
            return false;
        };
        let mut failed = 0usize;
        for action in actions {
            match action["execution_state"].as_str() {
                Some("manual_reconcile") => return false,
                Some("failed") => {
                    if !self.unwritten_recall(action) && !self.assetless_failed_reminder(action) {
                        return false;
                    }
                    failed += 1;
                }
                _ => {}
            }
        }
        failed > 0
    }

    /// 未收口的恢复动作。`collection_recoveries` 是在途收款 lot 的恢复记录 ID。
    pub(super) fn scan(
        &self,
        actions: &[Value],
        collection_recoveries: &HashSet<String>,
        blockers: &mut Blockers,
    ) {
        for action in actions {
            if !matches!(
                action["execution_state"].as_str(),
                Some("failed" | "manual_reconcile" | "prepared" | "enqueued")
            ) {
                continue;
            }
            // 提醒不带任何资产，终态失败后不会再发；待发、已入队与结果未知的提醒继续阻断。
            if self.assetless_failed_reminder(action) {
                continue;
            }
            let collection = self.collection_recall(action)
                && action["recovery_id"]
                    .as_str()
                    .is_some_and(|id| collection_recoveries.contains(id));
            blockers.push(
                if collection { BlockerClass::Collection } else { BlockerClass::Proof },
                format!("recovery_action:{}:assets_unresolved", action["id"]),
            );
        }
    }
}
