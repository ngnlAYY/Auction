//! Operations alert 各 owner 水位的安全读取。

use auction_application::core::ApplicationError;
use auction_application::operations::{
    OperationsAlertCollectionOverdueRead, OperationsAlertSnapshot,
};
use auction_time::Timestamp;

use crate::database::DatabaseStore;

mod accounts;
pub(super) mod fulfillment;
mod operations;
pub(super) mod settlement;

use self::accounts::{credential_snapshot, forum_snapshot, mail_snapshot, notification_snapshot};
use self::fulfillment::fulfillment_snapshot;
use self::operations::{lifecycle_snapshot, process_snapshot, reconciliation_snapshot};
use self::settlement::{delivery_snapshot, recovery_snapshot};

pub(crate) async fn snapshot_postgres(
    store: &DatabaseStore,
    now: Timestamp,
    collection: OperationsAlertCollectionOverdueRead,
) -> Result<OperationsAlertSnapshot, ApplicationError> {
    // 每个 source 独立读取；单个 owner 的查询失败只生成该 source 的 unavailable signal，
    // 不让一个损坏的履约/恢复投影掩盖 process 或 delivery 的告警。
    let heartbeat_store = store.clone();
    let process = available("process", process_snapshot(&heartbeat_store).await);
    let delivery = available("delivery", delivery_snapshot(store.pool(), now).await);
    // 长期未领取清单只随履约水位存在：履约读取失败时两者一起缺席。
    let (fulfillment, collection_overdue_items) =
        available("fulfillment", fulfillment_snapshot(store.pool(), now, collection).await)
            .map_or((None, Vec::new()), |(fulfillment, items)| (Some(fulfillment), items));
    let recovery = available("recovery", recovery_snapshot(store.pool(), now).await);
    let mail = available("mail", mail_snapshot(store.pool(), now).await);
    let credential = available("credential", credential_snapshot(store.pool()).await);
    let lifecycle = available("lifecycle", lifecycle_snapshot(store.pool(), now).await);
    let forum = available("forum", forum_snapshot(store.pool(), now).await);
    let notification = available("notification", notification_snapshot(store.pool(), now).await);
    let reconciliation = available("reconciliation", reconciliation_snapshot(store, now).await);
    Ok(OperationsAlertSnapshot {
        process,
        delivery,
        fulfillment,
        collection_overdue_items,
        recovery,
        mail,
        credential,
        lifecycle,
        forum,
        notification,
        reconciliation,
    })
}

/// 来源读取失败只让该来源缺席；丢弃前记录应用错误（已是 SQL 安全投影），供排查来源不可用。
fn available<T>(source: &'static str, result: Result<T, ApplicationError>) -> Option<T> {
    result.inspect_err(|error| tracing::warn!(source, %error, "运维告警来源读取失败")).ok()
}

/// 已处置终态的统一判据：当前 fence 上已有解除异常终态的追加处置事实。
///
/// `delivery_dispositions.resolves_alert` 在写入时按领域闭集固定，交付与通知两个来源共用
/// 同一事实，读侧不再按来源拼接专用排除谓词（Admin 判失败、装备损失、历史自寄、
/// 预检退役与操作者确认各自只写一行处置）。预检退役中当前只有失去资格的关注提醒解除
/// 失败计数，沿用迁移 `000088` 之前的口径；放开其余退役属有意改变判定，须用户批准。
pub(super) const UNDISPOSED: &str = "NOT EXISTS (
                    SELECT 1 FROM public.delivery_dispositions disposition
                    WHERE disposition.delivery_id = d.id
                      AND disposition.fencing_version = d.fencing_version
                      AND disposition.resolves_alert
                )";

fn age_seconds(now: Timestamp, observed_at: Option<Timestamp>) -> i64 {
    observed_at.map_or(0, |value| now.signed_duration_since(value).num_seconds().max(0))
}
