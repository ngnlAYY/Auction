//! PostgreSQL lot 查询结果到公开应用投影的映射。

use std::collections::BTreeMap;

use auction_application::auction::{
    PUBLIC_LOT_CATEGORIES, PublicAuctionProjection, PublicPreviewLotDetail, PublicPreviewLotSummary,
};
use auction_application::core::ApplicationError;
use auction_application::forum::EquipmentColorRule;
use auction_domain::{AuctionId, EquipmentId, LotStatus};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::public::lots::mapping::map_counts;
use crate::database::public::lots::mapping::map_preview_fields;
use crate::database::public::lots::mapping::map_projection;

pub(super) fn map_postgres_projection(
    row: sqlx::postgres::PgRow,
) -> Result<PublicAuctionProjection, ApplicationError> {
    let status: String = row.field("status", "读取公开 lot 拍卖状态失败")?;
    map_projection(
        row.field("id", "读取公开 lot 拍卖标识失败")?,
        row.field("world_id", "读取公开 lot 世界标识失败")?,
        row.field("sequence", "读取公开 lot 拍卖序号失败")?,
        status,
        row.field("scheduled_open_at", "读取公开 lot 开始时间失败")?,
        row.field("scheduled_ends_at", "读取公开 lot 结束时间失败")?,
        row.field("preview_revision", "读取公开 lot 预览版本失败")?,
        row.field("presentation_mode", "读取公开 lot 展示模式失败")?,
        row.field("bidding_open", "读取公开 lot 竞价状态失败")?,
    )
}

pub(super) fn map_postgres_preview(
    row: sqlx::postgres::PgRow,
    world_id: &str,
    colors: &[EquipmentColorRule],
) -> Result<PublicPreviewLotSummary, ApplicationError> {
    let attributes: sqlx::types::Json<Value> =
        row.field("equipment_attributes", "读取 PostgreSQL 预览装备属性失败")?;
    let detail = map_preview_fields(
        world_id,
        row.field("id", "读取 PostgreSQL 预览 lot 标识失败")?,
        EquipmentId::from_uuid(row.field("equipment_id", "读取 PostgreSQL 预览装备 owner 失败")?),
        AuctionId::from_uuid(row.field("auction_id", "读取 PostgreSQL 预览拍卖标识失败")?),
        i64::from(row.field::<i32>("lot_number", "读取 PostgreSQL 预览 lot 序号失败")?),
        row.named("status", LotStatus::from_name, "读取 PostgreSQL 预览 lot 状态失败")?,
        row.field("start_price", "读取 PostgreSQL 预览起始价失败")?,
        row.field("seller_name", "读取 PostgreSQL 预览卖家失败")?,
        row.field("external_equipment_id", "读取 PostgreSQL 预览装备编号失败")?,
        row.field("equipment_name", "读取 PostgreSQL 预览装备名称失败")?,
        row.field("equipment_category", "读取 PostgreSQL 预览装备分类失败")?,
        attributes.0,
        colors,
    )?;
    Ok(detail.summary)
}

pub(super) fn map_postgres_preview_detail(
    row: sqlx::postgres::PgRow,
    world_id: &str,
    colors: &[EquipmentColorRule],
) -> Result<PublicPreviewLotDetail, ApplicationError> {
    let attributes: sqlx::types::Json<Value> =
        row.field("equipment_attributes", "读取 PostgreSQL 预览详情装备属性失败")?;
    let id: Uuid = row.field("id", "读取 PostgreSQL 预览详情 lot 标识失败")?;
    let auction_id: Uuid = row.field("auction_id", "读取 PostgreSQL 预览详情拍卖标识失败")?;
    let lot_number =
        i64::from(row.field::<i32>("lot_number", "读取 PostgreSQL 预览详情 lot 序号失败")?);
    let status =
        row.named("status", LotStatus::from_name, "读取 PostgreSQL 预览详情 lot 状态失败")?;
    let start_price: i64 = row.field("start_price", "读取 PostgreSQL 预览详情起始价失败")?;
    let seller: String = row.field("seller_name", "读取 PostgreSQL 预览详情卖家失败")?;
    let external_id: String =
        row.field("external_equipment_id", "读取 PostgreSQL 预览详情装备编号失败")?;
    let name: String = row.field("equipment_name", "读取 PostgreSQL 预览详情装备名称失败")?;
    let category: String =
        row.field("equipment_category", "读取 PostgreSQL 预览详情装备分类失败")?;
    map_preview_fields(
        world_id,
        id,
        EquipmentId::from_uuid(
            row.field("equipment_id", "读取 PostgreSQL 预览详情装备 owner 失败")?,
        ),
        AuctionId::from_uuid(auction_id),
        lot_number,
        status,
        start_price,
        Some(seller),
        external_id,
        name,
        category,
        attributes.0,
        colors,
    )
}

pub(super) fn map_postgres_counts(
    row: &sqlx::postgres::PgRow,
) -> Result<BTreeMap<String, i64>, ApplicationError> {
    // 列名由公开键派生（`<key>_count`），按名读取而不按位置对齐，大类顺序变化时不会静默错位。
    let mut values = [0_i64; PUBLIC_LOT_CATEGORIES.len()];
    for (value, key) in values.iter_mut().zip(PUBLIC_LOT_CATEGORIES) {
        *value = row
            .try_get(format!("{key}_count").as_str())
            .sql_context("读取 PostgreSQL lot 分类统计失败")?;
    }
    map_counts(values)
}
