//! 追加审计记录 `audit_records` 的唯一 INSERT。
//!
//! 保护不变量 3、8：审计与业务事实同事务追加、只追加不改写；取值由各调用方原样给出，本模块不推导、
//! 不归一任何字段。写入失败在执行处接入审计失败分类。

use auction_time::Timestamp;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::operations::audit_health::AuditWriteResult as _;

/// `occurred_at` 的来源。
#[derive(Debug, Clone, Copy)]
pub(crate) enum AuditTime {
    /// 事务开始时刻（与列默认值一致）。
    TransactionDefault,
    /// 写入时刻的数据库墙上时钟。
    Clock,
    /// 调用方冻结的业务时刻。
    At(Timestamp),
}

/// 一条审计记录的全部列。
pub(crate) struct AuditRow<'a> {
    pub(crate) id: Uuid,
    pub(crate) occurred_at: AuditTime,
    pub(crate) actor_type: &'a str,
    pub(crate) actor_id: &'a str,
    pub(crate) action: &'a str,
    pub(crate) entity_type: &'a str,
    pub(crate) entity_id: &'a str,
    pub(crate) result: &'a str,
    pub(crate) request_id: Option<&'a str>,
    pub(crate) source: &'a str,
    pub(crate) metadata: Value,
}

/// 在调用方事务内追加一条审计记录。
pub(crate) async fn insert_audit(
    connection: &mut PgConnection,
    row: AuditRow<'_>,
) -> Result<(), sqlx::Error> {
    let (at, wall_clock) = match row.occurred_at {
        AuditTime::TransactionDefault => (None, false),
        AuditTime::Clock => (None, true),
        AuditTime::At(at) => (Some(at), false),
    };
    sqlx::query(
        "INSERT INTO public.audit_records
            (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id, result,
             request_id, source, metadata)
         VALUES ($1, COALESCE($2::timestamptz, CASE WHEN $3 THEN clock_timestamp()
                                               ELSE transaction_timestamp() END),
                 $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(row.id)
    .bind(at)
    .bind(wall_clock)
    .bind(row.actor_type)
    .bind(row.actor_id)
    .bind(row.action)
    .bind(row.entity_type)
    .bind(row.entity_id)
    .bind(row.result)
    .bind(row.request_id)
    .bind(row.source)
    .bind(row.metadata)
    .execute(connection)
    .await
    .record_audit_failure()?;
    Ok(())
}
