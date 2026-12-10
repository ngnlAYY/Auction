//! PostgreSQL Admin 装备录入 owner 的事务入口；事实、审计与 realtime 记录同属一个
//! `PostgresCompetitionTransaction`，由应用层在一个事务内按顺序调用。

use std::future::Future;

use auction_application::admin::{
    AdminIntakeRecord, AdminIntakeResult, AdminIntakeTransaction, AdminIntakeWrite,
};
use auction_application::core::CompetitionTransactionError;

use crate::database::auction::competition::PostgresCompetitionTransaction;

mod record;
mod write;

#[expect(
    clippy::manual_async_fn,
    reason = "端口方法以 impl Future + Send 声明；实现保持同一签名，让 Send 约束在实现处可见"
)]
impl AdminIntakeTransaction for PostgresCompetitionTransaction {
    fn add_admin_intake(
        &mut self,
        write: AdminIntakeWrite,
    ) -> impl Future<Output = Result<AdminIntakeResult, CompetitionTransactionError>> + Send {
        async move { write::add_admin_intake_inner(self, write).await }
    }

    fn append_admin_intake_record(
        &mut self,
        record: AdminIntakeRecord,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        async move { record::append_admin_intake_record_inner(self, record).await }
    }
}

fn failed(message: &str) -> CompetitionTransactionError {
    CompetitionTransactionError::Failed(message.to_owned())
}
