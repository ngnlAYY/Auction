//! PG18 测试对生产私有列表查询取执行计划。

use auction_application::consignment::{AdminListingQuery, ConsignmentError, PrivateListingQuery};

use crate::database::DatabaseStore;
use crate::database::consignment::reads::v2::query::list_query;
use crate::database::consignment::reads::{snapshot, storage_error};

const EXPLAIN: &str = "EXPLAIN (ANALYZE, BUFFERS) ";

impl DatabaseStore {
    /// 在夹具连接上测量 v2 本人与 Admin 列表的取页和计数查询；`filtered` 是 Admin 的世界与模式筛选。
    #[doc(hidden)]
    pub async fn test_consignment_read_plans(
        &self,
        owned: AdminListingQuery,
        filtered: PrivateListingQuery,
    ) -> Result<Vec<(&'static str, Vec<String>)>, ConsignmentError> {
        let (mut tx, as_of) = snapshot(self, false).await?;
        let (seller, listings) = (owned.seller_user_id, owned.listings);
        let mut results = Vec::new();
        for (name, mut sql) in [
            ("owned_page", list_query(as_of, listings, seller, false, true, EXPLAIN)),
            ("owned_count", list_query(as_of, listings, seller, false, false, EXPLAIN)),
            ("admin_seller", list_query(as_of, listings, seller, true, true, EXPLAIN)),
            ("admin_filtered", list_query(as_of, filtered, None, true, true, EXPLAIN)),
            ("admin_unfiltered", list_query(as_of, listings, None, true, true, EXPLAIN)),
            ("admin_count", list_query(as_of, listings, None, true, false, EXPLAIN)),
        ] {
            let plan = sql.build_query_scalar().fetch_all(&mut *tx).await.map_err(storage_error)?;
            results.push((name, plan));
        }
        tx.commit().await.map_err(storage_error)?;
        Ok(results)
    }
}
