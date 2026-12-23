//! 资金占用释放端口的 PostgreSQL 实现：系统已证明未开始外写的货款、退款投递，释放占用、退役旧投递并
//! 授权换身份补寄。
//!
//! 只读预览与提交事务共用 `snapshot` 的同一份投影和应用层的同一判定；提交事务沿用人工 Sent 确认的
//! 锁序，不引入新的锁顺序。

use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;
use auction_application::delivery::{
    DeliveryUnsentReleasePort, UnsentReleaseCommand, UnsentReleasePreview, UnsentReleaseResult,
};
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::delivery::manual_command::ManualCommandError as Error;

mod snapshot;
mod transaction;

/// SQL 错误对外丢弃前记录的固定分类与上下文。
const STORAGE_FAILURE_KIND: &str = "delivery_unsent_release_storage_failed";
const STORAGE_FAILURE_CONTEXT: &str = "资金占用释放数据库操作失败";

impl DeliveryUnsentReleasePort for DatabaseStore {
    fn preview_unsent_release(
        &self,
        delivery_id: Uuid,
    ) -> ApplicationFuture<'_, UnsentReleasePreview> {
        Box::pin(async move {
            if delivery_id.is_nil() {
                return Err(ApplicationError::FulfillmentDependencyMismatch);
            }
            let operation = async {
                let mut tx = self
                    .pool()
                    .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                    .await?;
                sqlx::query("SET LOCAL statement_timeout='15s'").execute(&mut *tx).await?;
                let loaded = snapshot::load(&mut tx, delivery_id).await?;
                tx.rollback().await?;
                Ok::<_, Error>(snapshot::preview(delivery_id, loaded.as_ref()))
            }
            .await;
            operation
                .map_err(|error| error.application(STORAGE_FAILURE_KIND, STORAGE_FAILURE_CONTEXT))
        })
    }

    fn release_unsent(
        &self,
        command: UnsentReleaseCommand,
    ) -> ApplicationFuture<'_, UnsentReleaseResult> {
        Box::pin(async move {
            command.validate()?;
            let command = &command;
            // 不变量 1、2：命令 ID 咨询锁后先重放；准入、资金、投递、履约与事实在同一 Serializable
            // 事务内读取并写入，序列化冲突有界重试。
            crate::database::retry_serializable(
                self.pool(),
                auction_observability::DatabaseTransactionOwner::Funding,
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
