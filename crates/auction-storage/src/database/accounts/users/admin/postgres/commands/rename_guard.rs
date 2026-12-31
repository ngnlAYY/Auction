//! CLI 改名的事务内门禁与只读预演：撞名与未完结义务。
//!
//! 门禁在 Admin 改名事务内、用户行 `FOR UPDATE` 之后执行，与改名同一 Serializable 快照，
//! 并发入队的新义务会使读集冲突并按 40001 有界重试。预演不加锁，只供运维参考。

use auction_application::admin::{AdminUserError, AdminUserOpenCount, AdminUserRenamePreview};
use auction_application::core::ApplicationError;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::database::accounts::users::admin::admin_error;
use crate::database::accounts::users::admin::postgres::mapping::{
    map_postgres_user, map_storage_error,
};

struct OpenWork {
    obligations: Vec<AdminUserOpenCount>,
    deliveries: Vec<AdminUserOpenCount>,
}

/// 新名字（大小写不敏感）是否被其他用户的 username 或 game_player_id 占用。
async fn name_taken_by_other(
    connection: &mut PgConnection,
    user_id: Uuid,
    next_username: &str,
) -> Result<bool, ApplicationError> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.users
             WHERE (lower(username) = lower($1) OR lower(game_player_id) = lower($1))
               AND id <> $2)",
    )
    .bind(next_username)
    .bind(user_id)
    .fetch_one(connection)
    .await
    .map_err(map_storage_error)
}

/// 未了结的买方/退款类义务（收件人履约时读当前 username）、以旧名冻结收件人的卖方义务
/// （货款与退回装备仍寄往旧名，旧名释放后会寄给新的持有人）与以旧名为收件人的在途投递。
///
/// 义务口径与履约活动入口（迁移 000110 的 `settlement_obligation_fulfillments_open_idx`）一致：
/// 履约不是 `satisfied` 且不带或有未激活标记。每个成交 lot 都给买家留一条从未激活的或有退款
/// （`pending` 且 `dormant`），计入它会让成交过的用户永远不能改名；它日后被激活时按届时的用户名
/// 寄出。尚无履约行的义务只要不是 `contingent` 也算未完结，状态记为 `no_fulfillment`。被恢复收口
/// 精确终结的 `failed`（收回、取消、COD 退回达上限、装备收回；判定只用
/// `recovery_closed_fulfillment_sql!` 一份）是业务终态、永不再变，同样不计入，否则违约过的买家永远
/// 不能改名。其余 `failed` 与 `manual_reconcile` 有意保守地计入，这类用户的改名交给人工判断。
async fn open_work(
    connection: &mut PgConnection,
    user_id: Uuid,
    previous_username: &str,
) -> Result<OpenWork, ApplicationError> {
    let obligations = counts(
        sqlx::query(concat!(
            "SELECT COALESCE(f.execution_state, 'no_fulfillment') AS state, count(*) AS count
             FROM public.settlement_obligations o
             LEFT JOIN public.settlement_obligation_fulfillments f ON f.obligation_id = o.id
             WHERE (o.recipient_user_id = $1 OR lower(o.recipient_game_identity) = lower($2))
               AND CASE WHEN f.obligation_id IS NULL THEN o.business_state <> 'contingent'
                        ELSE f.execution_state <> 'satisfied' AND NOT f.dormant AND NOT ",
            crate::database::settlement::fulfillment::recovery_closed_fulfillment_sql!("o", "f"),
            " END
             GROUP BY 1 ORDER BY 1",
        ))
        .bind(user_id)
        .bind(previous_username)
        .fetch_all(&mut *connection)
        .await
        .map_err(map_storage_error)?,
    )?;
    let deliveries = counts(
        sqlx::query(
            "SELECT status AS state, count(*) AS count
             FROM public.deliveries
             WHERE recipient = $1
               AND status IN ('prepared', 'pending', 'claimed', 'sending', 'manual_reconcile')
             GROUP BY 1 ORDER BY 1",
        )
        .bind(previous_username)
        .fetch_all(&mut *connection)
        .await
        .map_err(map_storage_error)?,
    )?;
    Ok(OpenWork { obligations, deliveries })
}

fn counts(rows: Vec<sqlx::postgres::PgRow>) -> Result<Vec<AdminUserOpenCount>, ApplicationError> {
    rows.iter()
        .map(|row| {
            Ok(AdminUserOpenCount {
                state: row.try_get("state").map_err(map_storage_error)?,
                count: row.try_get("count").map_err(map_storage_error)?,
            })
        })
        .collect()
}

fn describe(items: &[AdminUserOpenCount]) -> String {
    items.iter().map(|item| format!("{}={}", item.state, item.count)).collect::<Vec<_>>().join(",")
}

/// 改名前置门禁。保护不变量 2、4、6：撞名与未完结义务一律失败关闭——买方类义务的收件人在履约时
/// 读取 `users.username`，改名会把货款与装备改投给运维填写的新名字；唯一键只作最后兜底。
pub(super) async fn ensure_rename_allowed(
    connection: &mut PgConnection,
    user_id: Uuid,
    previous_username: &str,
    next_username: &str,
) -> Result<(), ApplicationError> {
    if name_taken_by_other(connection, user_id, next_username).await? {
        return Err(admin_error(AdminUserError::Conflict));
    }
    let work = open_work(connection, user_id, previous_username).await?;
    if work.obligations.is_empty() && work.deliveries.is_empty() {
        return Ok(());
    }
    Err(admin_error(AdminUserError::OpenObligations {
        detail: format!(
            "结算义务[{}] 投递[{}]",
            describe(&work.obligations),
            describe(&work.deliveries)
        ),
    }))
}

/// 只读改名预演；不加锁，写入事务会在行锁内重新检查。
pub(crate) async fn preview_rename_postgres(
    store: &crate::database::DatabaseStore,
    user_id: Uuid,
    next_username: String,
) -> Result<AdminUserRenamePreview, ApplicationError> {
    let mut transaction = store.pool().begin_read_snapshot().await.map_err(map_storage_error)?;
    let row = sqlx::query(
        "SELECT id, username, forum_account_id, status, key_status, state_version,
                created_at, updated_at
         FROM public.users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(map_storage_error)?
    .ok_or_else(|| admin_error(AdminUserError::NotFound))?;
    let user = map_postgres_user(&row)?;
    let name_available = !name_taken_by_other(&mut transaction, user_id, &next_username).await?;
    let work = open_work(&mut transaction, user_id, &user.username).await?;
    let leading_open_lots = sqlx::query_scalar(
        "SELECT count(*) FROM public.lots
         WHERE leader_user_id = $1 AND status IN ('pending', 'live')",
    )
    .bind(user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(map_storage_error)?;
    transaction.commit().await.map_err(map_storage_error)?;
    Ok(AdminUserRenamePreview {
        user,
        name_available,
        open_settlement_obligations: work.obligations,
        open_deliveries: work.deliveries,
        leading_open_lots,
    })
}
