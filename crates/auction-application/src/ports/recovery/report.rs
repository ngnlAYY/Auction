//! Admin recovery 报告的安全投影与读取端口。

use auction_domain::{AuctionId, FulfillmentExecutionState, LotId, RecoveryStage, SettlementId};
use auction_time::Timestamp;

use crate::ports::core::ApplicationFuture;
use crate::ports::recovery::commands::RecoveryConfirmationAction;

/// Admin recovery action 的安全投影。
/// 不包含 claim token、lease、request digest、邮件正文或外部 payload；这些字段只能留在
/// Worker/适配器边界，不能通过管理报告泄露或被浏览器回放。
#[derive(Debug, Clone)]
pub struct RecoveryActionReport {
    pub id: SettlementId,
    pub kind: String,
    pub state: FulfillmentExecutionState,
    pub delivery_id: Option<SettlementId>,
    pub failure_code: Option<String>,
    pub proof_kind: Option<String>,
    pub proof_observed_at: Option<Timestamp>,
    pub updated_at: Timestamp,
}

/// Admin recovery case 的安全投影。
#[derive(Debug, Clone)]
pub struct RecoveryReportEntry {
    pub id: SettlementId,
    pub auction_id: AuctionId,
    pub lot_id: LotId,
    pub lot_number: i32,
    pub world_id: String,
    pub equipment_name: String,
    pub equipment_category: String,
    pub stage: RecoveryStage,
    pub resolution: Option<String>,
    pub state_version: i64,
    pub payment_deadline_at: Timestamp,
    pub reminder_count: i32,
    pub reminder_limit: i32,
    /// 已计入的 COD 退回次数与冻结上限；决定确认是否须先完成买家拉黑。
    pub cod_return_count: i32,
    pub cod_return_limit: i32,
    /// 付款违约判定时刻；违约后不重寄，退件收回后直接拉黑并退回卖家 / 等待取消确认。
    pub payment_default_at: Option<Timestamp>,
    pub custody_proof_kind: Option<String>,
    pub custody_proof_observed_at: Option<Timestamp>,
    pub blocking_code: Option<String>,
    /// 退件不能把原义务每一次可能外达的发送逐一归属的具体原因（闭集见
    /// [`RECOVERY_SEND_ATTRIBUTION_BLOCKERS`]）；只对等待确认或自动推进的 `reclaiming` 记录按
    /// 同一判定求值，归属成立或不适用时为空。
    pub send_attribution_blocker: Option<String>,
    pub manual_reconcile_delivery_id: Option<SettlementId>,
    pub relisted_auction_id: Option<AuctionId>,
    pub relisted_lot_id: Option<LotId>,
    pub actions: Vec<RecoveryActionReport>,
    pub allowed_commands: Vec<String>,
    pub updated_at: Timestamp,
}

/// 发送归属不成立的具体原因闭集；报告读取与 HTTP 投影按同一集合校验。
pub const RECOVERY_SEND_ATTRIBUTION_BLOCKERS: [&str; 6] = [
    "return_not_current",
    "send_in_flight",
    "sends_exceed_returns",
    "send_without_sent_mid",
    "send_records_incomplete",
    "send_after_return",
];

/// 一个原拍卖的一致 recovery 报告。
#[derive(Debug, Clone)]
pub struct RecoveryReport {
    pub auction_id: AuctionId,
    pub recoveries: Vec<RecoveryReportEntry>,
}

pub trait RecoveryReportReader: Send + Sync {
    fn recovery_report(
        &self,
        auction_id: AuctionId,
    ) -> ApplicationFuture<'_, Option<RecoveryReport>>;
}

/// 确认动作是否要求先完成买家拉黑；确认按钮与确认事务共用这一条规则。
///
/// - `reclaimed`（main）：未达冻结上限的退回由系统自动重寄，只有达到上限后才可确认，始终要求
///   既定拉黑已完成；
/// - `cancelled`（isekai）：载体没有自动重寄，载体收回证明成立后即可由 Admin 收口；退回次数未达
///   冻结上限时不拉黑（不改变冻结的处罚阈值），达到上限或买家已付款违约时仍要求既定拉黑已完成；
/// - `equipment_recovered`：买方已付款，不涉及拉黑。
pub fn recovery_confirmation_requires_blacklist(
    action: RecoveryConfirmationAction,
    cod_return_count: i32,
    cod_return_limit: i32,
    payment_defaulted: bool,
) -> bool {
    match action {
        RecoveryConfirmationAction::Reclaimed => true,
        RecoveryConfirmationAction::Cancelled => {
            payment_defaulted || cod_return_count >= cod_return_limit
        }
        RecoveryConfirmationAction::EquipmentRecovered => false,
    }
}

/// 从已持久化、已满足的 action 事实派生允许的确认动作。
/// 这段闭集规则只决定 Admin 可以看到哪些确认按钮，不会改变 recovery 状态；真正确认时
/// 仍需由确认命令的 Serializable 事务重新锁定并验证全部事实。按钮的准入与确认事务的
/// `validate_actions`/`validate_custody_evidence` 对齐：投影里能看到的字段先挡掉必然失败的
/// 命令，reference/digest 不在安全投影内，仍由确认事务重新校验。
pub fn allowed_recovery_commands(entry: &RecoveryReportEntry) -> Vec<String> {
    if entry.stage != RecoveryStage::Reclaiming
        || entry.blocking_code.is_some()
        || entry.send_attribution_blocker.is_some()
        // 人工对账中的投递必须先由 Admin 处理；确认事务在任何证据校验之前就拒绝。
        || entry.manual_reconcile_delivery_id.is_some()
        // 收口只接受收回投递产生的取回证明；其他非空证明同样不可确认。
        || entry.custody_proof_kind.as_deref() != Some("delivery_recovery_take_succeeded")
        || entry.custody_proof_observed_at.is_none()
    {
        return Vec::new();
    }

    let mut blacklist_satisfied = false;
    let mut candidate = None;
    for action in &entry.actions {
        if action.state != FulfillmentExecutionState::Satisfied {
            continue;
        }
        if action.kind == "buyer_blacklist" {
            blacklist_satisfied = true;
            continue;
        }
        let next = match (entry.world_id.as_str(), action.kind.as_str()) {
            ("main", "reclaim_equipment_take") => Some(RecoveryConfirmationAction::Reclaimed),
            ("isekai", "cancel_carrier_take") => Some(RecoveryConfirmationAction::Cancelled),
            ("isekai", "recover_equipment_take") => {
                Some(RecoveryConfirmationAction::EquipmentRecovered)
            }
            _ => None,
        };
        let Some(next) = next else {
            continue;
        };
        // 与确认事务同一准入：候选动作必须绑定一次投递，且其证明就是 recovery 的 custody 证明。
        if action.delivery_id.is_none()
            || action.proof_kind.as_deref() != entry.custody_proof_kind.as_deref()
            || action.proof_observed_at != entry.custody_proof_observed_at
        {
            return Vec::new();
        }
        if candidate.is_some_and(|current| current != next) {
            return Vec::new();
        }
        candidate = Some(next);
    }

    match candidate {
        Some(action)
            if blacklist_satisfied
                || !recovery_confirmation_requires_blacklist(
                    action,
                    entry.cod_return_count,
                    entry.cod_return_limit,
                    entry.payment_default_at.is_some(),
                ) =>
        {
            vec![action.as_str().to_owned()]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use auction_domain::{
        AuctionId, FulfillmentExecutionState, LotId, RecoveryStage, SettlementId,
    };
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        RecoveryActionReport, RecoveryReportEntry, allowed_recovery_commands,
        recovery_confirmation_requires_blacklist,
    };
    use crate::ports::recovery::commands::RecoveryConfirmationAction;

    /// 投影夹具的固定观察时刻；recovery custody 证明与收回动作证明必须同源。
    fn observed() -> Timestamp {
        Timestamp::from_ymd_hms(2026, 11, 5, 9, 0, 0).unwrap()
    }

    fn action(kind: &str, state: &str) -> RecoveryActionReport {
        RecoveryActionReport {
            id: SettlementId::from_uuid(Uuid::new_v4()),
            kind: kind.to_owned(),
            state: FulfillmentExecutionState::from_name(state).expect("测试用状态代码"),
            delivery_id: Some(SettlementId::from_uuid(Uuid::new_v4())),
            failure_code: None,
            proof_kind: Some("delivery_recovery_take_succeeded".to_owned()),
            proof_observed_at: Some(observed()),
            updated_at: observed(),
        }
    }
    fn entry(
        world: &str,
        count: i32,
        limit: i32,
        actions: Vec<RecoveryActionReport>,
    ) -> RecoveryReportEntry {
        let at = observed();
        RecoveryReportEntry {
            id: SettlementId::from_uuid(Uuid::from_u128(1)),
            auction_id: AuctionId::from_uuid(Uuid::from_u128(2)),
            lot_id: LotId::from_uuid(Uuid::from_u128(3)),
            lot_number: 1,
            world_id: world.to_owned(),
            equipment_name: "Fixture".to_owned(),
            equipment_category: "weapon".to_owned(),
            stage: RecoveryStage::Reclaiming,
            resolution: None,
            state_version: 4,
            payment_deadline_at: at,
            reminder_count: 0,
            reminder_limit: 1,
            cod_return_count: count,
            cod_return_limit: limit,
            payment_default_at: None,
            custody_proof_kind: Some("delivery_recovery_take_succeeded".to_owned()),
            custody_proof_observed_at: Some(at),
            blocking_code: None,
            send_attribution_blocker: None,
            manual_reconcile_delivery_id: None,
            relisted_auction_id: None,
            relisted_lot_id: None,
            actions,
            allowed_commands: Vec::new(),
            updated_at: at,
        }
    }

    #[test]
    fn blacklist_requirement_depends_on_action_and_frozen_limit() {
        for (count, limit) in [(1, 1), (2, 2), (3, 3), (0, 1), (1, 3), (2, 3)] {
            assert!(recovery_confirmation_requires_blacklist(
                RecoveryConfirmationAction::Reclaimed,
                count,
                limit,
                false
            ));
            assert!(!recovery_confirmation_requires_blacklist(
                RecoveryConfirmationAction::EquipmentRecovered,
                count,
                limit,
                true
            ));
            assert_eq!(
                recovery_confirmation_requires_blacklist(
                    RecoveryConfirmationAction::Cancelled,
                    count,
                    limit,
                    false
                ),
                count >= limit,
                "count={count} limit={limit}"
            );
            // 付款违约后取消成交始终要求既定拉黑已完成，与退回次数无关。
            assert!(recovery_confirmation_requires_blacklist(
                RecoveryConfirmationAction::Cancelled,
                count,
                limit,
                true
            ));
        }
    }

    #[test]
    fn payment_default_cancel_button_waits_for_the_blacklist() {
        let take = || vec![action("cancel_carrier_take", "satisfied")];
        let mut defaulted = entry("isekai", 1, 3, take());
        defaulted.payment_default_at = Some(observed());
        assert!(allowed_recovery_commands(&defaulted).is_empty());
        defaulted.actions.push(action("buyer_blacklist", "satisfied"));
        assert_eq!(allowed_recovery_commands(&defaulted), ["cancelled"]);
    }

    #[test]
    fn isekai_cancel_button_follows_the_same_rule() {
        let take = || vec![action("cancel_carrier_take", "satisfied")];
        assert_eq!(allowed_recovery_commands(&entry("isekai", 1, 3, take())), ["cancelled"]);
        assert_eq!(allowed_recovery_commands(&entry("isekai", 1, 2, take())), ["cancelled"]);
        assert!(allowed_recovery_commands(&entry("isekai", 1, 1, take())).is_empty());
        assert!(allowed_recovery_commands(&entry("isekai", 3, 3, take())).is_empty());
        let mut with_blacklist = take();
        with_blacklist.push(action("buyer_blacklist", "satisfied"));
        assert_eq!(
            allowed_recovery_commands(&entry("isekai", 3, 3, with_blacklist)),
            ["cancelled"]
        );
        // 收回证明未满足时仍不出现按钮。
        assert!(
            allowed_recovery_commands(&entry(
                "isekai",
                1,
                3,
                vec![action("cancel_carrier_take", "enqueued")]
            ))
            .is_empty()
        );
    }

    #[test]
    fn main_reclaim_and_equipment_recovery_keep_their_rules() {
        let reclaim = || vec![action("reclaim_equipment_take", "satisfied")];
        assert!(allowed_recovery_commands(&entry("main", 1, 3, reclaim())).is_empty());
        let mut with_blacklist = reclaim();
        with_blacklist.push(action("buyer_blacklist", "satisfied"));
        assert_eq!(allowed_recovery_commands(&entry("main", 3, 3, with_blacklist)), ["reclaimed"]);
        assert_eq!(
            allowed_recovery_commands(&entry(
                "isekai",
                1,
                3,
                vec![action("recover_equipment_take", "satisfied")]
            )),
            ["equipment_recovered"]
        );
    }

    #[test]
    fn button_requires_the_same_custody_evidence_and_a_bound_delivery() {
        let take = || vec![action("cancel_carrier_take", "satisfied")];
        assert_eq!(allowed_recovery_commands(&entry("isekai", 1, 3, take())), ["cancelled"]);

        let mut unbound = take();
        unbound[0].delivery_id = None;
        assert!(allowed_recovery_commands(&entry("isekai", 1, 3, unbound)).is_empty());

        let mut other_kind = take();
        other_kind[0].proof_kind = Some("mooglemail_sent_collected".to_owned());
        assert!(allowed_recovery_commands(&entry("isekai", 1, 3, other_kind)).is_empty());

        let mut other_time = take();
        other_time[0].proof_observed_at =
            Some(Timestamp::from_ymd_hms(2026, 11, 5, 10, 0, 0).unwrap());
        assert!(allowed_recovery_commands(&entry("isekai", 1, 3, other_time)).is_empty());

        let mut foreign_custody = entry("isekai", 1, 3, take());
        foreign_custody.custody_proof_kind = Some("mooglemail_sent_collected".to_owned());
        assert!(allowed_recovery_commands(&foreign_custody).is_empty());

        let mut manual = entry("isekai", 1, 3, take());
        manual.manual_reconcile_delivery_id = Some(SettlementId::from_uuid(Uuid::from_u128(9)));
        assert!(allowed_recovery_commands(&manual).is_empty());

        let mut attribution_blocked = entry("isekai", 1, 3, take());
        attribution_blocked.send_attribution_blocker = Some("send_after_return".to_owned());
        assert!(allowed_recovery_commands(&attribution_blocked).is_empty());
    }
}
