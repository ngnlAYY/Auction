//! 已登记装备再次投稿的判定：上一场已结束，且能证明装备最后寄到了来信人手里。

use auction_application::core::CompetitionTransactionError;
use auction_application::mail::MailAuctionItemWrite;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::TrackedTransaction;
use crate::database::auction::competition::map_sql_error;

/// 附件对应的装备登记情况。
pub(super) enum RegisteredEquipment {
    /// 从未登记，按新装备录入。
    Absent,
    /// 可以再次上拍，沿用这一行。
    Reusable(Uuid),
    /// 已登记，但不能证明在来信人手里，或本场已经收过这一件。
    Conflicting,
}

/// 按物理身份 `(world, 规范 EID)` 查找登记并锁定，再判断来信人能否再次投稿。
///
/// 身份口径与强占用和 Admin 录入相同：只按原文相等时，带前导零的历史行与规范 EID 会各建一份装备与
/// lot。原文相等的行优先；只命中别名时不复用：外发边界拒绝带前导零的编号，复用会拍出无法交付的
/// 装备。
///
/// 同一实物由编号、key 指纹、名称与分类确认；属性不参与比较，装备升级、重铸或来源页面换了写法都会让
/// 它变化，新 lot 另存本次读到的属性。
pub(super) async fn registered_equipment(
    transaction: &mut TrackedTransaction<'_, Postgres>,
    world_id: &str,
    seller: &str,
    auction_id: Uuid,
    item: &MailAuctionItemWrite,
) -> Result<RegisteredEquipment, CompetitionTransactionError> {
    let Some(row) = sqlx::query(
        r#"SELECT equipment.id, equipment.name, equipment.category,
                  CASE WHEN equipment.external_equipment_id = $2
                       THEN secret.fingerprint END AS fingerprint
           FROM public.equipment AS equipment
           LEFT JOIN public.equipment_secrets AS secret
             ON secret.equipment_id = equipment.id
           WHERE equipment.world_id = $1
             AND (equipment.external_equipment_id = $2
                  OR public.consignment_eid_alias(equipment.external_equipment_id)
                     = public.consignment_eid_alias($2))
           ORDER BY (equipment.external_equipment_id = $2) DESC, equipment.id
           LIMIT 1
           FOR UPDATE OF equipment"#,
    )
    .bind(world_id)
    .bind(&item.external_equipment_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(map_sql_error)?
    else {
        return Ok(RegisteredEquipment::Absent);
    };
    let equipment_id: Uuid = row.try_get("id").map_err(map_sql_error)?;
    let name: String = row.try_get("name").map_err(map_sql_error)?;
    let category: String = row.try_get("category").map_err(map_sql_error)?;
    let fingerprint: Option<String> = row.try_get("fingerprint").map_err(map_sql_error)?;
    if item.name != name
        || item.category != category
        || fingerprint.as_deref() != Some(item.key_envelope.fingerprint())
        || !held_by_seller(transaction, equipment_id, seller, auction_id).await?
    {
        return Ok(RegisteredEquipment::Conflicting);
    }
    Ok(RegisteredEquipment::Reusable(equipment_id))
}

/// 最近一场已经结束，且装备最后寄给 `seller` 并有 Sent 领取证明；目标场次还没有这一件。
///
/// 成交归赢家；流拍、撤拍与成交撤销后的退回归原卖家。只认已核对的领取证明：寄出未领、内部履约、
/// 损失登记或证据不足都不算到手（不变量 6）。收件人有本站账号时按当前用户名比较，否则按投递冻结的
/// 收件人。调用方已锁定装备行，同一件装备的并发录入在此串行（不变量 2）。
async fn held_by_seller(
    transaction: &mut TrackedTransaction<'_, Postgres>,
    equipment_id: Uuid,
    seller: &str,
    auction_id: Uuid,
) -> Result<bool, CompetitionTransactionError> {
    sqlx::query_scalar(
        r#"SELECT NOT EXISTS (
                   SELECT 1
                   FROM public.lots AS entered
                   WHERE entered.equipment_id = $1
                     AND entered.auction_id = $3
               )
               AND EXISTS (
                   SELECT 1
                   FROM public.lots AS lot
                   JOIN public.auctions AS auction ON auction.id = lot.auction_id
                   JOIN public.settlement_obligations AS obligation
                     ON obligation.lot_id = lot.id
                    AND obligation.equipment_id = lot.equipment_id
                   JOIN public.settlement_obligation_fulfillments AS fulfillment
                     ON fulfillment.obligation_id = obligation.id
                   JOIN public.deliveries AS delivery
                     ON delivery.id = fulfillment.delivery_id
                   LEFT JOIN public.users AS recipient
                     ON recipient.id = obligation.recipient_user_id
                   WHERE lot.id = (
                             SELECT latest.id
                             FROM public.lots AS latest
                             WHERE latest.equipment_id = $1
                             ORDER BY latest.created_at DESC, latest.id DESC
                             LIMIT 1
                         )
                     AND CASE
                             WHEN obligation.obligation_kind IN
                                 ('winner_equipment_cod', 'winner_equipment_handoff')
                             THEN lot.status = 'sold' AND auction.status = 'settled'
                             WHEN obligation.obligation_kind = 'unsold_return'
                             THEN lot.status = 'unsold' AND auction.status = 'settled'
                             -- 撤拍可以发生在未开拍的场次；成交撤销后的退回仍挂在 sold lot 上。
                             WHEN obligation.obligation_kind = 'withdrawn_return'
                             THEN lot.status IN ('sold', 'withdrawn')
                             ELSE false
                         END
                     AND fulfillment.execution_state = 'satisfied'
                     AND fulfillment.proof_kind = 'mooglemail_sent_collected'
                     AND delivery.status = 'succeeded'
                     AND lower(COALESCE(recipient.username, delivery.recipient)) = lower($2)
               )"#,
    )
    .bind(equipment_id)
    .bind(seller)
    .bind(auction_id)
    .fetch_one(&mut **transaction)
    .await
    .map_err(map_sql_error)
}
