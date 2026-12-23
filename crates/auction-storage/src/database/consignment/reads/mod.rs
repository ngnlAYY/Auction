//! 寄售读端口与持久补扫游标。

mod availability;
mod catalog;
mod commands;
mod commands_v2;
mod deposits;
mod maintenance;
pub(crate) mod orders;
mod private;
mod projection;
mod stuck_exits;
mod v2;

#[cfg(feature = "test-db")]
mod test_access;

pub(in crate::database::consignment) use catalog::publicly_listed;

use auction_application::consignment::{ConsignmentError, ListingPageWindow};
use auction_time::Timestamp;
use sqlx::{Postgres, QueryBuilder};

use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::pool::TrackedTransaction;

pub(in crate::database::consignment) fn unavailable<T>(_: T) -> ConsignmentError {
    ConsignmentError::Unavailable
}

pub(in crate::database::consignment) fn storage_error(error: sqlx::Error) -> ConsignmentError {
    WriteError::from(error).into_application()
}

pub(in crate::database::consignment) async fn snapshot(
    store: &DatabaseStore,
    require_admission: bool,
) -> Result<(TrackedTransaction<'static, Postgres>, Timestamp), ConsignmentError> {
    let mut tx = store.pool().begin_read_snapshot().await.map_err(storage_error)?;
    // 第一条读语句固定 MVCC 快照及同页、总数共用的截止比较时刻，并在同一次往返里设置事务内的语句 / 锁
    // 等待上限（`set_config(.., true)`，与 `set_read_only_limits` 同取值）；上限对本语句自身不生效，
    // 但它只读一行单例。
    let sql = if require_admission {
        // 单例应由迁移创建；缺行即无结果、报错失败关闭。公开端口将依赖缺失和合法的空目录区分开。
        "SELECT clock_timestamp(), set_config('statement_timeout', '5s', true),
                set_config('lock_timeout', '1s', true)
         FROM public.consignment_lookup_control WHERE id = 1"
    } else {
        "SELECT clock_timestamp(), set_config('statement_timeout', '5s', true),
                set_config('lock_timeout', '1s', true)"
    };
    let as_of = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.map_err(storage_error)?;
    Ok((tx, as_of))
}

fn page_order(query: &mut QueryBuilder<Postgres>, window: ListingPageWindow) {
    query
        .push(" ORDER BY l.updated_at DESC, l.id DESC LIMIT ")
        .push_bind(i64::from(window.page_size()))
        .push(" OFFSET ")
        .push_bind(i64::from(window.offset()));
}
