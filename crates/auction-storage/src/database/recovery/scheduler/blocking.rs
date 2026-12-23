//! 恢复记录阻断投影的共用 SQL 片段：哪些动作仍算阻断、哪些阻断码不随动作重算。动作完成投影、
//! 召回与提醒收口、投递重试与发送证明恢复都引用这里，口径只有一份。

/// 动作 `$action` 是否仍阻断它的父恢复记录 `$recovery`（两者都是调用方 SQL 里的表别名）。
///
/// 失败或人工核对的动作算阻断；付款提醒只在 `payment_overdue` 阶段是有效动作：离开该阶段（退件
/// 收回、重寄后重新等待付款）后它既不阻断也不派发，重回逾期时由到期推进按它当时的状态重新投影。
/// 否则退件已被收回的记录会被一封寄不出去的“请付款”提醒重新挡住（不变量 6：阻断只表达当前
/// 仍需处理的事实）。
macro_rules! action_blocks_recovery {
    ($action:literal, $recovery:literal) => {
        concat!(
            "(",
            $action,
            ".execution_state IN ('failed', 'manual_reconcile') AND NOT (",
            $action,
            ".kind = 'payment_reminder' AND ",
            $recovery,
            ".stage <> 'payment_overdue'))"
        )
    };
}
pub(crate) use action_blocks_recovery;

/// 不由动作状态决定、按动作重算阻断时必须原样保留的阻断码（`IN (...)` 的列表正文）：退件归属
/// 不成立、退件证据不符、重挂受限，以及 Admin 判 COD 失败后又到退件。它们各有自己的解除入口。
macro_rules! preserved_blocking_codes {
    () => {
        "'send_unattributed', 'evidence_mismatch', 'relist_season_closed', \
         'relist_equipment_held', 'cod_delivery_admin_failed'"
    };
}
pub(crate) use preserved_blocking_codes;
