//! 后继场次的时间槽计算：冻结周链与早鸟替代。

use auction_domain::{AuctionId, AuctionScheduleCalendar, CommandId, legacy_natural_key_uuid};
use auction_domain::{AuctionScheduleSlot, AuctionScheduleSource, AuctionScheduleTimes};
use auction_time::Duration;
use jiff::ToSpan;
use jiff::civil;
use serde::Serialize;

use super::lifecycle_state;
use crate::errors::ApplicationError;
use crate::ports::auction::{
    AuctionLifecycleContext, AuctionPolicyTemplate, AuctionPreviewSuccessorPlan,
};
use crate::ports::core::RequestHash;

/// 冻结周链遇到早鸟替代时向后顺延的最大周数，覆盖约两年。
const MAX_SUPPRESSED_WEEKS: i64 = 106;

/// 开拍或取消 Preview 时计算下一期草稿的时段与稳定身份。
/// 常规周后继沿用冻结来源的七天规则；启用早鸟期时，被早鸟覆盖期替代的周时段继续顺延，
/// 早鸟场次更早时改用早鸟场次，早鸟场次之后按启动期有效的周计划恢复。
pub(super) fn successor_plan(
    context: &AuctionLifecycleContext,
    policy: &AuctionPolicyTemplate,
    calendar: Option<&AuctionScheduleCalendar>,
    now: auction_time::Timestamp,
) -> Result<AuctionPreviewSuccessorPlan, ApplicationError> {
    // 后继是新聚合：使用当前有效模板，旧聚合与已接受命令仍按冻结事实重放。
    policy.validate()?;
    let next = next_slot(context, calendar, now)?;
    let NextSlot { local_week, source: schedule_source, times } = next;
    let early_bird_slot = schedule_source.as_ref().and_then(|source| source.early_bird);
    // 常规周的周标签只用于唯一性与显示：目标周已被 active 轮次占用时顺延到下一个未占用的周一，
    // 计划时间不变。早鸟场次以槽位为身份（日历事实），不顺延，占用由存储层失败关闭。
    let local_week = if early_bird_slot.is_some() {
        local_week
    } else {
        unoccupied_week(local_week, &context.occupied_local_weeks)?
    };
    // 赛季前场次冻结 24 小时付款期限的 v2 恢复策略；其余场次沿用模板。
    let pre_season_policy;
    let policy = if early_bird_slot.is_some_and(|slot| slot.is_pre_season()) {
        pre_season_policy = policy.for_pre_season();
        &pre_season_policy
    } else {
        policy
    };
    // 窗口内早鸟场次在赛季开始前拒收装备；日历缺失时来源不会带早鸟身份。
    let intake_opens_at = match (
        early_bird_slot,
        calendar.and_then(|calendar| calendar.early_bird_for(&context.world_id)),
    ) {
        (Some(slot), Some(early_bird)) => early_bird.intake_opens_at(slot)?,
        _ => None,
    };
    let sequence =
        context.sequence.checked_add(1).ok_or_else(|| lifecycle_state("下一期拍卖序号溢出"))?;
    let local_week_text = local_week.strftime("%Y-%m-%d").to_string();
    // 不变量 1：后继身份只由前驱场次派生。一个前驱至多成功开拍一次或取消一次（两者互斥），所以
    // 至多派生一个后继，重放同一命令得到同一组 ID；目标周是否用过（含已取消的 missed 轮次）不影响
    // 身份，不会与旧行相撞。同周唯一性由存储层的 active 部分唯一索引保证。
    let predecessor = context.auction.id.as_uuid();
    let schedule_id = |kind: &str| {
        legacy_natural_key_uuid(
            "auction-schedule",
            &[kind.as_bytes(), b"successor", predecessor.as_bytes()],
        )
    };
    let round_id = schedule_id("round");
    let auction_id = AuctionId::from_uuid(schedule_id("auction"));
    let create_command_id = CommandId::from_uuid(schedule_id("create-command"));
    let title = format!("{} #{}", context.world_id, sequence);

    #[derive(Serialize)]
    struct ScheduledCreateRequest<'a> {
        world_id: &'a str,
        sequence: i64,
        local_week: &'a str,
        preview_due_at: auction_time::Timestamp,
        open_due_at: auction_time::Timestamp,
        scheduled_end_at: auction_time::Timestamp,
        policy: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        schedule_source: &'a Option<auction_domain::AuctionScheduleSource>,
    }
    let create_request_hash = RequestHash::from_request(
        "scheduled_auction_create",
        auction_id.as_uuid(),
        &ScheduledCreateRequest {
            world_id: &context.world_id,
            sequence,
            local_week: &local_week_text,
            preview_due_at: times.preview_due_at,
            open_due_at: times.open_due_at,
            scheduled_end_at: times.scheduled_end_at,
            policy: policy.snapshot(times.scheduled_end_at),
            schedule_source: &schedule_source,
        },
    )?;

    Ok(AuctionPreviewSuccessorPlan {
        policy: policy.clone(),
        schedule_source,
        round_id,
        auction_id,
        create_command_id,
        create_request_hash,
        local_week,
        sequence,
        title,
        preview_due_at: times.preview_due_at,
        open_due_at: times.open_due_at,
        scheduled_end_at: times.scheduled_end_at,
        intake_opens_at,
    })
}

/// 后继时段；没有来源的历史轮次只保留 UTC 时间。
struct NextSlot {
    local_week: civil::Date,
    source: Option<AuctionScheduleSource>,
    times: AuctionScheduleTimes,
}

impl From<AuctionScheduleSlot> for NextSlot {
    fn from(slot: AuctionScheduleSlot) -> Self {
        Self { local_week: slot.local_week, source: Some(slot.source), times: slot.times }
    }
}

fn next_slot(
    context: &AuctionLifecycleContext,
    calendar: Option<&AuctionScheduleCalendar>,
    now: auction_time::Timestamp,
) -> Result<NextSlot, ApplicationError> {
    let origin_early_bird =
        context.schedule_source.as_ref().is_some_and(|source| source.early_bird.is_some());
    // 下一期预览不早于本场计划结束，避免计划内两场同时竞价；开拍迟到时以实际时刻为准。
    let floor = context.policy_scheduled_end_at.max(now);
    let Some(calendar) = calendar else {
        // 周排期未启用时没有日历：早鸟场次按原本地钟点顺延一周并退回周身份，其余保持原规则。
        return if origin_early_bird {
            early_bird_fallback(context, floor)
        } else {
            frozen_weekly_not_before(context, floor)
        };
    };
    let early_bird = calendar.early_bird_for(&context.world_id);
    let suppressed = |times: &AuctionScheduleTimes| {
        early_bird.is_some_and(|calendar| calendar.suppresses(&context.world_id, times))
    };
    let weekly = if origin_early_bird {
        // 早鸟链没有冻结的周来源，按启动期有效周计划恢复，与 bootstrap 的创建规则一致。
        calendar.weekly().first_slot_from(floor, suppressed)?.into()
    } else {
        let base = weeks_not_before(context, floor).max(1);
        let mut weeks = base;
        loop {
            let candidate = frozen_weekly(context, weeks)?;
            if candidate.times.preview_due_at >= floor && !suppressed(&candidate.times) {
                break candidate;
            }
            weeks += 1;
            if weeks > base.saturating_add(MAX_SUPPRESSED_WEEKS) {
                return Err(lifecycle_state("早鸟期替代后找不到下一周时段"));
            }
        }
    };
    let Some(early_bird) = early_bird else {
        return Ok(weekly);
    };
    match early_bird.first_session_from(&context.world_id, floor)? {
        Some(session) if session.times.preview_due_at < weekly.times.preview_due_at => {
            Ok(session.into())
        }
        _ => Ok(weekly),
    }
}

/// 冻结周链向后推进 `weeks` 周；历史轮次未保存时区来源时保留原 UTC 间隔，
/// 不能用当前配置重解释已冻结计划。
fn frozen_weekly(
    context: &AuctionLifecycleContext,
    weeks: i64,
) -> Result<NextSlot, ApplicationError> {
    let local_week = checked_add_days(current_week(context), 7 * weeks, "下一期周日期超出范围")?;
    if let Some(source) = &context.schedule_source {
        let mut next = source.clone();
        for _ in 0..weeks {
            next = next.next_week()?;
        }
        let times = next.resolve()?;
        return Ok(NextSlot { local_week, source: Some(next), times });
    }
    let shift = |value: auction_time::Timestamp, message| {
        value.checked_add_signed(Duration::days(7 * weeks)).ok_or_else(|| lifecycle_state(message))
    };
    Ok(NextSlot {
        local_week,
        source: None,
        times: AuctionScheduleTimes {
            preview_due_at: shift(context.preview_scheduled_at, "下一期预览时间超出范围")?,
            open_due_at: shift(context.scheduled_open_at, "下一期开拍时间超出范围")?,
            scheduled_end_at: shift(context.policy_scheduled_end_at, "下一期结束时间超出范围")?,
        },
    })
}

/// 冻结周链不早于 `floor` 的起始周数：周槽固定相隔七天，先按迟到时长定位，再由真实时区结果校正。
fn weeks_not_before(context: &AuctionLifecycleContext, floor: auction_time::Timestamp) -> i64 {
    const WEEK_SECONDS: i64 = 7 * 86_400;
    let late = floor.signed_duration_since(context.preview_scheduled_at).num_seconds().max(0);
    late.saturating_add(WEEK_SECONDS - 1) / WEEK_SECONDS
}

/// 无日历时按冻结周链顺延到首个预览不早于 `floor` 的周；迟到开拍时以实际时刻为准，
/// 不能生成结束时间已过去的草稿（该草稿永远无法开拍）。
fn frozen_weekly_not_before(
    context: &AuctionLifecycleContext,
    floor: auction_time::Timestamp,
) -> Result<NextSlot, ApplicationError> {
    let base = weeks_not_before(context, floor).max(1);
    for weeks in base..=base.saturating_add(4) {
        let candidate = frozen_weekly(context, weeks)?;
        if candidate.times.preview_due_at >= floor {
            return Ok(candidate);
        }
    }
    Err(lifecycle_state("开拍迟到后找不到下一周时段"))
}

fn early_bird_fallback(
    context: &AuctionLifecycleContext,
    floor: auction_time::Timestamp,
) -> Result<NextSlot, ApplicationError> {
    let base = weeks_not_before(context, floor).max(1);
    for weeks in base..=base.saturating_add(4) {
        let local_week =
            checked_add_days(current_week(context), 7 * weeks, "下一期周日期超出范围")?;
        let source = context
            .schedule_source
            .as_ref()
            .ok_or_else(|| lifecycle_state("早鸟场次缺少排期来源"))?
            .shifted_local_days(7 * weeks)?;
        let times = source.resolve()?;
        if times.preview_due_at >= floor {
            return Ok(NextSlot { local_week, source: Some(source), times });
        }
    }
    Err(lifecycle_state("开拍迟到后找不到下一周时段"))
}

/// 从 `local_week` 起找第一个没有 active 常规周轮次的周一；上限与早鸟替代的顺延上限一致。
fn unoccupied_week(
    local_week: civil::Date,
    occupied: &[civil::Date],
) -> Result<civil::Date, ApplicationError> {
    let mut candidate = local_week;
    for _ in 0..=MAX_SUPPRESSED_WEEKS {
        if !occupied.contains(&candidate) {
            return Ok(candidate);
        }
        candidate = checked_add_days(candidate, 7, "下一期周日期超出范围")?;
    }
    Err(lifecycle_state("找不到未被占用的下一期周标签"))
}

fn current_week(context: &AuctionLifecycleContext) -> civil::Date {
    context.scheduled_round_local_week.unwrap_or_else(|| {
        let date = context.preview_scheduled_at.to_utc_datetime().date();
        date - i64::from(date.weekday().to_monday_zero_offset()).days()
    })
}

fn checked_add_days(
    value: civil::Date,
    days: i64,
    message: &str,
) -> Result<civil::Date, ApplicationError> {
    jiff::Span::new()
        .try_days(days)
        .and_then(|span| value.checked_add(span))
        .ok()
        .ok_or_else(|| lifecycle_state(message))
}

#[cfg(test)]
mod tests {
    use auction_domain::{
        Auction, AuctionEarlyBirdConfig, AuctionId, AuctionScheduleCalendar, AuctionStatus,
        AuctionWeeklySchedule,
    };
    use auction_time::{Duration, Timestamp};
    use jiff::civil;
    use uuid::Uuid;

    use super::successor_plan;
    use crate::ports::auction::{AuctionLifecycleContext, AuctionPolicyTemplate};

    fn at(value: &str) -> Timestamp {
        Timestamp::parse_from_rfc3339(value).expect("测试时间必须合法")
    }

    fn weekly_context() -> AuctionLifecycleContext {
        let created_at = at("2026-11-01T12:00:00Z");
        AuctionLifecycleContext {
            auction: Auction {
                id: AuctionId::from_uuid(Uuid::from_u128(1)),
                title: "world-main #7".to_owned(),
                status: AuctionStatus::Preview,
                state_version: 3,
                created_at,
                updated_at: created_at,
                scheduled_end_at: None,
                effective_end_at: None,
                cancelled_at: None,
                cancelled_reason: None,
                cancelled_by: None,
            },
            world_id: "world-main".to_owned(),
            world_enabled: true,
            sequence: 7,
            preview_scheduled_at: at("2026-11-02T12:00:00Z"),
            scheduled_open_at: at("2026-11-07T12:00:00Z"),
            preview_opened_at: Some(at("2026-11-02T12:00:00Z")),
            policy_scheduled_end_at: at("2026-11-08T12:00:00Z"),
            policy_final_phase_lead: Duration::minutes(15),
            preview_manual_open: false,
            preview_revision: 1,
            opened_at: None,
            final_phase_at: None,
            settled_at: None,
            scheduled_round_local_week: Some(civil::date(2026, 11, 2)),
            schedule_source: None,
            occupied_local_weeks: Vec::new(),
            lot_count: 0,
        }
    }

    /// 后继身份只由前驱场次派生：同一前驱重放得到同一组 ID，换前驱则全部不同；与目标周无关，
    /// 所以目标周留有已取消轮次时不会撞旧行。向量冻结派生算法，改动即破坏已写入命令的重放。
    #[test]
    fn successor_identities_derive_from_predecessor_and_match_frozen_vectors() {
        let now = at("2026-11-07T12:00:00Z");
        let policy = AuctionPolicyTemplate::default();
        let plan = successor_plan(&weekly_context(), &policy, None, now).expect("周后继必须可计算");
        assert_eq!(plan.local_week, civil::date(2026, 11, 9));
        assert_eq!(plan.round_id.to_string(), "7e62fc37-3616-5bed-8d53-9bc77ba66941");
        assert_eq!(plan.auction_id.to_string(), "25c52f2c-3597-5519-abc6-b92a1f0af961");
        assert_eq!(plan.create_command_id.to_string(), "d5b9b4e4-33c0-568a-aa2c-4dc25c7d98e1");

        // 迟到开拍让目标周变化，身份不变。
        let late = successor_plan(&weekly_context(), &policy, None, at("2026-11-20T12:00:00Z"))
            .expect("迟到开拍的后继必须可计算");
        assert_ne!(late.local_week, plan.local_week);
        assert_eq!(late.round_id, plan.round_id);
        assert_eq!(late.auction_id, plan.auction_id);
        assert_eq!(late.create_command_id, plan.create_command_id);

        let mut other = weekly_context();
        other.auction.id = AuctionId::from_uuid(Uuid::from_u128(2));
        let other = successor_plan(&other, &policy, None, now).expect("周后继必须可计算");
        assert_ne!(other.round_id, plan.round_id);
        assert_ne!(other.auction_id, plan.auction_id);
        assert_ne!(other.create_command_id, plan.create_command_id);
    }

    /// 目标周已有 active 常规周轮次时只顺延周标签，计划时间仍是下一时段。
    #[test]
    fn occupied_target_week_shifts_label_but_keeps_times() {
        let now = at("2026-11-07T12:00:00Z");
        let policy = AuctionPolicyTemplate::default();
        let free = successor_plan(&weekly_context(), &policy, None, now).expect("周后继必须可计算");
        let mut context = weekly_context();
        context.occupied_local_weeks = vec![civil::date(2026, 11, 9), civil::date(2026, 11, 16)];
        let shifted = successor_plan(&context, &policy, None, now).expect("周后继必须可计算");
        assert_eq!(shifted.local_week, civil::date(2026, 11, 23));
        assert_eq!(shifted.preview_due_at, free.preview_due_at);
        assert_eq!(shifted.open_due_at, free.open_due_at);
        assert_eq!(shifted.scheduled_end_at, free.scheduled_end_at);
        assert_eq!(shifted.round_id, free.round_id);
    }

    /// 早鸟前驱的常规周后继从计划结束所在周找起，可以落在前驱自己的周标签：该周已有 active 常规
    /// 轮次时同样顺延，所以占用集合不能只取“晚于本场所在周”的周。
    #[test]
    fn early_bird_predecessor_shifts_past_its_own_occupied_week() {
        let season = civil::date(2026, 11, 2);
        let early_bird = AuctionEarlyBirdConfig {
            enabled: true,
            worlds: vec!["main".to_owned()],
            season_starts: vec!["11-02".to_owned()],
            window_days: 1,
            session_days: vec![1],
            pre_season_session: false,
            ..AuctionEarlyBirdConfig::default()
        }
        .active_calendar()
        .expect("早鸟配置必须合法")
        .expect("早鸟期已启用");
        // 周一 18:00 开拍、周二 18:00 结束的早鸟场次；常规周时段在周三预览。
        let session = early_bird.session(season, 1).expect("早鸟时段必须可计算");
        assert_eq!(session.local_week, season);
        let weekly =
            AuctionWeeklySchedule::new("UTC", (2, 0), (3, 0), (4, 0)).expect("周计划必须合法");
        let calendar = AuctionScheduleCalendar::new(weekly, Some(early_bird));
        let mut context = weekly_context();
        context.world_id = "main".to_owned();
        context.preview_scheduled_at = session.times.preview_due_at;
        context.scheduled_open_at = session.times.open_due_at;
        context.policy_scheduled_end_at = session.times.scheduled_end_at;
        context.scheduled_round_local_week = Some(session.local_week);
        context.schedule_source = Some(session.source.clone());
        let now = session.times.open_due_at;
        let policy = AuctionPolicyTemplate::default();

        let free = successor_plan(&context, &policy, Some(&calendar), now).expect("后继必须可计算");
        assert!(free.schedule_source.as_ref().is_some_and(|source| source.early_bird.is_none()));
        assert_eq!(free.local_week, session.local_week, "目标周就是前驱所在周");
        assert_eq!(free.preview_due_at, at("2026-11-04T00:00:00Z"));

        context.occupied_local_weeks = vec![session.local_week];
        let shifted =
            successor_plan(&context, &policy, Some(&calendar), now).expect("后继必须可计算");
        assert_eq!(shifted.local_week, civil::date(2026, 11, 9));
        assert_eq!(shifted.preview_due_at, free.preview_due_at);
        assert_eq!(shifted.scheduled_end_at, free.scheduled_end_at);
        assert_eq!(shifted.round_id, free.round_id);
    }

    /// 迟到开拍时后继的预览与结束时间都必须晚于当前时刻，否则草稿永远无法开拍并占住录入目标。
    #[test]
    fn late_open_successor_is_not_scheduled_in_the_past() {
        let now = at("2026-11-20T12:00:00Z");
        let plan = successor_plan(&weekly_context(), &AuctionPolicyTemplate::default(), None, now)
            .expect("迟到开拍的后继必须可计算");
        assert_eq!(plan.local_week, civil::date(2026, 11, 23));
        assert!(plan.preview_due_at >= now);
        assert!(plan.scheduled_end_at > now);
    }
}
