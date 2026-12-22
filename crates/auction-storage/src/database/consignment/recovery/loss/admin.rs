//! Admin 损失案件端口的存储实现：读案件与追加人工结果。
//!
//! 保护不变量 1、2、8：人工结果经命令账本仲裁（见 `commands::record_outcome`），在一个顶层事务内
//! 与结果行、卖家回执同提；并发由 Serializable 与 (case_id, case_version) 唯一约束仲裁，落败方重试后读到
//! 新版本判 `stale_version`。同命令同请求返回首次回执，同命令异请求为 `command_id_conflict`。

use auction_application::consignment::{
    AdminLossCaseRecord, ConsignmentFuture, LossCaseAdmin, LossCaseOutcomeReceipt,
    RecordLossCaseOutcomeCommand,
};
use uuid::Uuid;

use super::commands::record_outcome;
use super::reads::admin_loss_case;
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;

impl LossCaseAdmin for DatabaseStore {
    fn admin_loss_case(
        &self,
        position_id: Uuid,
    ) -> ConsignmentFuture<'_, Option<AdminLossCaseRecord>> {
        Box::pin(async move {
            admin_loss_case(self.pool(), position_id).await.map_err(WriteError::into_application)
        })
    }

    fn record_loss_case_outcome(
        &self,
        command: RecordLossCaseOutcomeCommand,
    ) -> ConsignmentFuture<'_, LossCaseOutcomeReceipt> {
        Box::pin(record_outcome(self, command))
    }
}
