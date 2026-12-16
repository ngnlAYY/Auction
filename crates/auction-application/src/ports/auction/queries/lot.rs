//! Public lot 目录、装备投影和 projection 读取端口。

use std::collections::BTreeMap;

use auction_domain::equipment::taxonomy::EquipmentCategory;
use auction_domain::valid_text as public_text;
use auction_domain::{AuctionStatus, EquipmentId, LotStatus};
use auction_time::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use crate::ports::core::ApplicationFuture;
use crate::ports::forum::EquipmentGroup;

/// 公开 lot 读取允许的最大 legacy offset，防止深分页拖垮数据库。
pub const MAX_PUBLIC_LOT_OFFSET: i64 = 10_000;
/// Public 目录单页的最大条数；与其他公开列表端口保持一致，避免无界 LIMIT 与内存物化。
pub const MAX_PUBLIC_LOT_PAGE_SIZE: i64 = 200;
/// 公开 lot 分类统计的稳定 JSON key：`all` 后按领域大类顺序排列各大类的公开键。
pub const PUBLIC_LOT_CATEGORIES: [&str; 8] = {
    let mut keys = ["all"; 8];
    let mut index = 0;
    while index < EquipmentCategory::ALL.len() {
        keys[index + 1] = EquipmentCategory::ALL[index].public_key();
        index += 1;
    }
    keys
};

/// 公开 lot 列表已经校验的分类集合：无重复，按 `EquipmentCategory::ALL` 排序；空集合表示不筛选。
/// 内部字段私有，只能经 [`PublicLotCategorySelection::from_public_keys`] 取得合法集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicLotCategorySelection {
    categories: Vec<EquipmentCategory>,
}
impl PublicLotCategorySelection {
    /// 按借用的公开分类键逐项校验；空项、未知键（含 `all`）、重复键或超过闭集数量时失败关闭。
    pub fn from_public_keys<'a>(
        keys: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, &'static str> {
        let mut selected = [false; EquipmentCategory::ALL.len()];
        for (count, key) in keys.into_iter().enumerate() {
            // 闭集共有七个值；第 N+1 项不可能带来新分类，立即失败而不继续消费输入。
            if count == EquipmentCategory::ALL.len() {
                return Err("公开 lot 分类参数无效");
            }
            let category =
                EquipmentCategory::from_public_key(key).ok_or("公开 lot 分类参数无效")?;
            let index = EquipmentCategory::ALL
                .iter()
                .position(|known| *known == category)
                .ok_or("公开 lot 分类参数无效")?;
            if selected[index] {
                return Err("公开 lot 分类参数无效");
            }
            selected[index] = true;
        }
        Ok(Self {
            categories: EquipmentCategory::ALL
                .into_iter()
                .enumerate()
                .filter(|(index, _)| selected[*index])
                .map(|(_, category)| category)
                .collect(),
        })
    }

    /// 返回按闭集顺序排列的只读分类集合；空切片表示不筛选。
    pub fn as_slice(&self) -> &[EquipmentCategory] {
        &self.categories
    }
}
/// 公开 lot 列表请求；分类集合为空表示不按装备分类筛选。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicLotListRequest {
    /// 构造时已校验并按领域大类顺序规范化的分类集合。
    pub category_selection: PublicLotCategorySelection,
    pub equipment_group: Option<EquipmentGroup>,
    /// 数字等级的包含式上限；None 不限制，不把无等级装备视为零级。
    pub max_level: Option<i64>,
    /// 无数字等级装备独立控制；未指定上限时也生效。
    pub include_unleveled: bool,
    pub limit: i64,
    pub offset: i64,
}
impl PublicLotListRequest {
    /// 在应用端口边界拒绝非正页大小和深 offset；分类集合已由构造类型保证合法。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.limit < 1 || self.limit > MAX_PUBLIC_LOT_PAGE_SIZE || self.offset < 0 {
            return Err("公开 lot 分页参数无效");
        }
        if self.offset > MAX_PUBLIC_LOT_OFFSET {
            return Err("公开 lot 分页 offset 超出上限");
        }
        if self.max_level.is_some_and(|level| level < 0) {
            return Err("公开 lot 等级上限无效");
        }
        Ok(())
    }
    /// 目录筛选不改变装备事实或出价资格；无等级是否保留由独立选项决定。
    pub fn matches_level(&self, level: Option<i64>) -> bool {
        match level {
            Some(level) => level >= 0 && self.max_level.is_none_or(|maximum| level <= maximum),
            None => self.include_unleveled,
        }
    }
}
#[derive(Debug, Clone)]
pub struct PublicAuctionProjection {
    pub auction_id: Uuid,
    pub world_id: String,
    pub sequence: i64,
    pub auction_status: AuctionStatus,
    pub projection_kind: String,
    pub presentation_mode: String,
    pub bidding_open: bool,
    pub opens_at: Timestamp,
    pub scheduled_ends_at: Option<Timestamp>,
    pub preview_revision: i64,
    pub final_restriction: Option<PublicFinalRestriction>,
}

impl PublicAuctionProjection {
    /// 校验公开投影的持久字段、展示分支和竞拍能力必须互相一致。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.auction_id.is_nil()
            || !public_text(&self.world_id, 64)
            || self.sequence <= 0
            || is_go_zero_time(self.opens_at)
            || self.preview_revision < 0
        {
            return Err("公开 lot projection 无效");
        }
        match self.auction_status {
            AuctionStatus::Preview => {
                if self.projection_kind != "preview"
                    || !matches!(self.presentation_mode.as_str(), "preview" | "opening")
                    || self.bidding_open
                    || self.scheduled_ends_at.is_some()
                    || self.final_restriction.is_some()
                {
                    return Err("公开预览 lot projection 无效");
                }
            }
            AuctionStatus::Live => {
                if self.projection_kind != "live"
                    || self.presentation_mode != "live"
                    || !self.bidding_open
                    || self.final_restriction.is_some()
                {
                    return Err("公开正式 lot projection 无效");
                }
            }
            AuctionStatus::Final => {
                let Some(restriction) = self.final_restriction else {
                    return Err("公开终阶段 lot projection 缺少限制");
                };
                if self.projection_kind != "live"
                    || self.presentation_mode != "live"
                    || !self.bidding_open
                    || restriction.new_slow_proxy_allowed
                    || !restriction.existing_slow_proxy_converted
                {
                    return Err("公开终阶段 lot projection 无效");
                }
            }
            AuctionStatus::Settling | AuctionStatus::Settled => {
                if self.projection_kind != "live"
                    || self.presentation_mode != "live"
                    || self.bidding_open
                    || self.final_restriction.is_some()
                {
                    return Err("公开收口 lot projection 无效");
                }
            }
            _ => return Err("公开 lot projection 状态无效"),
        }
        if self.scheduled_ends_at.is_some_and(|value| value < self.opens_at) {
            return Err("公开 lot projection 时间关系无效");
        }
        Ok(())
    }
}

/// 终阶段对代理操作的公开限制说明。
#[derive(Debug, Clone, Copy)]
pub struct PublicFinalRestriction {
    pub new_slow_proxy_allowed: bool,
    pub existing_slow_proxy_converted: bool,
}

/// 公开装备 stat 的渲染字段。
#[derive(Debug, Clone)]
pub struct PublicEquipmentStat {
    pub value: String,
    pub base: Option<f64>,
    pub roll: Option<f64>,
}

/// 不包含 key、邮件和托管信息的公开装备投影。
#[derive(Debug, Clone)]
pub struct PublicEquipment {
    pub name: String,
    pub category: String,
    pub equipment_group: EquipmentGroup,
    pub level: Option<i64>,
    pub info_summary: String,
    pub stats: BTreeMap<String, PublicEquipmentStat>,
    pub avg_roll: Option<f64>,
    pub game_equipment_url: String,
    pub attributes: Value,
}

impl PublicEquipment {
    /// 按 HV Primary Attributes 的固定顺序生成论坛与 Web 共用的属性首字母。
    pub fn primary_attribute_initials(&self) -> Option<String> {
        const PRIMARY_ATTRIBUTES: [(&str, char); 6] = [
            ("Strength", 'S'),
            ("Dexterity", 'D'),
            ("Agility", 'A'),
            ("Endurance", 'E'),
            ("Intelligence", 'I'),
            ("Wisdom", 'W'),
        ];

        let mut initials = String::with_capacity(PRIMARY_ATTRIBUTES.len());
        for (attribute_name, initial) in PRIMARY_ATTRIBUTES {
            if self.stats.keys().any(|stat_name| {
                // 新来源保留分组；既有装备快照仍使用未分组名称，不改写历史事实。
                stat_name.trim_prefix("Primary Attributes / ").eq_ignore_ascii_case(attribute_name)
            }) {
                initials.push(initial);
            }
        }
        (!initials.is_empty()).then_some(initials)
    }

    /// 校验公开装备投影；preview 的空分类由调用方按 preview 语义单独允许。
    pub fn validate(&self, category_required: bool) -> Result<(), &'static str> {
        if !public_text(&self.name, 512)
            || category_required && !public_text(&self.category, 128)
            || !self.category.is_empty() && !public_text(&self.category, 128)
            || self.level.is_some_and(|level| level < 0)
            || !self.info_summary.is_empty() && !public_text(&self.info_summary, 512)
            || !valid_game_equipment_url(&self.game_equipment_url)
            || self.avg_roll.is_some_and(|value| !value.is_finite())
        {
            return Err("公开装备投影无效");
        }
        for (name, stat) in &self.stats {
            if !public_text(name, 128)
                || !public_text(&stat.value, 256)
                || stat.base.is_some_and(|value| !value.is_finite())
                || stat.roll.is_some_and(|value| !value.is_finite())
            {
                return Err("公开装备 stat 无效");
            }
        }
        Ok(())
    }
}

/// 正式竞拍 lot 的公开摘要。
#[derive(Debug, Clone)]
pub struct PublicLiveLotSummary {
    pub id: Uuid,
    /// 只供同进程完整 URL 解析器绑定密文 owner；HTTP DTO 映射不会公开该 UUID。
    pub equipment_id: EquipmentId,
    pub auction_id: Uuid,
    pub lot_number: i64,
    pub status: LotStatus,
    pub seller_name: String,
    pub start_price: i64,
    pub current_price: i64,
    pub next_bid: i64,
    pub has_leader: bool,
    pub leader_name: Option<String>,
    pub effective_end_at: Option<Timestamp>,
    pub state_version: i64,
    pub equipment: PublicEquipment,
}

impl PublicLiveLotSummary {
    /// 校验正式 lot 的价格、领先者、状态和结束时间关系。
    pub fn validate(&self, auction_status: &str, opens_at: Timestamp) -> Result<(), &'static str> {
        if self.id.is_nil()
            || self.equipment_id.is_nil()
            || self.auction_id.is_nil()
            || self.lot_number <= 0
            || !matches!(self.status, LotStatus::Live | LotStatus::Sold | LotStatus::Unsold)
            || !public_text(&self.seller_name, 256)
            || self.start_price <= 0
            || self.current_price <= 0
            || self.current_price < self.start_price
            || self.next_bid <= 0
            || self.state_version <= 0
            || self.has_leader != self.leader_name.is_some()
            || self.leader_name.as_deref().is_some_and(|value| !public_text(value, 256))
            || self.effective_end_at.is_some_and(|value| value < opens_at)
            || self.status != LotStatus::Unsold && self.effective_end_at.is_none()
            || self.status == LotStatus::Sold && !self.has_leader
            || self.status == LotStatus::Unsold && self.has_leader
            || auction_status == AuctionStatus::Settled.as_str() && self.status == LotStatus::Live
        {
            return Err("公开正式 lot 无效");
        }
        if self.has_leader {
            if self.next_bid <= self.current_price {
                return Err("公开正式 lot 下一口金额无效");
            }
        } else if self.current_price != self.start_price || self.next_bid != self.start_price {
            return Err("公开正式 lot 无领先者价格无效");
        }
        self.equipment.validate(true)
    }
}

/// 正式竞拍 lot 详情；attributes 只在详情分支通过 HTTP 映射公开。
#[derive(Debug, Clone)]
pub struct PublicLiveLotDetail {
    pub summary: PublicLiveLotSummary,
}

impl PublicLiveLotDetail {
    /// 校验正式详情的装备属性是可公开的 JSON 对象。
    pub fn validate(&self, auction_status: &str, opens_at: Timestamp) -> Result<(), &'static str> {
        self.summary.validate(auction_status, opens_at)?;
        if !self.summary.equipment.attributes.is_object() {
            return Err("公开正式 lot 详情装备属性无效");
        }
        Ok(())
    }
}

/// 预览 lot 的公开摘要。
#[derive(Debug, Clone)]
pub struct PublicPreviewLotSummary {
    pub id: Uuid,
    /// 只供同进程完整 URL 解析器绑定密文 owner；HTTP DTO 映射不会公开该 UUID。
    pub equipment_id: EquipmentId,
    pub auction_id: Uuid,
    pub code: String,
    pub status: LotStatus,
    pub seller_name: String,
    pub start_price: i64,
    pub equipment_name: String,
    pub equipment_category: String,
    pub equipment_group: EquipmentGroup,
    pub equipment_level: Option<i64>,
    pub primary_attribute_initials: Option<String>,
    pub avg_roll: Option<f64>,
    pub game_equipment_url: String,
}

impl PublicPreviewLotSummary {
    /// 校验预览 lot 的完整摘要事实；分类允许为空以保持旧 wire 语义。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.id.is_nil()
            || self.equipment_id.is_nil()
            || self.auction_id.is_nil()
            || !public_text(&self.code, 64)
            || self.status != LotStatus::Pending
            || !public_text(&self.seller_name, 256)
            || self.start_price <= 0
            || !public_text(&self.equipment_name, 512)
            || !self.equipment_category.is_empty() && !public_text(&self.equipment_category, 128)
            || self.equipment_level.is_some_and(|level| level < 0)
            || self
                .primary_attribute_initials
                .as_deref()
                .is_some_and(|value| !valid_primary_attribute_initials(value))
            || self.avg_roll.is_some_and(|value| !value.is_finite())
            || !valid_game_equipment_url(&self.game_equipment_url)
        {
            return Err("公开预览 lot 无效");
        }
        Ok(())
    }
}

/// 预览 lot 详情。
#[derive(Debug, Clone)]
pub struct PublicPreviewLotDetail {
    pub summary: PublicPreviewLotSummary,
    pub equipment: PublicEquipment,
}

impl PublicPreviewLotDetail {
    /// 校验预览摘要和详情装备的名称、分类、等级及链接逐字段对应。
    pub fn validate(&self) -> Result<(), &'static str> {
        self.summary.validate()?;
        self.equipment.validate(false)?;
        if self.equipment.name != self.summary.equipment_name
            || self.equipment.category != self.summary.equipment_category
            || self.equipment.equipment_group != self.summary.equipment_group
            || self.equipment.level != self.summary.equipment_level
            || self.equipment.primary_attribute_initials()
                != self.summary.primary_attribute_initials
            || self.equipment.avg_roll != self.summary.avg_roll
            || self.equipment.game_equipment_url != self.summary.game_equipment_url
        {
            return Err("公开预览 lot 详情装备与摘要不一致");
        }
        Ok(())
    }
}

/// 当前公开 projection 下的单个 lot 详情。
#[derive(Debug, Clone)]
pub struct PublicLotDetail {
    /// 只供同进程可信适配器绑定加密 key；HTTP DTO 映射不会公开该内部 UUID。
    pub equipment_id: EquipmentId,
    pub projection: PublicAuctionProjection,
    pub preview: Option<PublicPreviewLotDetail>,
    pub live: Option<PublicLiveLotDetail>,
}

impl PublicLotDetail {
    /// 校验详情的 projection 分支、lot 归属和 preview/live 互斥性。
    pub fn validate(&self, lot_id: Uuid) -> Result<(), &'static str> {
        if lot_id.is_nil() || self.equipment_id.is_nil() || self.projection.validate().is_err() {
            return Err("公开 lot 详情 projection 无效");
        }
        if self.projection.projection_kind == "preview" {
            let Some(preview) = &self.preview else {
                return Err("公开预览 lot 详情缺失");
            };
            if self.live.is_some()
                || preview.summary.id != lot_id
                || preview.summary.equipment_id != self.equipment_id
                || preview.summary.auction_id != self.projection.auction_id
            {
                return Err("公开预览 lot 详情归属无效");
            }
            return preview.validate();
        }
        let Some(live) = &self.live else {
            return Err("公开正式 lot 详情缺失");
        };
        if self.preview.is_some()
            || live.summary.id != lot_id
            || live.summary.equipment_id != self.equipment_id
            || live.summary.auction_id != self.projection.auction_id
        {
            return Err("公开正式 lot 详情归属无效");
        }
        live.validate(self.projection.auction_status.as_str(), self.projection.opens_at)
    }
}

#[derive(Debug, Clone)]
pub struct PublicLotPage {
    pub projection: PublicAuctionProjection,
    pub preview: Vec<PublicPreviewLotSummary>,
    pub live: Vec<PublicLiveLotSummary>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
    pub category_counts: BTreeMap<String, i64>,
}

impl PublicLotPage {
    /// 分类、分组及等级筛选必须先于统计和分页；返回页的两种投影复核同一请求条件。
    pub fn validate_filters(&self, request: &PublicLotListRequest) -> Result<(), &'static str> {
        let selected_categories = request.category_selection.as_slice();
        if self.preview.iter().any(|lot| {
            !matches_selected_category(selected_categories, &lot.equipment_category)
                || request.equipment_group.is_some_and(|group| lot.equipment_group != group)
                || !request.matches_level(lot.equipment_level)
        }) || self.live.iter().any(|lot| {
            !matches_selected_category(selected_categories, &lot.equipment.category)
                || request
                    .equipment_group
                    .is_some_and(|group| lot.equipment.equipment_group != group)
                || !request.matches_level(lot.equipment.level)
        }) {
            return Err("公开 lot 页装备筛选无效");
        }
        Ok(())
    }

    /// 校验列表的完整投影、分页、分类统计和请求所选分类归属。
    pub fn validate(
        &self,
        auction_id: Uuid,
        request: &PublicLotListRequest,
    ) -> Result<(), &'static str> {
        let selected_categories = request.category_selection.as_slice();
        if auction_id.is_nil()
            || self.projection.validate().is_err()
            || self.projection.auction_id != auction_id
            || self.limit < 1
            || self.offset < 0
            || self.offset > MAX_PUBLIC_LOT_OFFSET
            || self.total < 0
            || self.preview.len() > self.limit as usize
            || self.live.len() > self.limit as usize
        {
            return Err("公开 lot 页无效");
        }
        if self.category_counts.len() != PUBLIC_LOT_CATEGORIES.len()
            || PUBLIC_LOT_CATEGORIES
                .iter()
                .any(|key| self.category_counts.get(*key).is_none_or(|value| *value < 0))
        {
            return Err("公开 lot 页分类统计无效");
        }
        let counts = &self.category_counts;
        let expected_total = if selected_categories.is_empty() {
            counts["all"]
        } else {
            selected_categories
                .iter()
                .try_fold(0_i64, |total, category| total.checked_add(counts[category.public_key()]))
                .ok_or("公开 lot 页分类统计溢出")?
        };
        let Some(known) = PUBLIC_LOT_CATEGORIES[1..]
            .iter()
            .try_fold(0_i64, |total, key| total.checked_add(counts[*key]))
        else {
            return Err("公开 lot 页分类统计溢出");
        };
        if known > counts["all"] || self.total > counts["all"] {
            return Err("公开 lot 页分类统计不一致");
        }
        if self.total != expected_total {
            return Err("公开 lot 页总数与分类统计不一致");
        }
        if self.projection.projection_kind == "preview" {
            if !self.live.is_empty() {
                return Err("公开预览 lot 页包含正式分支");
            }
            for lot in &self.preview {
                if lot.auction_id != auction_id
                    || !matches_selected_category(selected_categories, &lot.equipment_category)
                {
                    return Err("公开预览 lot 页归属或分类无效");
                }
                lot.validate()?;
            }
        } else {
            if !self.preview.is_empty() {
                return Err("公开正式 lot 页包含预览分支");
            }
            for lot in &self.live {
                if lot.auction_id != auction_id
                    || !matches_selected_category(selected_categories, &lot.equipment.category)
                {
                    return Err("公开正式 lot 页归属或分类无效");
                }
                lot.validate(self.projection.auction_status.as_str(), self.projection.opens_at)?;
            }
        }
        Ok(())
    }
}

fn matches_selected_category(selected_categories: &[EquipmentCategory], category: &str) -> bool {
    selected_categories.is_empty()
        || selected_categories.iter().any(|selected| selected.as_str() == category)
}

fn valid_primary_attribute_initials(value: &str) -> bool {
    let mut cursor = 0;
    let ordered = b"SDAEIW";
    !value.is_empty()
        && value.bytes().all(|byte| {
            let Some(position) = ordered[cursor..].iter().position(|candidate| *candidate == byte)
            else {
                return false;
            };
            cursor += position + 1;
            true
        })
}

fn is_go_zero_time(value: Timestamp) -> bool {
    value.timestamp() == -62_135_596_800 && value.timestamp_subsec_nanos() == 0
}

fn valid_game_equipment_url(value: &str) -> bool {
    (value.starts_with("https://hentaiverse.org/equip/")
        || value.starts_with("https://hentaiverse.org/isekai/equip/"))
        && value.rsplit('/').next().is_some_and(|tail| !tail.is_empty())
        && !value.contains(['?', '#', '@'])
        && !value.chars().any(char::is_control)
}

/// Public lot 只读端口；未出现在当前公开 projection 的 lot 必须返回 None。
pub trait PublicLotReader: Send + Sync {
    fn list_public_lots(
        &self,
        auction_id: Uuid,
        request: PublicLotListRequest,
    ) -> ApplicationFuture<'_, Option<PublicLotPage>>;

    fn public_lot(&self, lot_id: Uuid) -> ApplicationFuture<'_, Option<PublicLotDetail>>;
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use auction_domain::equipment::taxonomy::EquipmentCategory;
    use auction_domain::{AuctionStatus, EquipmentId, LotStatus};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        PUBLIC_LOT_CATEGORIES, PublicAuctionProjection, PublicEquipment, PublicLiveLotSummary,
        PublicLotCategorySelection, PublicLotListRequest, PublicLotPage, PublicPreviewLotSummary,
    };
    use crate::ports::forum::EquipmentGroup;

    const AUCTION_ID: Uuid = Uuid::from_u128(0x0190_f2b4_1c2d_4e5f_8a6b_7c8d_9e0f_1a2b);
    const LOT_ID: Uuid = Uuid::from_u128(0x0190_f2b4_1c2d_4e5f_8a6b_7c8d_9e0f_1a2c);
    const EQUIPMENT_ID: Uuid = Uuid::from_u128(0x0190_f2b4_1c2d_4e5f_8a6b_7c8d_9e0f_1a2d);

    fn selection(category_keys: &[&str]) -> PublicLotCategorySelection {
        PublicLotCategorySelection::from_public_keys(category_keys.iter().copied())
            .expect("测试分类应合法")
    }

    fn request(category_keys: &[&str]) -> PublicLotListRequest {
        PublicLotListRequest {
            category_selection: selection(category_keys),
            equipment_group: None,
            max_level: None,
            include_unleveled: true,
            limit: 20,
            offset: 0,
        }
    }

    #[test]
    fn public_lot_category_selection_validates_and_normalizes_in_domain_order() {
        assert!(selection(&[]).as_slice().is_empty());
        assert_eq!(
            selection(&["sta", "one"]).as_slice(),
            &[EquipmentCategory::OneHanded, EquipmentCategory::Staff]
        );
        for category_keys in [&[""][..], &["one", ""], &["all"], &["unknown"], &["one", "one"]] {
            assert_eq!(
                PublicLotCategorySelection::from_public_keys(category_keys.iter().copied()),
                Err("公开 lot 分类参数无效"),
                "{category_keys:?}"
            );
        }
    }

    #[test]
    fn public_lot_category_selection_stops_reading_after_an_invalid_item() {
        let mut yielded = 0;
        let keys = std::iter::from_fn(move || {
            yielded += 1;
            assert!(yielded <= 2, "非法项之后不应继续读取分类键");
            Some(if yielded == 1 { "one" } else { "unknown" })
        });
        assert_eq!(
            PublicLotCategorySelection::from_public_keys(keys),
            Err("公开 lot 分类参数无效")
        );
    }

    #[test]
    fn public_lot_category_selection_stops_at_the_eighth_item() {
        let mut yielded = 0;
        let keys = std::iter::from_fn(move || {
            yielded += 1;
            assert!(yielded <= 8, "超过闭集数量的第 N+1 项之后不应继续读取分类键");
            Some(["one", "two", "sta", "shd", "clo", "lig", "hea", "one"][yielded - 1])
        });
        assert_eq!(
            PublicLotCategorySelection::from_public_keys(keys),
            Err("公开 lot 分类参数无效")
        );
    }

    #[test]
    fn public_lot_page_total_is_the_checked_sum_of_selected_category_counts() {
        let page = page(Vec::new(), 5, &[("all", 8), ("one", 2), ("sta", 3)]);
        assert_eq!(page.validate(AUCTION_ID, &request(&["one", "sta"])), Ok(()));
        assert_eq!(
            page.validate(AUCTION_ID, &request(&["one"])),
            Err("公开 lot 页总数与分类统计不一致")
        );
    }

    #[test]
    fn public_lot_page_rows_belong_to_the_selected_category_set() {
        let request = request(&["one"]);
        let matching_page = page(vec![preview("One-Handed")], 1, &[("all", 1), ("one", 1)]);
        assert_eq!(matching_page.validate(AUCTION_ID, &request), Ok(()));
        assert_eq!(matching_page.validate_filters(&request), Ok(()));
        let wrong_page = page(vec![preview("Staff")], 0, &[("all", 1), ("sta", 1)]);
        assert_eq!(wrong_page.validate(AUCTION_ID, &request), Err("公开预览 lot 页归属或分类无效"));
        assert_eq!(wrong_page.validate_filters(&request), Err("公开 lot 页装备筛选无效"));

        let matching_live = live_page(vec![live("One-Handed")], 1, &[("all", 1), ("one", 1)]);
        assert_eq!(matching_live.validate(AUCTION_ID, &request), Ok(()));
        assert_eq!(matching_live.validate_filters(&request), Ok(()));
        let wrong_live = live_page(vec![live("Staff")], 0, &[("all", 1), ("sta", 1)]);
        assert_eq!(wrong_live.validate(AUCTION_ID, &request), Err("公开正式 lot 页归属或分类无效"));
        assert_eq!(wrong_live.validate_filters(&request), Err("公开 lot 页装备筛选无效"));
    }

    #[test]
    fn public_lot_page_fails_closed_when_selected_category_counts_overflow() {
        let page = page(Vec::new(), 0, &[("all", i64::MAX), ("one", i64::MAX), ("two", i64::MAX)]);
        assert_eq!(
            page.validate(AUCTION_ID, &request(&["one", "two"])),
            Err("公开 lot 页分类统计溢出")
        );
    }

    fn projection() -> PublicAuctionProjection {
        PublicAuctionProjection {
            auction_id: AUCTION_ID,
            world_id: "main".to_owned(),
            sequence: 1,
            auction_status: AuctionStatus::Preview,
            projection_kind: "preview".to_owned(),
            presentation_mode: "preview".to_owned(),
            bidding_open: false,
            opens_at: Timestamp::from_timestamp(1_763_200_000, 0).expect("fixture time"),
            scheduled_ends_at: None,
            preview_revision: 0,
            final_restriction: None,
        }
    }

    fn preview(category: &str) -> PublicPreviewLotSummary {
        PublicPreviewLotSummary {
            id: LOT_ID,
            equipment_id: EquipmentId::from_uuid(EQUIPMENT_ID),
            auction_id: AUCTION_ID,
            code: "Lot01".to_owned(),
            status: LotStatus::Pending,
            seller_name: "seller".to_owned(),
            start_price: 1_000,
            equipment_name: "fixture equipment".to_owned(),
            equipment_category: category.to_owned(),
            equipment_group: EquipmentGroup::Rare,
            equipment_level: Some(100),
            primary_attribute_initials: None,
            avg_roll: None,
            game_equipment_url: "https://hentaiverse.org/equip/123456".to_owned(),
        }
    }

    fn live(category: &str) -> PublicLiveLotSummary {
        PublicLiveLotSummary {
            id: LOT_ID,
            equipment_id: EquipmentId::from_uuid(EQUIPMENT_ID),
            auction_id: AUCTION_ID,
            lot_number: 1,
            status: LotStatus::Live,
            seller_name: "seller".to_owned(),
            start_price: 1_000,
            current_price: 1_000,
            next_bid: 1_000,
            has_leader: false,
            leader_name: None,
            effective_end_at: Some(
                Timestamp::from_timestamp(1_763_300_000, 0).expect("fixture time"),
            ),
            state_version: 1,
            equipment: PublicEquipment {
                name: "fixture equipment".to_owned(),
                category: category.to_owned(),
                equipment_group: EquipmentGroup::Rare,
                level: Some(100),
                info_summary: String::new(),
                stats: BTreeMap::new(),
                avg_roll: None,
                game_equipment_url: "https://hentaiverse.org/equip/123456".to_owned(),
                attributes: serde_json::json!({}),
            },
        }
    }

    fn live_projection() -> PublicAuctionProjection {
        PublicAuctionProjection {
            auction_status: AuctionStatus::Live,
            projection_kind: "live".to_owned(),
            presentation_mode: "live".to_owned(),
            bidding_open: true,
            scheduled_ends_at: Some(
                Timestamp::from_timestamp(1_763_372_800, 0).expect("fixture time"),
            ),
            ..projection()
        }
    }

    fn live_page(
        live: Vec<PublicLiveLotSummary>,
        total: i64,
        counts: &[(&str, i64)],
    ) -> PublicLotPage {
        let mut page = page(Vec::new(), total, counts);
        page.projection = live_projection();
        page.live = live;
        page
    }

    fn page(
        preview: Vec<PublicPreviewLotSummary>,
        total: i64,
        counts: &[(&str, i64)],
    ) -> PublicLotPage {
        let mut category_counts = PUBLIC_LOT_CATEGORIES
            .iter()
            .map(|key| ((*key).to_owned(), 0))
            .collect::<BTreeMap<_, _>>();
        for (key, value) in counts {
            category_counts.insert((*key).to_owned(), *value);
        }
        PublicLotPage {
            projection: projection(),
            preview,
            live: Vec::new(),
            total,
            limit: 20,
            offset: 0,
            category_counts,
        }
    }
}
