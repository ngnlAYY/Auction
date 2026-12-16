//! WithdrawnReturn 的只读 Sent 核对目标读取。

use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;
use auction_application::settlement::{
    SettlementFulfillmentSentLookupReader, SettlementFulfillmentSentLookupTarget,
};
use auction_domain::{SettlementId, SettlementWorld};
use uuid::Uuid;

use crate::database::{DatabaseStore, RowField, storage_error};

impl SettlementFulfillmentSentLookupReader for DatabaseStore {
    fn read_sent_lookup_target(
        &self,
        obligation_uuid: Uuid,
    ) -> ApplicationFuture<'_, SettlementFulfillmentSentLookupTarget> {
        Box::pin(async move { read_postgres(self, obligation_uuid).await })
    }
}

async fn read_postgres(
    store: &DatabaseStore,
    obligation_uuid: Uuid,
) -> Result<SettlementFulfillmentSentLookupTarget, ApplicationError> {
    let row = sqlx::query(
        "SELECT o.world_id, o.recipient_game_identity, o.amount, o.carrier_credit,
                o.equipment_id, o.world_id AS equipment_world, e.external_equipment_id,
                f.delivery_operation, d.origin_kind, d.recipient AS delivery_recipient,
                d.payload, d.sending_at, d.completed_at
         FROM public.settlement_obligations AS o
         JOIN public.settlement_obligation_fulfillments AS f ON f.obligation_id = o.id
         JOIN public.deliveries AS d ON d.id = f.delivery_id
         JOIN public.equipment AS e ON e.id = o.equipment_id
         WHERE o.id = $1 AND o.obligation_kind = 'withdrawn_return'
           AND f.delivery_operation = 'send' AND d.origin_kind = 'settlement'
           AND e.world_id = o.world_id AND d.attempt_count = 1
           AND d.payload_world = o.world_id
           AND d.origin_id = o.id::text
           AND d.payload ->> 'schema_version' = '1'
           AND d.payload_template = 'settlement_equipment_handoff'
           AND d.payload -> 'variables' ->> 'reference' = o.id::text",
    )
    .bind(obligation_uuid)
    .fetch_optional(store.pool())
    .await
    .map_err(|error| {
        crate::database::log_discarded_sql_error(
            &error,
            "sent_lookup",
            "读取撤拍 Sent 核对目标失败",
        );
        storage_error("读取撤拍 Sent 核对目标失败")
    })?
    .ok_or_else(|| storage_error("撤拍 Sent 目标不存在或冻结条件不满足"))?;
    // 列解码失败经 RowField 保留驱动错误的安全分类，不再整体丢弃（不变量 6：失败关闭且可诊断）。
    let world_name: String = row.field("world_id", "读取撤拍 Sent 世界失败")?;
    let world = SettlementWorld::from_name(&world_name)
        .ok_or_else(|| storage_error("撤拍 Sent 世界无效"))?;
    let recipient: String = row.field("recipient_game_identity", "读取撤拍 Sent 收件人失败")?;
    let delivery_recipient: String =
        row.field("delivery_recipient", "读取撤拍 delivery 收件人失败")?;
    if recipient.is_empty() || recipient != delivery_recipient {
        return Err(storage_error("撤拍 Sent 收件人冻结事实不一致"));
    }
    let payload: serde_json::Value = row.field("payload", "读取撤拍 Sent payload 失败")?;
    let refs = payload
        .get("equipment_secret_refs")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| storage_error("撤拍 Sent payload 缺少装备引用"))?;
    let equipment_id: Uuid = row.field("equipment_id", "读取撤拍装备标识失败")?;
    let expected_ref = equipment_id.to_string();
    if payload.get("operation").and_then(serde_json::Value::as_str) != Some("send")
        || payload.get("credits").and_then(serde_json::Value::as_i64) != Some(0)
        || payload.get("cod").and_then(serde_json::Value::as_i64) != Some(0)
        || refs.len() != 1
        || refs[0].get("id").and_then(serde_json::Value::as_str) != Some(expected_ref.as_str())
    {
        return Err(storage_error("撤拍 Sent payload 冻结事实无效"));
    }
    Ok(SettlementFulfillmentSentLookupTarget {
        obligation_id: SettlementId::from_uuid(obligation_uuid),
        world,
        recipient,
        external_equipment_id: row.field("external_equipment_id", "读取撤拍外部装备标识失败")?,
        credits: row.field("amount", "读取撤拍金额失败")?,
        cod: row.field("carrier_credit", "读取撤拍 COD 失败")?,
        sending_at: row.field("sending_at", "读取发送时间失败")?,
        completed_at: row.field("completed_at", "读取完成时间失败")?,
    })
}
