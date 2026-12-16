//! 恢复 case 的阶段推进规则：主世界只等付款到账，异世界先收付款再交付装备。
//! 只决定下一步动作、提醒计数与完成时间；时钟、租约、行锁、审计和外部副作用由调用方
//! 在同一事务内完成，本模块不读取数据库也不写日志。

use auction_time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::RecoveryPolicy;
use crate::World;

/// 恢复阶段闭集；与 `settlement_recoveries.stage` 的持久化取值一一对应，名称表由
/// `stable_names!` 统一生成，未知阶段失败关闭、不做别名映射。serde 形式与稳定名称相同。
///
/// 本模块的自动推进只处理付款与交付阶段；`Reclaiming`、`RelistPending`、`Refunding` 属于
/// 撤销链路，由各自的确认命令推进。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryStage {
    AwaitingPayment,
    PaymentOverdue,
    DeliveringEquipment,
    Reclaiming,
    RelistPending,
    Refunding,
    Completed,
}

/// 一次推进所需的锁定事实；时间均已由调用方在同一事务内读取。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryAdvanceFacts {
    pub world: World,
    pub stage: RecoveryStage,
    pub payment_satisfied: bool,
    pub payment_completed_at: Option<Timestamp>,
    pub equipment_satisfied: bool,
    pub equipment_completed_at: Option<Timestamp>,
    pub reminder_count: i32,
    pub reminder_limit: i32,
    /// 付款投递已有自动或人工发送证明；缺失时逾期提醒只延后，不提前提醒。
    pub payment_sent_proven: bool,
    pub created_at: Timestamp,
    /// 本次事务的读取时刻，用作完成时间的上界。
    pub observed_at: Timestamp,
}

/// 推进结果；调用方据此选择唯一的 UPDATE/审计分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAdvance {
    Completed { completed_at: Timestamp },
    DeliverEquipment,
    RemindPayment { reminder_count: i32 },
    DeferPaymentReminder,
}

/// 非法推进原因；消息保持既有运维文案，调用方不再拼接第二套判断。
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RecoveryAdvanceError {
    #[error("recovery 完成事实缺少履约时间")]
    MissingCompletionTime,

    #[error("recovery 完成事实时间越界")]
    CompletionTimeOutOfRange,

    #[error("recovery 提醒次数或冻结上限无效")]
    InvalidReminderCount,

    #[error("recovery 提醒次数溢出")]
    ReminderCountOverflow,

    #[error("recovery 提醒次数已达到冻结上限")]
    ReminderLimitExceeded,
    #[error("recovery due case 状态不支持推进")]
    UnsupportedStage,
}

/// 付款违约判定所需的锁定事实；只对已进入 `payment_overdue` 且付款未成立的记录有意义，阶段与
/// 付款状态由调用方在同一事务内核对。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaymentDefaultFacts {
    /// 恢复记录当前的付款期限（COD 收回重寄后是重新起算的期限）。
    pub payment_deadline_at: Timestamp,
    /// 逾期提醒的发送证明时刻；提醒尚未寄出或无证明时为 `None`。
    pub reminder_proven_at: Option<Timestamp>,
    /// 买家账号当前仍可接收提醒；已拉黑的账号不会再寄提醒，不能让违约判定永远等待它。
    pub buyer_remindable: bool,
}

/// 付款违约的生效时刻：提醒证明成立后再过宽限期；重寄后的新一轮期限晚于旧提醒时以期限为起点。
/// 买家已无法提醒时从付款期限起算；仍可提醒而提醒尚无证明时返回 `None`，不提前判定。时间溢出
/// 同样返回 `None`，调用方失败关闭。
pub fn payment_default_due_at(facts: &PaymentDefaultFacts) -> Option<Timestamp> {
    let anchor = match facts.reminder_proven_at {
        Some(proven_at) => proven_at.max(facts.payment_deadline_at),
        None if !facts.buyer_remindable => facts.payment_deadline_at,
        None => return None,
    };
    anchor.checked_add_signed(RecoveryPolicy::payment_default_grace())
}

/// 计算下一次推进；同一组事实的结论唯一，且不依赖本地时区或调用顺序。
pub fn next_recovery_advance(
    facts: &RecoveryAdvanceFacts,
) -> Result<RecoveryAdvance, RecoveryAdvanceError> {
    // 完成态与撤销链路上的阶段都不在自动推进范围内，即使付款事实已满足也不在这里结束。
    if matches!(
        facts.stage,
        RecoveryStage::Completed
            | RecoveryStage::Reclaiming
            | RecoveryStage::RelistPending
            | RecoveryStage::Refunding
    ) {
        return Err(RecoveryAdvanceError::UnsupportedStage);
    }
    if facts.world == World::Main && facts.stage == RecoveryStage::DeliveringEquipment {
        return Err(RecoveryAdvanceError::UnsupportedStage);
    }
    let completed = |at: Option<Timestamp>| {
        let completed_at = at.ok_or(RecoveryAdvanceError::MissingCompletionTime)?;
        if completed_at < facts.created_at || completed_at > facts.observed_at {
            return Err(RecoveryAdvanceError::CompletionTimeOutOfRange);
        }
        Ok(RecoveryAdvance::Completed { completed_at })
    };
    // 完成优先于阶段：付款履约已满足时，即便还停留在提醒阶段也直接结束。
    if facts.world == World::Main && facts.payment_satisfied {
        return completed(facts.payment_completed_at);
    }
    if facts.world == World::Isekai && facts.payment_satisfied && facts.equipment_satisfied {
        return completed(facts.equipment_completed_at);
    }
    // 异世界付款已收但装备未交付：进入交付阶段，等待装备履约完成后结束。
    if facts.world == World::Isekai && facts.payment_satisfied {
        return Ok(RecoveryAdvance::DeliverEquipment);
    }
    if facts.stage != RecoveryStage::AwaitingPayment {
        return Err(RecoveryAdvanceError::UnsupportedStage);
    }
    if facts.reminder_count < 0 || facts.reminder_limit < 0 {
        return Err(RecoveryAdvanceError::InvalidReminderCount);
    }
    if !facts.payment_sent_proven {
        return Ok(RecoveryAdvance::DeferPaymentReminder);
    }
    if facts.reminder_count >= facts.reminder_limit {
        return Err(RecoveryAdvanceError::ReminderLimitExceeded);
    }
    let reminder_count =
        facts.reminder_count.checked_add(1).ok_or(RecoveryAdvanceError::ReminderCountOverflow)?;
    Ok(RecoveryAdvance::RemindPayment { reminder_count })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: u32) -> Timestamp {
        auction_time::Timestamp::parse_from_rfc3339(&format!("2026-11-02T00:{minute:02}:00Z"))
            .expect("固定测试时间")
    }

    fn facts() -> RecoveryAdvanceFacts {
        RecoveryAdvanceFacts {
            world: World::Main,
            stage: RecoveryStage::AwaitingPayment,
            payment_satisfied: false,
            payment_completed_at: None,
            equipment_satisfied: false,
            equipment_completed_at: None,
            reminder_count: 0,
            reminder_limit: 3,
            payment_sent_proven: true,
            created_at: at(0),
            observed_at: at(10),
        }
    }

    #[test]
    fn stage_strings_round_trip_and_reject_unknown() {
        // 持久化取值逐值固定；serde 形式必须与稳定名称相同，带 serde 的结果才能原样重放。
        for (stage, name) in [
            (RecoveryStage::AwaitingPayment, "awaiting_payment"),
            (RecoveryStage::PaymentOverdue, "payment_overdue"),
            (RecoveryStage::DeliveringEquipment, "delivering_equipment"),
            (RecoveryStage::Reclaiming, "reclaiming"),
            (RecoveryStage::RelistPending, "relist_pending"),
            (RecoveryStage::Refunding, "refunding"),
            (RecoveryStage::Completed, "completed"),
        ] {
            assert_eq!(stage.as_str(), name);
            assert_eq!(RecoveryStage::from_name(name), Some(stage));
            assert_eq!(serde_json::to_value(stage).unwrap(), serde_json::Value::from(name));
        }
        assert_eq!(RecoveryStage::from_name("refunded"), None);
    }

    #[test]
    fn main_world_completes_on_payment() {
        let facts = RecoveryAdvanceFacts {
            payment_satisfied: true,
            payment_completed_at: Some(at(5)),
            ..facts()
        };
        assert_eq!(
            next_recovery_advance(&facts),
            Ok(RecoveryAdvance::Completed { completed_at: at(5) })
        );
    }

    #[test]
    fn isekai_waits_for_equipment_and_completes_on_it() {
        let paid = RecoveryAdvanceFacts {
            world: World::Isekai,
            payment_satisfied: true,
            payment_completed_at: Some(at(4)),
            ..facts()
        };
        assert_eq!(next_recovery_advance(&paid), Ok(RecoveryAdvance::DeliverEquipment));
        // 交付阶段内付款仍满足但装备未完成：不是提醒，也不能重复结束。
        let delivering = RecoveryAdvanceFacts { stage: RecoveryStage::DeliveringEquipment, ..paid };
        assert_eq!(next_recovery_advance(&delivering), Ok(RecoveryAdvance::DeliverEquipment));
        let shipped = RecoveryAdvanceFacts {
            equipment_satisfied: true,
            equipment_completed_at: Some(at(9)),
            ..delivering
        };
        assert_eq!(
            next_recovery_advance(&shipped),
            Ok(RecoveryAdvance::Completed { completed_at: at(9) })
        );
    }

    #[test]
    fn missing_or_out_of_range_completion_time_fails_closed() {
        let missing = RecoveryAdvanceFacts { payment_satisfied: true, ..facts() };
        assert_eq!(
            next_recovery_advance(&missing),
            Err(RecoveryAdvanceError::MissingCompletionTime)
        );
        let early = RecoveryAdvanceFacts {
            payment_completed_at: Some(at(0) - auction_time::Duration::minutes(1)),
            ..missing
        };
        assert_eq!(
            next_recovery_advance(&early),
            Err(RecoveryAdvanceError::CompletionTimeOutOfRange)
        );
        let future = RecoveryAdvanceFacts { payment_completed_at: Some(at(11)), ..missing };
        assert_eq!(
            next_recovery_advance(&future),
            Err(RecoveryAdvanceError::CompletionTimeOutOfRange)
        );
    }

    #[test]
    fn unpaid_reminder_respects_proof_limit_and_overflow() {
        let unproven = RecoveryAdvanceFacts { payment_sent_proven: false, ..facts() };
        assert_eq!(next_recovery_advance(&unproven), Ok(RecoveryAdvance::DeferPaymentReminder));

        let first = facts();
        assert_eq!(
            next_recovery_advance(&first),
            Ok(RecoveryAdvance::RemindPayment { reminder_count: 1 })
        );
        let exhausted = RecoveryAdvanceFacts { reminder_count: 3, ..facts() };
        assert_eq!(
            next_recovery_advance(&exhausted),
            Err(RecoveryAdvanceError::ReminderLimitExceeded)
        );
        // 计数必然小于上限才会自增，因此溢出分支只作为防御性失败关闭保留。
        let never_overflow = RecoveryAdvanceFacts {
            reminder_count: i32::MAX - 1,
            reminder_limit: i32::MAX,
            ..facts()
        };
        assert_eq!(
            next_recovery_advance(&never_overflow),
            Ok(RecoveryAdvance::RemindPayment { reminder_count: i32::MAX })
        );
    }

    #[test]
    fn payment_default_waits_for_reminder_proof_then_grace() {
        let deadline = at(10);
        let grace = RecoveryPolicy::payment_default_grace();
        assert_eq!(grace, auction_time::Duration::hours(24));
        // 提醒证明晚于期限：从证明时刻起算。
        let reminded = PaymentDefaultFacts {
            payment_deadline_at: deadline,
            reminder_proven_at: Some(at(12)),
            buyer_remindable: true,
        };
        assert_eq!(payment_default_due_at(&reminded), Some(at(12) + grace));
        // 重寄后的新期限晚于旧提醒：从期限起算，不凭旧提醒立即违约。
        let resent = PaymentDefaultFacts { reminder_proven_at: Some(at(5)), ..reminded };
        assert_eq!(payment_default_due_at(&resent), Some(deadline + grace));
        // 仍可提醒但提醒尚无证明：不判定。
        let unproven = PaymentDefaultFacts { reminder_proven_at: None, ..reminded };
        assert_eq!(payment_default_due_at(&unproven), None);
        // 买家已无法提醒：从期限起算。
        let unreachable = PaymentDefaultFacts { buyer_remindable: false, ..unproven };
        assert_eq!(payment_default_due_at(&unreachable), Some(deadline + grace));
    }

    #[test]
    fn unsupported_stage_fails_closed() {
        for stage in [
            RecoveryStage::PaymentOverdue,
            RecoveryStage::DeliveringEquipment,
            RecoveryStage::Completed,
        ] {
            let facts = RecoveryAdvanceFacts { stage, ..facts() };
            assert_eq!(next_recovery_advance(&facts), Err(RecoveryAdvanceError::UnsupportedStage));
        }
        // 撤销链路上的阶段即使付款已到账也不由自动推进结束。
        for stage in
            [RecoveryStage::Reclaiming, RecoveryStage::RelistPending, RecoveryStage::Refunding]
        {
            let paid = RecoveryAdvanceFacts {
                stage,
                payment_satisfied: true,
                payment_completed_at: Some(at(5)),
                ..facts()
            };
            assert_eq!(next_recovery_advance(&paid), Err(RecoveryAdvanceError::UnsupportedStage));
        }
        // 异世界装备已交付但付款未到不能跳过付款。
        let isekai = RecoveryAdvanceFacts {
            world: World::Isekai,
            stage: RecoveryStage::DeliveringEquipment,
            ..facts()
        };
        assert_eq!(next_recovery_advance(&isekai), Err(RecoveryAdvanceError::UnsupportedStage));
    }
}
