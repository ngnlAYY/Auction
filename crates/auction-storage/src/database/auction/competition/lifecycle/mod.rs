//! PostgreSQL 拍卖生命周期事务适配；事务边界与重试由父模块统一装配。

use auction_application::auction::{
    AuctionLifecycleCommand, AuctionLifecycleContext, AuctionLifecyclePlan, AuctionLifecycleResult,
    AuctionLifecycleTransaction, AuctionLifecycleWriteSummary,
};
use auction_application::core::{CompetitionSnapshot, CompetitionTransactionError};
use auction_domain::{AuctionId, LotId};
use sqlx::Row;

use super::mapping::map_sql_error;
use crate::database::auction::competition::PostgresCompetitionTransaction;

pub(super) mod context;
pub(super) mod plan;
pub(super) mod record;

use context::load_lifecycle_context_postgres;
use plan::apply_lifecycle_plan_postgres;
use record::append_lifecycle_record_inner;

#[expect(
    clippy::manual_async_fn,
    reason = "端口方法以 impl Future + Send 声明；实现保持同一签名，让 Send 约束在实现处可见"
)]
impl AuctionLifecycleTransaction for PostgresCompetitionTransaction {
    fn load_lifecycle_context_for_update(
        &mut self,
        auction_id: AuctionId,
    ) -> impl Future<Output = Result<Option<AuctionLifecycleContext>, CompetitionTransactionError>> + Send
    {
        async move { load_lifecycle_context_postgres(self, auction_id).await }
    }

    fn apply_lifecycle_plan(
        &mut self,
        command: &AuctionLifecycleCommand,
        plan: &AuctionLifecyclePlan,
    ) -> impl Future<Output = Result<AuctionLifecycleWriteSummary, CompetitionTransactionError>> + Send
    {
        async move { apply_lifecycle_plan_postgres(self, command, plan).await }
    }

    fn list_final_lot_ids_for_update(
        &mut self,
        auction_id: AuctionId,
    ) -> impl Future<Output = Result<Vec<LotId>, CompetitionTransactionError>> + Send {
        async move {
            let rows = {
                let transaction = self.transaction_mut();
                sqlx::query(
                    "SELECT id FROM public.lots
                     WHERE auction_id = $1 AND status = 'live'
                     ORDER BY lot_number
                     FOR UPDATE",
                )
                .bind(auction_id.as_uuid())
                .fetch_all(&mut **transaction)
                .await
                .map_err(map_sql_error)?
            };
            rows.into_iter()
                .map(|row| row.try_get("id").map(LotId::from_uuid).map_err(map_sql_error))
                .collect()
        }
    }

    fn load_final_lot_for_update(
        &mut self,
        lot_id: LotId,
    ) -> impl Future<Output = Result<CompetitionSnapshot, CompetitionTransactionError>> + Send {
        async move { self.load_for_final_transition_inner(lot_id).await }
    }

    fn append_lifecycle_record(
        &mut self,
        command: &AuctionLifecycleCommand,
        context: &AuctionLifecycleContext,
        plan: &AuctionLifecyclePlan,
        result: &AuctionLifecycleResult,
        write_summary: AuctionLifecycleWriteSummary,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        async move {
            append_lifecycle_record_inner(self, command, context, plan, result, write_summary).await
        }
    }
}
