//! 资金预览的寄售段：本 UID 的现金退件阻断、全局 `record_only` 门与未认证的寄售成交。
//!
//! 保护不变量 2、6：预览只读，与 opening 最终写入口（`blockers::ensure_opening_allowed` 与
//! `reconciliation::apply` 的全局 `record_only` 门）使用同一事实，预览列出的拒绝原因就是最终写会
//! 拒绝的原因。A 的寄售退件阻断只归 A：本 UID 之外的阻断不进入本预览（异 UID 仍由原有的
//! `other_uid_protected_account_requires_reconciliation` 沿原对账门处理）；`record_only` 账户是
//! 全局事实，存在即对任一 UID 的现金 opening 标拒绝。
//!
//! 未认证成交：写入 opening 来源会打破购买时冻结的边界链，此后该成交的 COD 永远无法认证。
//! 边界链仍完整的未认证成交因此阻断一切会写来源的对账；已经断链的不再阻断（它永远不能认证，
//! 阻断只会让账户再也补不了额度），只提示并把付款面额计入预留，已付现金不会被当成可授权额度。

use auction_application::settlement::FundingError;
use serde_json::{Value, json};
use sqlx::{Postgres, Row};
use uuid::Uuid;

use super::receipt::boundary_chain_intact_sql;
use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::storage;

/// 全局存在 `record_only` 账户时的拒绝码：现金开户写入口对任一 UID 一律拒绝。
const RECORD_ONLY_BLOCKER: &str = "record_only_account_blocks_cash_opening";

/// 预览的寄售段：拒绝原因与并入预览摘要的事实。
pub(crate) struct ConsignmentPreview {
    /// 并入预览阻断列表的拒绝原因，不含秘密（只含阻断所属 intake 与腿的稳定标识）；对任何对账
    /// 意图都成立。
    pub(crate) blockers: Vec<String>,
    /// 边界链完整的未认证成交：只阻断会写 opening 来源的对账（首次开户、追加额度）。
    pub(crate) attribution_blockers: Vec<String>,
    /// 已断链的未认证成交，仅提示。
    pub(crate) notices: Vec<String>,
    /// 已断链成交逐笔的预留明细（`kind`、`id`、`amount`），金额为付款面额。
    pub(crate) reserve_items: Vec<Value>,
    /// 并入 `facts` 的寄售事实：本 UID 的未核清阻断与全局 `record_only` 门。
    pub(crate) facts: Value,
}

/// 读取本 UID 的未核清现金退件阻断与全局 `record_only` 状态。
pub(crate) async fn consignment_preview(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
) -> Result<ConsignmentPreview, FundingError> {
    let rows = sqlx::query(
        r#"SELECT intake_id, leg, original_delivery_id, amount, original_mode
           FROM public.consignment_cash_return_blocks
           WHERE uid=$1 AND state='open'
           ORDER BY intake_id, leg"#,
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await
    .map_err(storage)?;
    let mut blockers = Vec::with_capacity(rows.len() + 1);
    let mut blocks = Vec::with_capacity(rows.len());
    for row in rows {
        let intake_id: Uuid = row.try_get("intake_id").map_err(storage)?;
        let leg: String = row.try_get("leg").map_err(storage)?;
        blockers.push(format!("consignment_cash_return:{intake_id}:{leg}:unconsumed"));
        blocks.push(json!({
            "intake_id": intake_id,
            "leg": leg,
            "original_delivery_id": row.try_get::<Uuid, _>("original_delivery_id").map_err(storage)?,
            "amount": row.try_get::<i64, _>("amount").map_err(storage)?,
            "original_mode": row.try_get::<String, _>("original_mode").map_err(storage)?,
        }));
    }
    let record_only_exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(
               SELECT 1 FROM public.settlement_funding_accounts WHERE accounting_mode='record_only'
           )"#,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    if record_only_exists {
        blockers.push(RECORD_ONLY_BLOCKER.to_owned());
    }
    // 按购买事实取：COD 是否已外发都算，尚未外发的成交同样会被之后的来源打破边界链。
    let sales = sqlx::query(concat!(
        "SELECT sale.contract_id, ",
        boundary_chain_intact_sql!("sale"),
        " AS chain_intact,
                COALESCE((SELECT sum(pay.amount + pay.carrier_credit)
                          FROM public.settlement_obligations AS pay
                          WHERE pay.contract_id = sale.contract_id
                            AND pay.obligation_kind IN
                                ('winner_equipment_cod', 'winner_payment_carrier_cod')),
                         sale.price)::bigint AS payment_face
         FROM public.consignment_sales AS sale
         WHERE sale.funding_uid = $1 AND sale.funding_mode = 'strict_cash'
           AND NOT EXISTS (SELECT 1 FROM public.consignment_funded_sales AS funded
                           WHERE funded.contract_id = sale.contract_id)
           AND NOT EXISTS (SELECT 1 FROM public.consignment_sale_closures AS closure
                           WHERE closure.contract_id = sale.contract_id)
         ORDER BY sale.contract_id"
    ))
    .bind(uid)
    .fetch_all(&mut **tx)
    .await
    .map_err(storage)?;
    let mut attribution_blockers = Vec::new();
    let mut notices = Vec::new();
    let mut reserve_items = Vec::new();
    let mut uncertified = Vec::with_capacity(sales.len());
    for row in sales {
        let contract_id: Uuid = row.try_get("contract_id").map_err(storage)?;
        let chain_intact: bool = row.try_get("chain_intact").map_err(storage)?;
        let payment_face: i64 = row.try_get("payment_face").map_err(storage)?;
        if chain_intact {
            attribution_blockers.push(format!("consignment_sale:{contract_id}:uncertified"));
        } else {
            notices.push(format!("consignment_sale:{contract_id}:boundary_broken"));
            reserve_items.push(json!({
                "kind": "consignment_sale",
                "id": contract_id,
                "amount": payment_face,
            }));
        }
        uncertified.push(json!({
            "contract_id": contract_id,
            "chain_intact": chain_intact,
            "payment_face": payment_face,
        }));
    }
    Ok(ConsignmentPreview {
        blockers,
        attribution_blockers,
        notices,
        reserve_items,
        facts: json!({
            "open_cash_return_blocks": blocks,
            "record_only_account_exists": record_only_exists,
            "uncertified_sales": uncertified,
        }),
    })
}
