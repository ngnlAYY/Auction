//! 装备损失人工处置的数据库端口；不接触外部系统，不改写原经济结算或补偿账本。

use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;
use auction_application::settlement::{
    EquipmentLossCommand, EquipmentLossPreview, EquipmentLossResult, SettlementEquipmentLossPort,
};
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::delivery::manual_command::ManualCommandError as Error;

mod proof;
#[cfg(feature = "test-db")]
pub use proof::delivery_snapshot_equality_sql;
pub(crate) use proof::trusted_losses;
mod snapshot;
mod transaction;

/// SQL 错误对外丢弃前记录的固定分类与上下文。
const STORAGE_FAILURE_KIND: &str = "equipment_loss_storage_failed";
const STORAGE_FAILURE_CONTEXT: &str = "装备损失处置数据库操作失败";

impl SettlementEquipmentLossPort for DatabaseStore {
    fn preview_equipment_loss(&self, lot_id: Uuid) -> ApplicationFuture<'_, EquipmentLossPreview> {
        Box::pin(async move {
            if lot_id.is_nil() {
                return Err(ApplicationError::FulfillmentDependencyMismatch);
            }
            let operation = async {
                let mut tx = self
                    .pool()
                    .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                    .await?;
                sqlx::query("SET LOCAL statement_timeout='15s'").execute(&mut *tx).await?;
                let snapshot = snapshot::load(&mut tx, lot_id).await?;
                tx.rollback().await?;
                Ok::<_, Error>(snapshot.preview)
            }
            .await;
            operation
                .map_err(|error| error.application(STORAGE_FAILURE_KIND, STORAGE_FAILURE_CONTEXT))
        })
    }

    fn resolve_equipment_loss(
        &self,
        command: EquipmentLossCommand,
    ) -> ApplicationFuture<'_, EquipmentLossResult> {
        Box::pin(async move {
            command.validate()?;
            let command = &command;
            crate::database::retry_serializable(
                self.pool(),
                auction_observability::DatabaseTransactionOwner::EquipmentLoss,
                Error::retryable,
                || async move {
                    let mut tx = self.pool().begin_serializable().await?;
                    sqlx::query("SET LOCAL transaction_timeout='30s'").execute(&mut *tx).await?;
                    crate::database::lock_command_id(&mut tx, command.command_id).await?;
                    if let Some(result) = transaction::replay(&mut tx, command).await? {
                        tx.commit().await?;
                        return Ok(result);
                    }
                    let result = transaction::apply(&mut tx, command).await?;
                    tx.commit().await?;
                    Ok::<_, Error>(result)
                },
            )
            .await
            .map_err(|error| error.application(STORAGE_FAILURE_KIND, STORAGE_FAILURE_CONTEXT))
        })
    }
}
