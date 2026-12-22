//! 恢复重列命令共用的实物租约包装：按预读结果决定是否持有租约后执行锁内事务。

use auction_application::core::CompetitionTransactionError;
use auction_application::recovery::RecoveryCommandError;
use sqlx::Postgres;

use crate::database::consignment::commands::EquipmentLease;
use crate::database::recovery::commands::relist::PreloadedRecoveryEquipment;

/// 不变量 2：实物锁必须早于 Serializable 快照；预读只用于确定锁键，锁内仍重读身份。
/// 维护者 2026-11-23 决定：只有预读时该实物已被寄售预约或 position 持有才取实物租约；
/// 无持有时恢复重列保持既有路径（零租约、零等待）。预判之后才签发的预约由事务内强占用
/// 检查、Serializable 与 lot 守卫兜底；预读身份仍在锁内复核，变化按可重试冲突退出。
///
/// `locked` 是尚未轮询的 future，取得租约之后才开启事务；无论成败都释放租约。
pub(super) async fn with_held_equipment_lease<T>(
    pool: &crate::database::TrackedPool<Postgres>,
    preloaded: Option<&PreloadedRecoveryEquipment>,
    locked: impl Future<Output = Result<T, RecoveryCommandError>>,
) -> Result<T, RecoveryCommandError> {
    let equipment = preloaded
        .filter(|preloaded| preloaded.equipment_held)
        .and_then(|preloaded| preloaded.identity.clone())
        .into_iter()
        .collect::<Vec<_>>();
    let lease = if equipment.is_empty() {
        None
    } else {
        Some(EquipmentLease::acquire(pool, &equipment).await.map_err(map_equipment_lease_error)?)
    };
    let result = locked.await;
    if let Some(lease) = lease {
        lease.release().await;
    }
    result
}

fn map_equipment_lease_error(error: CompetitionTransactionError) -> RecoveryCommandError {
    match error {
        CompetitionTransactionError::EquipmentLockUnavailable => {
            RecoveryCommandError::Failed("recovery 实物锁暂不可用".to_owned())
        }
        CompetitionTransactionError::CommandLedger(error) => {
            RecoveryCommandError::Failed(format!("recovery 实物锁账本失败: {error}"))
        }
        _ => RecoveryCommandError::Failed("recovery 实物锁取得失败".to_owned()),
    }
}
