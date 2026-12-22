//! Admin runtime 配置命令账本适配器；runtime 文件与数据库账本是独立持久化资源。
//! 本目录按查询、事务 mutation、行映射和错误分类拆分，账本仍只由本适配器拥有。

use auction_application::admin::{
    AdminRuntimeAuditRecord, AdminRuntimeCommandStore, AdminRuntimeStoredCommand,
};
use auction_application::core::ApplicationFuture;
use auction_application::core::RequestHash;
use auction_domain::CommandId;
use auction_time::Timestamp;

use self::mutations::{
    apply_postgres, insert_pending_postgres, mark_unknown_postgres, reopen_postgres,
};
use self::queries::{find_postgres, list_unresolved_postgres};
use crate::database::DatabaseStore;

mod errors;
mod mapping;
mod mutations;
mod queries;

impl AdminRuntimeCommandStore for DatabaseStore {
    fn find(
        &self,
        command_id: CommandId,
    ) -> ApplicationFuture<'_, Option<AdminRuntimeStoredCommand>> {
        Box::pin(find_postgres(self, command_id))
    }

    fn list_unresolved(&self) -> ApplicationFuture<'_, Vec<AdminRuntimeStoredCommand>> {
        Box::pin(list_unresolved_postgres(self))
    }

    fn insert_pending(
        &self,
        command: AdminRuntimeStoredCommand,
    ) -> ApplicationFuture<'_, AdminRuntimeStoredCommand> {
        Box::pin(insert_pending_postgres(self, command))
    }

    fn apply(
        &self,
        command_id: CommandId,
        request_hash: RequestHash,
        audit: AdminRuntimeAuditRecord,
        applied_at: Timestamp,
    ) -> ApplicationFuture<'_, AdminRuntimeStoredCommand> {
        Box::pin(apply_postgres(self, command_id, request_hash, audit, applied_at))
    }

    fn mark_unknown(
        &self,
        command_id: CommandId,
        request_hash: RequestHash,
        category: String,
        updated_at: Timestamp,
    ) -> ApplicationFuture<'_, AdminRuntimeStoredCommand> {
        Box::pin(mark_unknown_postgres(self, command_id, request_hash, category, updated_at))
    }

    fn reopen(
        &self,
        command_id: CommandId,
        request_hash: RequestHash,
        updated_at: Timestamp,
    ) -> ApplicationFuture<'_, AdminRuntimeStoredCommand> {
        Box::pin(reopen_postgres(self, command_id, request_hash, updated_at))
    }
}
