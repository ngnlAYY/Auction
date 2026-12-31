//! 结算策略、枚举和值转换与错误映射；事务边界由父模块统一装配。

use auction_application::settlement::SettlementTransactionError;
use auction_domain::{
    RecoveryPolicy, SettlementAmount, SettlementMode, SettlementObligationKind, SettlementPolicy,
    World,
};
use serde_json::Value;

pub(super) fn parse_settlement_policy(
    snapshot: &Value,
) -> Result<(SettlementPolicy, RecoveryPolicy), SettlementTransactionError> {
    let policy = crate::database::settlement::policy::decode(snapshot).map_err(invalid)?;

    let recovery = snapshot
        .get("recovery")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("拍卖策略快照缺少 recovery"))?;
    let recovery_policy = RecoveryPolicy {
        version: json_u32(recovery.get("version"), "恢复策略版本")?,
        mode: recovery
            .get("mode")
            .and_then(Value::as_str)
            .and_then(auction_domain::RecoveryMode::from_name)
            .ok_or_else(|| invalid("恢复策略模式未知"))?,
        payment_timeout: auction_time::Duration::try_seconds(json_i64(
            recovery.get("payment_timeout_seconds"),
            "恢复付款超时",
        )?)
        .ok_or_else(|| invalid("恢复付款超时"))?,
        reminder_limit: json_u32(recovery.get("reminder_limit"), "恢复提醒上限")?,
        // 旧快照没有该字段时按默认三次处理，保持已冻结策略可重放。
        cod_return_limit: match recovery.get("cod_return_limit") {
            Some(value) => json_u32(Some(value), "恢复 COD 退回上限")?,
            None => auction_domain::DEFAULT_COD_RETURN_LIMIT,
        },
    };
    recovery_policy.validate().map_err(|_| invalid("恢复策略快照校验失败"))?;

    Ok((policy, recovery_policy))
}

pub(super) fn settlement_world(value: String) -> Result<World, SettlementTransactionError> {
    World::from_name(&value).ok_or_else(|| invalid("世界标识不支持结算"))
}

pub(super) fn parse_settlement_mode(
    value: String,
) -> Result<SettlementMode, SettlementTransactionError> {
    SettlementMode::from_name(&value).ok_or_else(|| invalid("结算摘要策略模式未知"))
}

pub(super) fn parse_obligation_kind(
    value: String,
) -> Result<SettlementObligationKind, SettlementTransactionError> {
    SettlementObligationKind::from_name(&value).ok_or_else(|| invalid("结算义务种类未知"))
}

pub(super) fn json_u32(
    value: Option<&Value>,
    label: &str,
) -> Result<u32, SettlementTransactionError> {
    let value = value.and_then(Value::as_i64).ok_or_else(|| invalid(label))?;
    u32::try_from(value).map_err(|_| invalid(label))
}

pub(super) fn json_i64(
    value: Option<&Value>,
    label: &str,
) -> Result<i64, SettlementTransactionError> {
    value.and_then(Value::as_i64).ok_or_else(|| invalid(label))
}

pub(super) fn positive_u64(value: i64, label: &str) -> Result<u64, SettlementTransactionError> {
    if value <= 0 {
        return Err(invalid(label));
    }
    u64::try_from(value).map_err(|_| invalid(label))
}

pub(super) fn settlement_amount(
    value: i64,
    label: &str,
) -> Result<SettlementAmount, SettlementTransactionError> {
    SettlementAmount::new(value).map_err(|_| invalid(label))
}

pub(super) fn i64_version(value: u64, label: &str) -> Result<i64, SettlementTransactionError> {
    i64::try_from(value).map_err(|_| invalid(label))
}

pub(super) fn i32_version(value: u32, label: &str) -> Result<i32, SettlementTransactionError> {
    i32::try_from(value).map_err(|_| invalid(label))
}

pub(super) fn invalid(message: &str) -> SettlementTransactionError {
    SettlementTransactionError::Failed(message.to_owned())
}

pub(super) fn map_competition_error(
    error: auction_application::core::CompetitionTransactionError,
) -> SettlementTransactionError {
    match error {
        auction_application::core::CompetitionTransactionError::NotFound => {
            SettlementTransactionError::NotFound
        }
        auction_application::core::CompetitionTransactionError::Conflict => {
            SettlementTransactionError::Conflict
        }
        auction_application::core::CompetitionTransactionError::StaleState
        | auction_application::core::CompetitionTransactionError::InvalidState
        | auction_application::core::CompetitionTransactionError::BidderIneligible
        | auction_application::core::CompetitionTransactionError::StaleSlowProxy
        | auction_application::core::CompetitionTransactionError::AdminIntakeUnavailable
        | auction_application::core::CompetitionTransactionError::IntakeClosed
        | auction_application::core::CompetitionTransactionError::AdminIntakeSellerBlacklisted
        | auction_application::core::CompetitionTransactionError::MailEquipmentConflict {
            ..
        }
        | auction_application::core::CompetitionTransactionError::MailReturnScheduled { .. }
        | auction_application::core::CompetitionTransactionError::AdminIntakeEquipmentConflict => {
            SettlementTransactionError::Failed("竞价事务中的管理状态不允许当前结算操作".to_owned())
        }
        auction_application::core::CompetitionTransactionError::Failed(message) => {
            SettlementTransactionError::Failed(message)
        }
        auction_application::core::CompetitionTransactionError::SerializationConflict => {
            SettlementTransactionError::SerializationConflict
        }
        // 结算路径不经过出价队列；若出现该错误，按可重试但未归类的基础设施失败上报。
        auction_application::core::CompetitionTransactionError::QueueWaitTimeout => {
            SettlementTransactionError::Failed("竞价事务排队超时".to_owned())
        }
        // 结算路径不经过寄售实物准入；出现时按可重试但未归类的基础设施失败上报。
        auction_application::core::CompetitionTransactionError::EquipmentLockUnavailable => {
            SettlementTransactionError::Failed("竞价事务实物锁不可用".to_owned())
        }
        auction_application::core::CompetitionTransactionError::EquipmentHeld => {
            SettlementTransactionError::Failed("竞价事务实物被寄售持有".to_owned())
        }
        // 持久事实损坏不可重试；结算路径同样失败关闭。
        auction_application::core::CompetitionTransactionError::CorruptProxyHistory => {
            SettlementTransactionError::Failed("竞价事务中的代理授权历史损坏".to_owned())
        }
        auction_application::core::CompetitionTransactionError::CommandLedger(error) => {
            SettlementTransactionError::CommandLedger(error)
        }
    }
}

pub(super) fn map_sql_error(error: sqlx::Error) -> SettlementTransactionError {
    let error = crate::database::auction::competition::map_sql_error(error);
    map_competition_error(error)
}
