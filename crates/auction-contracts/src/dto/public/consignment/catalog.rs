//! 寄售服务能力、分页和可安全显示的装备快照。

use auction_time::Timestamp;
use serde::Deserialize;
use serde::Deserializer;
use serde::de::Error;

use crate::MAX_PUBLIC_PAGE_SIZE;
use crate::dto::public::consignment::scalar::ListingFeeBps;
use crate::dto::public::consignment::states::ListingMode;
use crate::dto::public::consignment::states::ListingWorld;
use crate::dto::public::consignment::wire::PRICE_MAX;
use crate::dto::public::consignment::wire::SAFE_INTEGER_MAX;
use crate::dto::public::consignment::wire::integer;
use crate::dto::public::consignment::wire::json_object;
use crate::dto::public::consignment::wire::optional_text;
use crate::dto::public::consignment::wire::serialize_unavailable;
use crate::dto::public::consignment::wire::string_enum;
use crate::dto::public::consignment::wire::text;
use crate::dto::public::consignment::wire::timestamp;
use crate::dto::public::consignment::wire::unavailable;

const MAX_PAGE_OFFSET: i64 = 10_000;

json_object! {
    ()
    /// 匿名可读的寄售能力。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ConsignmentStatus {
        pub enabled: bool,
        pub registration_ready: bool,
        pub registration_modes: Vec<ListingMode>,
        pub registration_worlds: Vec<ListingWorld>,
        #[serde(deserialize_with = "unavailable", serialize_with = "serialize_unavailable")]
        pub accepts_mail: bool,
        #[serde(deserialize_with = "unavailable", serialize_with = "serialize_unavailable")]
        pub purchasable: bool,
        pub fee_bps: ListingFeeBps,
        pub min_price: i64,
        pub max_price: i64,
    } => validate
}

impl ConsignmentStatus {
    fn validate(&self) -> Result<(), &'static str> {
        if self.min_price != 1 || self.max_price != PRICE_MAX {
            return Err("寄售登记价格上下限须为协议常量");
        }
        if self.registration_ready && !self.enabled {
            return Err("寄售关闭时不可登记");
        }
        if !self.registration_ready
            && !(self.registration_modes.is_empty() && self.registration_worlds.is_empty())
        {
            return Err("登记未就绪时不得提供可登记模式和世界");
        }
        if self.registration_ready
            && (self.registration_modes.is_empty() || self.registration_worlds.is_empty())
        {
            return Err("登记就绪时必须给出至少一个模式与世界");
        }
        Ok(())
    }
}

json_object! {
    ()
    /// Public、本人及 Admin 查询共用的分页响应体，空页仍保留 total。
    #[derive(Debug, Clone, PartialEq)]
    pub struct ListingPage<T> {
        pub items: Vec<T>,
        #[serde(deserialize_with = "integer::<0, SAFE_INTEGER_MAX, _>")] pub total: i64,
        #[serde(deserialize_with = "integer::<1, SAFE_INTEGER_MAX, _>")] pub page: i64,
        #[serde(deserialize_with = "integer::<1, MAX_PUBLIC_PAGE_SIZE, _>")] pub page_size: i64,
    } => validate
}

impl<T> ListingPage<T> {
    fn validate(&self) -> Result<(), &'static str> {
        if !(1..=SAFE_INTEGER_MAX).contains(&self.page)
            || !(1..=MAX_PUBLIC_PAGE_SIZE).contains(&self.page_size)
            || !(0..=SAFE_INTEGER_MAX).contains(&self.total)
        {
            return Err("寄售分页参数超出范围");
        }
        if (self.page - 1) > MAX_PAGE_OFFSET / self.page_size {
            return Err("寄售分页行偏移超出上限");
        }
        let offset = (self.page - 1) * self.page_size;
        let Ok(count) = i64::try_from(self.items.len()) else {
            return Err("寄售分页返回条数超出页长");
        };
        if count > self.page_size {
            return Err("寄售分页返回条数超出页长");
        }
        // 超过末尾的空页仍带回准确总数。
        if count > 0 && self.total < offset + count {
            return Err("寄售分页总数小于本页最后一条记录的位置");
        }
        Ok(())
    }
}

json_object! {
    (tag = "kind", rename_all = "snake_case")
    /// 展示用装备等级，与第三方的原始编码分离。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum EquipmentLevel {
        Assigned {
            #[serde(deserialize_with = "integer::<1, 100_000, _>")] value: i64,
        },
        /// 尚未分配等级。
        Unassigned {},
        Soulbound {},
    }
}

string_enum! {
    /// 白名单快照的固定来源标记。
    pub enum EquipmentViewSource {
        /// 第三方装备信息的第一版安全投影。
        HvDataEquipV1 => "hvdata-equip-v1",
    }
}

json_object! {
    ()
    /// 公开、本人和 Admin 可共用的安全装备快照。
    #[derive(Debug, Clone, PartialEq)]
    pub struct EquipmentView {
        #[serde(deserialize_with = "text::<512, _>")] pub name: String,
        #[serde(deserialize_with = "optional_text::<512, _>")] pub alt_name: Option<String>,
        #[serde(deserialize_with = "text::<128, _>")] pub category: String,
        pub level: EquipmentLevel,
        pub tradeable: bool,
        pub stat_groups: Vec<EquipmentStatGroup>,
        pub source: EquipmentViewSource,
        #[serde(deserialize_with = "timestamp")] pub observed_at: Timestamp,
    } => validate
}

impl EquipmentView {
    pub(super) fn validate_tradeable(&self) -> Result<(), &'static str> {
        if !self.tradeable {
            return Err("已发布挂单的装备必须可交易");
        }
        self.validate()
    }

    fn validate(&self) -> Result<(), &'static str> {
        if matches!(self.level, EquipmentLevel::Soulbound {}) && self.tradeable {
            return Err("灵魂绑定装备不可交易");
        }
        // 与 `ListingEquipmentDetails::new` 的线上预算一致：分组、单组属性与总属性都有上限。
        let total_stats = self
            .stat_groups
            .iter()
            .try_fold(0_usize, |total, group| total.checked_add(group.stats.len()));
        if self.stat_groups.len() > 128
            || self.stat_groups.iter().any(|group| group.stats.len() > 128)
            || total_stats.is_none_or(|total| total > 256)
        {
            return Err("装备属性分组超出展示上限");
        }
        Ok(())
    }
}

json_object! {
    ()
    /// 装备属性的命名分组。
    #[derive(Debug, Clone, PartialEq)]
    pub struct EquipmentStatGroup {
        #[serde(deserialize_with = "text::<128, _>")] pub name: String,
        pub stats: Vec<EquipmentStat>,
    }
}

json_object! {
    ()
    /// 允许显示的单条装备属性。
    #[derive(Debug, Clone, PartialEq)]
    pub struct EquipmentStat {
        #[serde(deserialize_with = "text::<128, _>")] pub name: String,
        #[serde(deserialize_with = "stat_number")] pub value: f64,
        #[serde(deserialize_with = "optional_stat_number")] pub base: Option<f64>,
    }
}

fn stat_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    checked_stat_number(f64::deserialize(deserializer)?)
}

fn optional_stat_number<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<f64>, D::Error> {
    Option::<f64>::deserialize(deserializer)?.map(checked_stat_number).transpose()
}

fn checked_stat_number<E: Error>(value: f64) -> Result<f64, E> {
    if (-1e9..=1e9).contains(&value) {
        return Ok(value);
    }
    Err(E::custom("装备属性数值超出展示范围"))
}
