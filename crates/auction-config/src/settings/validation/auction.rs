//! 拍卖经济、结算和恢复策略校验。

use auction_domain::World;

use crate::settings::errors::ConfigError;
use crate::settings::{AuctionConfig, AuctionScheduleConfig};

pub(crate) fn validate_auction(config: &AuctionConfig) -> Result<(), ConfigError> {
    let policy = config.policy()?;
    if config.schedule.enabled {
        validate_schedule(&config.schedule)?;
    }
    validate_early_bird(&config.schedule)?;
    policy.validate().map_err(|_| ConfigError::InvalidAuctionConfig("经济、结算或恢复字段边界无效"))
}

impl AuctionScheduleConfig {
    /// 校验周计划与早鸟期，即使暂未启用也可检查候选；首次设置与正式 loader 共用同一规则。
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_schedule(self)?;
        validate_early_bird(self)
    }
}

fn validate_early_bird(schedule: &AuctionScheduleConfig) -> Result<(), ConfigError> {
    // 早鸟期即使未启用也完整校验；启用时必须依附已启用的周排期及其世界。
    schedule
        .early_bird
        .validate()
        .map_err(|_| ConfigError::InvalidAuctionConfig("auction.schedule.early_bird 字段无效"))?;
    if schedule.early_bird.enabled
        && (!schedule.enabled
            || schedule.early_bird.worlds.iter().any(|world| !schedule.worlds.contains(world)))
    {
        return Err(ConfigError::InvalidAuctionConfig(
            "auction.schedule.early_bird 启用时须启用 auction.schedule，且早鸟世界须包含在排期世界内",
        ));
    }
    Ok(())
}

fn validate_schedule(schedule: &AuctionScheduleConfig) -> Result<(), ConfigError> {
    if schedule.worlds.is_empty()
        || schedule.worlds.len() > 2
        || schedule.worlds.iter().any(|world| !World::is_code(world.as_str()))
        || schedule.worlds.windows(2).any(|pair| pair[0] == pair[1])
    {
        return Err(ConfigError::InvalidAuctionConfig("auction.schedule 字段无效"));
    }
    // 时区、星期表、钟点与“预览 + 120 分钟 <= 开拍 < 结束”只由领域周排期定义一次；
    // 配置层不再复制星期表或 120 分钟下限（与 `AuctionConfig::schedule_calendar` 同源）。
    auction_domain::AuctionWeeklySchedule::from_names(
        &schedule.timezone,
        (&schedule.preview_day, &schedule.preview_time),
        (&schedule.open_day, &schedule.open_time),
        (&schedule.nominal_end_day, &schedule.nominal_end_time),
    )
    .map_err(|_| ConfigError::InvalidAuctionConfig("auction.schedule 时间配置无效"))?;
    Ok(())
}
