//! Worker 调度共享阶段、命令、UUID、时间与错误映射。

use auction_application::scheduling::ScheduledRoundPhase;
use auction_domain::{CommandId, deterministic_uuid, legacy_natural_key_uuid};
use jiff::civil;
use uuid::Uuid;

/// 按字符数截断。截断点落在空白后时一并去掉尾随空白：落库列要求文本等于其 `btrim`。
pub(crate) fn bounded_text(value: String, max_chars: usize) -> String {
    match value.char_indices().nth(max_chars) {
        Some((end, _)) => value[..end].trim_end().to_owned(),
        None => value,
    }
}

/// 轮次在 world 内的身份片段：早鸟场次用时段键，常规周沿用 `YYYY-MM-DD`。
pub(crate) fn round_identity(local_week: civil::Date, slot_key: Option<&str>) -> String {
    slot_key.map_or_else(|| local_week.strftime("%Y-%m-%d").to_string(), str::to_owned)
}

/// 阶段命令 ID。`phase_command_key` 非空（同周或同槽位的非首个轮次）时 Preview/Open 由它派生，
/// 为空时沿用 world/周（槽位）派生：既有轮次的命令 ID 逐字节不变（不变量 1）。
pub(crate) fn command_id(
    create_command_id: Uuid,
    world_id: &str,
    round_identity: &str,
    phase_command_key: Option<&str>,
    phase: ScheduledRoundPhase,
) -> CommandId {
    let legacy_kind = match phase {
        ScheduledRoundPhase::Preview => Some("preview-command"),
        ScheduledRoundPhase::Open => Some("open-command"),
        ScheduledRoundPhase::Final => None,
    };
    if let Some(kind) = legacy_kind {
        // 常规周保持旧版 world/week 命令身份；同周多场的早鸟场次改用时段键，避免命令 ID 冲突。
        let identity = phase_command_key.unwrap_or(round_identity);
        return CommandId::from_uuid(legacy_natural_key_uuid(
            "auction-schedule",
            &[kind.as_bytes(), world_id.as_bytes(), identity.as_bytes()],
        ));
    }

    // 旧版周计划只拥有 preview/open 命令；Final 是新版持久化 lifecycle 的内部阶段。
    CommandId::from_uuid(deterministic_uuid(
        CommandId::from_uuid(create_command_id),
        "scheduled-final",
        1,
    ))
}

pub(crate) fn phase_from_completion(
    preview_completed: bool,
    open_completed: bool,
) -> ScheduledRoundPhase {
    if !preview_completed {
        ScheduledRoundPhase::Preview
    } else if !open_completed {
        ScheduledRoundPhase::Open
    } else {
        ScheduledRoundPhase::Final
    }
}

pub(crate) fn map_storage_error(error: sqlx::Error) -> auction_application::core::RepositoryError {
    crate::database::storage_failure(&error, "Worker 调度记录不存在", "Worker 调度数据库操作失败")
}

#[cfg(test)]
mod tests {
    use super::bounded_text;

    #[test]
    fn truncation_never_leaves_trailing_whitespace() {
        assert_eq!(bounded_text("失败 原因".to_owned(), 3), "失败");
        assert_eq!(bounded_text("失败 原因".to_owned(), 4), "失败 原");
        assert_eq!(bounded_text("失败".to_owned(), 512), "失败");
    }
}
