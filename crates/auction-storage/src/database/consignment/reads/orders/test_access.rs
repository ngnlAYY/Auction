//! 订单阶段变更入口的 PG 测试窄入口；只在 `test-db` 构建。

use auction_application::consignment::{ConsignmentError, ListingWorld, OrderRole};
use sqlx::PgConnection;
use uuid::Uuid;

use super::ORDER_PROJECTION_VERSION;
use super::events::record_order_stage_change_in_tx;
use super::private::{ORDERING, Scope, candidates};
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::reads::{snapshot, storage_error};

const EXPLAIN: &str = "EXPLAIN (ANALYZE, BUFFERS) ";

impl DatabaseStore {
    /// 订单持久行的当前投影口径版本，供测试构造或核对持久行。
    pub const TEST_ORDER_PROJECTION_VERSION: i16 = ORDER_PROJECTION_VERSION;

    /// 在测试持有的事务里调用订单阶段变更入口（事件 + 权利刷新）；提交或回滚由测试决定。
    pub async fn test_record_order_stage_change(
        conn: &mut PgConnection,
        contract_id: Uuid,
    ) -> Result<(), ConsignmentError> {
        let now = database_now(&mut *conn).await.map_err(WriteError::into_application)?;
        record_order_stage_change_in_tx(conn, contract_id, now)
            .await
            .map_err(WriteError::into_application)
    }

    /// 同 `test_record_order_stage_change`，但把并发中止（40001 / 40P01）报为 `Ok(true)`、成功报为
    /// `Ok(false)`，供隔离级别用例区分“后到者得到序列化失败”与其他失败。
    pub async fn test_order_stage_change_conflicted(
        conn: &mut PgConnection,
        contract_id: Uuid,
    ) -> Result<bool, ConsignmentError> {
        let now = database_now(&mut *conn).await.map_err(WriteError::into_application)?;
        match record_order_stage_change_in_tx(conn, contract_id, now).await {
            Ok(()) => Ok(false),
            Err(WriteError::RetryConflict) => Ok(true),
            Err(error) => Err(error.into_application()),
        }
    }

    /// 生产候选合同查询（`candidates` + `ORDERING`）取回的前 `limit` 个合同 ID 与总数，供与旧写法比对。
    pub async fn test_order_candidate_ids(
        &self,
        user_id: Option<Uuid>,
        role: Option<OrderRole>,
        world: Option<ListingWorld>,
        limit: i64,
    ) -> Result<(Vec<Uuid>, u64), ConsignmentError> {
        let (mut tx, _) = snapshot(self, false).await?;
        let scope = Scope { user_id, role, world };
        let mut page = candidates("SELECT c.contract_id", &scope);
        page.push(ORDERING).push(" LIMIT ").push_bind(limit);
        let ids = page.build_query_scalar().fetch_all(&mut *tx).await.map_err(storage_error)?;
        let total: i64 = candidates("SELECT count(*)", &scope)
            .build_query_scalar()
            .fetch_one(&mut *tx)
            .await
            .map_err(storage_error)?;
        tx.commit().await.map_err(storage_error)?;
        Ok((ids, total.cast_unsigned()))
    }

    /// 同一候选查询的取页与计数执行计划（`EXPLAIN (ANALYZE, BUFFERS)`）。
    pub async fn test_order_candidate_plans(
        &self,
        user_id: Option<Uuid>,
        role: Option<OrderRole>,
        world: Option<ListingWorld>,
        limit: i64,
    ) -> Result<Vec<(&'static str, Vec<String>)>, ConsignmentError> {
        let (mut tx, _) = snapshot(self, false).await?;
        let scope = Scope { user_id, role, world };
        let mut page = candidates(&format!("{EXPLAIN}SELECT c.contract_id"), &scope);
        page.push(ORDERING).push(" LIMIT ").push_bind(limit);
        let page_plan =
            page.build_query_scalar().fetch_all(&mut *tx).await.map_err(storage_error)?;
        let count_plan = candidates(&format!("{EXPLAIN}SELECT count(*)"), &scope)
            .build_query_scalar()
            .fetch_all(&mut *tx)
            .await
            .map_err(storage_error)?;
        tx.commit().await.map_err(storage_error)?;
        Ok(vec![("page", page_plan), ("count", count_plan)])
    }
}
