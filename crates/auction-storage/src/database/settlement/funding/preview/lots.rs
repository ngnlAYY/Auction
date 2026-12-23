//! 预览的 lot 段：逐 lot 的责任证明、在途收款与未注资旧 lot 的隔离额。
//!
//! 未注资旧 lot（付款已收、没有资金记录）的阻断与金额用同一组事实判定：货款或退款是否已经离开
//! Bot，只认履约 `satisfied`、退件留箱结案与全仓共用的寄出证明（`delivery_has_frozen_sent_proof`）。
//! 只是状态为 `succeeded` 而没有证明的投递既不算结清，也不减金额（不变量 6）。
//!
//! 已走完正式出口的两类终态记录不再按证明类阻断：重挂被阻断、资金事实已全部了结的恢复记录只给
//! notice（`relist_block_settled`）；原付款被 Admin 判失败、之后由同一恢复记录确认撤销的成交按付款
//! 已收口处理（`payment_admin_failed_closed`）。两者只读确认事务写下的事实，不成立即回到阻断。

use std::collections::HashSet;

use auction_application::settlement::{FundingCollectionReserveItem, FundingError};
use serde_json::{Value, json};
use sqlx::Postgres;
use uuid::Uuid;

use super::actions::ActionIndex;
use super::blockers::{BlockerClass, Blockers};
use super::number;
use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::invalid;

/// 义务 `$obligation` 当前派发（履约 `$fulfillment` 的投递）上的退件案件以 `$status` 结案，且履约正是
/// 被该处置写成 `failed` / `$code`。`held` 与 `inbox_closed` 都是终态。
macro_rules! return_closed_sql {
    ($obligation:literal, $fulfillment:literal, $status:literal, $code:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM public.settlement_return_cases c
                     WHERE c.obligation_id=",
            $obligation,
            ".id AND c.delivery_id=",
            $fulfillment,
            ".delivery_id AND c.status='",
            $status,
            "' AND ",
            $fulfillment,
            ".execution_state='failed' AND ",
            $fulfillment,
            ".last_error_code='",
            $code,
            "')"
        )
    };
}

/// 履约 `$fulfillment` 当前投递的寄出证明；没有投递或证明不成立为假。
macro_rules! sent_proven_sql {
    ($fulfillment:literal) => {
        concat!(
            "COALESCE((SELECT public.delivery_has_frozen_sent_proof(
                                  sd.id, sd.result_metadata, sd.external_reference)
                       FROM public.deliveries sd WHERE sd.id=",
            $fulfillment,
            ".delivery_id), false)"
        )
    };
}

/// 义务 `$obligation` 的当前派发已被某个退件案件绑定（无论案件状态）。
macro_rules! return_bound_sql {
    ($obligation:literal, $fulfillment:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM public.settlement_return_cases c
                     WHERE c.obligation_id=",
            $obligation,
            ".id AND c.delivery_id=",
            $fulfillment,
            ".delivery_id)"
        )
    };
}

pub(super) async fn query(tx: &mut Transaction<'_, Postgres>) -> Result<Value, FundingError> {
    // 明确投影安全财务字段，不导出payload正文、Cookie、secret_refs或整封邮件。
    // `equipment_recovered_closed` 只在确认事务以精确收口事实终结卖方货款与交付时成立；三个
    // `*_recovery_closed` 与退款资金转换、资产冲突门、资产对账共用同一收口谓词：履约 failed、失败码
    // 与处置种类和义务角色对应、处置来源为同一恢复记录且落在被处置投递的当前 fence 上（main 收回、
    // isekai 取消、三次退回与装备收回），任意其他 failed 都不成立。
    super::array(
        tx,
        concat!(
            r#"SELECT COALESCE(jsonb_agg(to_jsonb(x) ORDER BY x.lot_id),'[]')
           FROM (
               SELECT l.*,
                      p.id payment_id,
                      p.business_state payment_business,
                      p.amount payment_amount,
                      p.carrier_credit payment_carrier_credit,
                      pf.execution_state payment_state,
                      pf.proof_kind payment_proof,
                      pf.delivery_id payment_delivery,
                      s.id seller_id,
                      s.business_state seller_business,
                      sf.execution_state seller_state,
                      sf.last_error_code seller_error,
                      sf.delivery_id seller_delivery,
                      b.id refund_id,
                      b.business_state refund_business,
                      bf.execution_state refund_state,
                      bf.delivery_id refund_delivery,
                      h.id handoff_id,
                      hf.execution_state handoff_state,
                      hf.last_error_code handoff_error,
                      r.id recovery_id,
                      r.stage recovery_stage,
                      r.resolution,
                      r.blocking_code,
                      r.manual_reconcile_delivery_id,
                      r.custody_proof_kind,
                      r.custody_proof_digest,
                      r.refund_released_at,
                      COALESCE("#,
            crate::database::settlement::fulfillment::equipment_recovered_closure_sql!("r"),
            r#", false) equipment_recovered_closed,
                      COALESCE("#,
            crate::database::settlement::fulfillment::recovery_closed_fulfillment_sql!("p", "pf"),
            r#", false) payment_recovery_closed,
                      COALESCE("#,
            crate::database::settlement::fulfillment::recovery_closed_fulfillment_sql!("s", "sf"),
            r#", false) seller_recovery_closed,
                      COALESCE("#,
            crate::database::settlement::fulfillment::recovery_closed_fulfillment_sql!("h", "hf"),
            r#", false) handoff_recovery_closed,
                      COALESCE((SELECT "#,
            crate::database::settlement::fulfillment::admin_failed_payment_closure_sql!("pd"),
            r#" FROM public.deliveries pd WHERE pd.id=pf.delivery_id), false)
                          payment_admin_failed_closed,
                      "#,
            return_closed_sql!("s", "sf", "held", "settlement_return_held"),
            r#" seller_return_held,
                      "#,
            return_closed_sql!("s", "sf", "inbox_closed", "settlement_return_inbox"),
            r#" seller_return_inbox,
                      "#,
            return_closed_sql!("b", "bf", "held", "settlement_return_held"),
            r#" refund_return_held,
                      "#,
            return_closed_sql!("b", "bf", "inbox_closed", "settlement_return_inbox"),
            r#" refund_return_inbox,
                      "#,
            sent_proven_sql!("sf"),
            r#" seller_sent_proven,
                      "#,
            return_bound_sql!("s", "sf"),
            r#" seller_return_bound,
                      "#,
            sent_proven_sql!("bf"),
            r#" refund_sent_proven,
                      "#,
            return_bound_sql!("b", "bf"),
            r#" refund_return_bound,
                      fl.uid funded_uid,
                      fl.disposition funded_disposition
               FROM public.lot_settlements l
               LEFT JOIN public.settlement_obligations p ON p.lot_id=l.lot_id
                 AND p.obligation_kind IN ('winner_equipment_cod','winner_payment_carrier_cod')
               LEFT JOIN public.settlement_obligation_fulfillments pf ON pf.obligation_id=p.id
               LEFT JOIN public.settlement_obligations s ON s.lot_id=l.lot_id
                 AND s.obligation_kind='seller_payout'
               LEFT JOIN public.settlement_obligation_fulfillments sf ON sf.obligation_id=s.id
               LEFT JOIN public.settlement_obligations b ON b.lot_id=l.lot_id
                 AND b.obligation_kind='buyer_refund'
               LEFT JOIN public.settlement_obligation_fulfillments bf ON bf.obligation_id=b.id
               LEFT JOIN public.settlement_obligations h ON h.lot_id=l.lot_id
                 AND h.obligation_kind='winner_equipment_handoff'
               LEFT JOIN public.settlement_obligation_fulfillments hf ON hf.obligation_id=h.id
               LEFT JOIN public.settlement_recoveries r ON r.lot_id=l.lot_id
               LEFT JOIN public.settlement_funding_lots fl ON fl.lot_id=l.lot_id
           ) x"#
        ),
    )
    .await
}

/// lot 段读取的其余快照事实。
pub(super) struct LotContext<'a> {
    /// 按 ID 排序的投递行。
    pub(super) deliveries: &'a [Value],
    /// 已有可信装备损失证明的 lot。
    pub(super) loss_lots: &'a HashSet<String>,
    pub(super) actions: &'a ActionIndex<'a>,
    /// 本 UID 已有资金账户（任何状态）。
    pub(super) account_exists: bool,
}

/// lot 段的汇总。
#[derive(Default)]
pub(super) struct LotTotals {
    /// 未注资旧 lot 的责任上界。
    pub(super) liabilities: i64,
    /// 尚未收款 lot 的冻结补偿需求。
    pub(super) compensation: i64,
    /// 在途收款 lot 的类型化预留条目；拍卖 COD 的预留合计只由它求和，追加额度按它逐条登记预留，
    /// 所以“登记了预留却没有计入容量”不会出现（不变量 2、6）。
    pub(super) reserve_lots: Vec<FundingCollectionReserveItem>,
    /// 同一批条目在 `facts.collection_reserve_items` 里的投影，进入预览摘要。
    pub(super) reserve_items: Vec<Value>,
    /// 在途收款 lot 的恢复记录 ID，供恢复动作段归类召回派生项。
    pub(super) collection_recoveries: HashSet<String>,
    pub(super) notices: Vec<String>,
    pub(super) legacy_unfunded: Vec<Value>,
    pub(super) inbox_liabilities: Vec<Value>,
}

pub(super) fn scan(
    lots: &[Value],
    context: &LotContext<'_>,
    blockers: &mut Blockers,
) -> Result<LotTotals, FundingError> {
    let mut totals = LotTotals::default();
    for lot in lots {
        if lot["buyer_amount"].as_i64() == Some(0) {
            continue;
        }
        scan_lot(lot, context, &mut totals, blockers)?;
    }
    Ok(totals)
}

/// 原付款是否处于在途收款状态。
enum Collection {
    /// 付款尚未外发、已收口，或 lot 已注资、已收款。
    None,
    /// 已外发或关联缺失，但付款投递定位不到、没有寄出时刻，或 COD 面额不是与付款义务一致的正整数：
    /// 不能当成可预留金额。
    Unproven,
    /// 已外发未入账，有寄出时刻，COD 面额为正且等于付款义务的 `amount + carrier_credit`。
    Face(i64),
}

fn collection(lot: &Value, deliveries: &[Value], payment_closed: bool) -> Collection {
    if !lot["funded_uid"].is_null()
        || lot["payment_state"] == "satisfied"
        || lot["payment_delivery"].is_null()
        || payment_closed
    {
        return Collection::None;
    }
    // SQL 已按 UUID 排序；规范 UUID 文本顺序一致，无需另建索引或每个 lot 全表扫描。
    let payment_delivery = deliveries
        .binary_search_by_key(&lot["payment_delivery"].as_str(), |delivery| delivery["id"].as_str())
        .ok()
        .map(|index| &deliveries[index]);
    // Main装备COD及跨世界现金carrier都可能在本地收款核对前已被领取。
    // 已外发或关联缺失时阻断opening，不能把未satisfied推断成现金尚未到账。
    // 可预留的形态与预留表的插入守卫、实收准入的寄出边界同口径：必须有寄出时刻（否则实收以
    // SendingTimeMissing 拒绝），面额为正且等于付款义务的 amount + carrier_credit；其余已外发形态
    // 归证明类，照常挡住追加额度（不变量 6）。
    match payment_delivery {
        None => Collection::Unproven,
        Some(delivery)
            if delivery["status"] == "succeeded" || !delivery["sending_at"].is_null() =>
        {
            let face = lot["payment_amount"]
                .as_i64()
                .zip(lot["payment_carrier_credit"].as_i64())
                .and_then(|(amount, carrier)| amount.checked_add(carrier));
            match delivery["cod"].as_i64() {
                Some(cod) if cod > 0 && Some(cod) == face && !delivery["sending_at"].is_null() => {
                    Collection::Face(cod)
                }
                _ => Collection::Unproven,
            }
        }
        Some(_) => Collection::None,
    }
}

fn scan_lot(
    lot: &Value,
    context: &LotContext<'_>,
    totals: &mut LotTotals,
    blockers: &mut Blockers,
) -> Result<(), FundingError> {
    let lot_id = lot["lot_id"].as_str().ok_or(FundingError::Storage)?;
    // 恢复收口精确终结的履约已有恢复来源的处置，不是不明责任：equipment_recovered 终结交付与
    // 卖方货款；main 收回、isekai 取消与三次退回撤销成交，终结原付款（收回/取消/三次退回）、
    // 卖方货款（成交作废或装备退回卖家）与 isekai 交付。其余失败与人工核对仍然阻断。
    let recovered_closed = lot["equipment_recovered_closed"] == true;
    let handoff_closed = lot["handoff_recovery_closed"] == true
        || (recovered_closed
            && lot["handoff_state"] == "failed"
            && lot["handoff_error"] == "recovery_equipment_recovered");
    let seller_closed = lot["seller_recovery_closed"] == true
        || (recovered_closed
            && lot["seller_state"] == "failed"
            && lot["seller_error"] == "recovery_sale_voided"
            && lot["seller_delivery"].is_null());
    // 原付款被撤销成交收口：COD 已被退回并由恢复收回，从未收款，原付款投递的外发不再是
    // 未收口的收款。Admin 先判失败、再由同一恢复记录确认撤销的付款保留人工失败码（确认不改写人工
    // 判定），按投递当前 fence 上的两条处置事实认收口；只判失败、未确认的不成立（不变量 6）。
    let payment_closed = lot["payment_recovery_closed"] == true
        || (lot["payment_state"] == "failed" && lot["payment_admin_failed_closed"] == true);
    if !handoff_closed
        && (matches!(lot["handoff_state"].as_str(), Some("failed" | "manual_reconcile"))
            || (!lot["handoff_id"].is_null() && lot["handoff_state"].is_null()))
    {
        blockers.push(BlockerClass::Proof, format!("lot:{}:handoff_unproven", lot["lot_id"]));
    }
    if lot["seller_state"] == "satisfied" && lot["refund_state"] == "satisfied" {
        blockers.push(
            BlockerClass::Structural,
            format!("lot:{}:seller_refund_conflict", lot["lot_id"]),
        );
    }
    let b = number(lot, "buyer_amount")?;
    let c = number(lot, "compensation_amount")?;
    let s = number(lot, "seller_amount")?;
    let t = number(lot, "tax_amount")?;
    if b.checked_add(c) != s.checked_add(t) {
        return Err(FundingError::Invalid);
    }
    let loss = context.loss_lots.contains(lot_id);
    for field in ["payment_state", "seller_state", "refund_state"] {
        if field == "refund_state" && loss {
            continue;
        }
        if (field == "seller_state" && seller_closed)
            || (field == "payment_state" && payment_closed)
        {
            continue;
        }
        // 退件已由操作者结案（代管或留箱）：履约的 failed 是终态处置，资产去向已知，不是不明
        // 责任。失败码不是这两个处置码、或案件不在对应终态的 failed 不成立，照常阻断。
        if (field == "seller_state"
            && (lot["seller_return_held"] == true || lot["seller_return_inbox"] == true))
            || (field == "refund_state"
                && (lot["refund_return_held"] == true || lot["refund_return_inbox"] == true))
        {
            continue;
        }
        if matches!(lot[field].as_str(), Some("failed" | "manual_reconcile"))
            || lot[field].is_null()
        {
            blockers.push(BlockerClass::Proof, format!("lot:{}:{field}:unproven", lot["lot_id"]));
        }
    }
    let collection = collection(lot, context.deliveries, payment_closed);
    let closed = Closed {
        recovered: recovered_closed,
        handoff: handoff_closed,
        seller: seller_closed,
        payment: payment_closed,
    };
    if relist_block_settled(lot, &closed) {
        totals.notices.push(format!("lot:{}:relist_blocked_settled", lot["lot_id"]));
    } else if !lot["blocking_code"].is_null() {
        let derived = matches!(collection, Collection::Face(_))
            && context.actions.blocked_by_collection_only(lot);
        blockers.push(
            if derived { BlockerClass::Collection } else { BlockerClass::Proof },
            format!("lot:{}:recovery_blocked", lot["lot_id"]),
        );
    }
    if !lot["funded_uid"].is_null() {
        // 已注资 lot 的钱在本账本内：留箱结案时原分配已 spent，代管时分配已恢复为 available。
        return Ok(());
    }
    if lot["payment_state"] == "satisfied" {
        return legacy_collected_lot(lot, lot_id, seller_closed, context, totals, blockers);
    }
    match collection {
        Collection::None => {}
        Collection::Unproven => blockers.push(
            BlockerClass::Proof,
            format!("lot:{}:payment_collection_unclosed", lot["lot_id"]),
        ),
        Collection::Face(cod) => {
            // 在途收款挡首次开户；追加额度不挡，逐笔按面额预留并登记；零额复核不挡。买家是否已付
            // 无法从本地事实区分，面额取上界。
            blockers.push(
                BlockerClass::Collection,
                format!("lot:{}:payment_collection_unclosed", lot["lot_id"]),
            );
            let item = reserve_item(lot, lot_id, cod)?;
            totals.reserve_items.push(json!({
                "kind": "lot",
                "id": lot_id,
                "amount": cod,
                "payment_obligation_id": item.payment_obligation_id,
                "delivery_id": item.delivery_id,
            }));
            totals.reserve_lots.push(item);
            if let Some(recovery_id) = lot["recovery_id"].as_str() {
                totals.collection_recoveries.insert(recovery_id.to_owned());
            }
        }
    }
    // 确定尚未外发的contingent不是已支付责任；只列冻结补偿需求供明确授权。
    totals.compensation = totals.compensation.checked_add(c).ok_or(FundingError::Invalid)?;
    Ok(())
}

/// `scan_lot` 已算出的四个收口事实。
struct Closed {
    /// `equipment_recovered` 的精确收口（交付处置与失败码）。
    recovered: bool,
    handoff: bool,
    seller: bool,
    payment: bool,
}

/// 恢复记录只因“装备不能再卖”停在重挂阻断，且这笔成交的资金事实已全部了结：不再有会让现金
/// 进出 Bot 的未决事实，不按证明类阻断，只给 notice。
///
/// 不变量 6：全部条件是确认事务与退款放行写下的事实的合取，任何一项缺失都回到阻断。退款未
/// 付清、没有放行时刻的升级前存量、未注资旧成交、带人工核对指针、没有在库证明、其他阻断码的
/// 记录都不在此列；留箱结案不算退款完成（与退件台拒绝对这类记录留箱结案的口径一致）。
fn relist_block_settled(lot: &Value, closed: &Closed) -> bool {
    // 两个重挂码只由重挂步骤在 resolution 落定之后、`relist_pending` 阶段写入。
    if !matches!(
        lot["blocking_code"].as_str(),
        Some("relist_season_closed" | "relist_equipment_held")
    ) || lot["recovery_stage"] != "relist_pending"
        || !lot["manual_reconcile_delivery_id"].is_null()
        || lot["custody_proof_digest"].is_null()
    {
        return false;
    }
    match lot["resolution"].as_str() {
        // 买家已付款、装备已收回：钱在本账本的分配里，退款已离开 Bot 或退件已代管（分配已恢复）。
        Some("equipment_recovered") => {
            !lot["funded_uid"].is_null()
                && !lot["refund_released_at"].is_null()
                && lot["payment_state"] == "satisfied"
                && closed.recovered
                && closed.handoff
                && closed.seller
                && (lot["refund_state"] == "satisfied" || lot["refund_return_held"] == true)
        }
        // 成交已撤销、从未收款：付款、卖方货款与 isekai 交付由恢复处置收口，退款从未激活。
        Some("reclaimed" | "cancelled") => {
            lot["funded_uid"].is_null()
                && closed.payment
                && closed.seller
                && (lot["handoff_id"].is_null() || closed.handoff)
                && lot["refund_business"] == "contingent"
                && lot["refund_state"] == "pending"
                && lot["refund_delivery"].is_null()
        }
        _ => false,
    }
}

/// 在途收款 lot 的类型化预留条目；ID 取自同一行快照，解析失败按无效事实拒绝。
fn reserve_item(
    lot: &Value,
    lot_id: &str,
    face_amount: i64,
) -> Result<FundingCollectionReserveItem, FundingError> {
    let id = |value: &Value| {
        value
            .as_str()
            .ok_or(FundingError::Storage)
            .and_then(|text| Uuid::parse_str(text).map_err(invalid))
    };
    Ok(FundingCollectionReserveItem {
        lot_id: Uuid::parse_str(lot_id).map_err(invalid)?,
        payment_obligation_id: id(&lot["payment_id"])?,
        delivery_id: id(&lot["payment_delivery"])?,
        face_amount,
    })
}

/// 未注资旧 lot 的一个现金义务（卖方货款或买方退款）的去向事实。
struct LegacyLeg {
    obligation_kind: &'static str,
    /// 履约执行状态；没有履约行时为空。
    state: Option<String>,
    /// 钱已离开 Bot：履约 satisfied、留箱结案，或有寄出证明且这次派发没有被退件案件绑定。
    out: bool,
    /// 有寄出证明、未被退件绑定，但履约尚未 satisfied（收件人还没领取）。
    sent_unsatisfied: bool,
    held: bool,
    inbox: bool,
}

impl LegacyLeg {
    fn read(lot: &Value, prefix: &str, obligation_kind: &'static str) -> Self {
        let flag = |name: &str| lot[format!("{prefix}_{name}")] == true;
        let state = lot[format!("{prefix}_state")].as_str().map(str::to_owned);
        let satisfied = state.as_deref() == Some("satisfied");
        let inbox = flag("return_inbox");
        let sent = flag("sent_proven") && !flag("return_bound");
        Self {
            obligation_kind,
            out: satisfied || inbox || sent,
            sent_unsatisfied: sent && !satisfied,
            held: flag("return_held"),
            inbox,
            state,
        }
    }
}

/// 付款已收、没有资金记录的旧 lot：计入隔离上界，并按是否已有账户给出开户阻断或提示。
///
/// 金额：退款已离开 Bot 计 c；否则货款已离开计 t；其余（未寄出、succeeded 但无寄出证明、代管、
/// 退件处理中）计 s+t——钱仍在或已回到 Bot 余额，或去向未证明，多隔离是保守方向。
fn legacy_collected_lot(
    lot: &Value,
    lot_id: &str,
    seller_closed: bool,
    context: &LotContext<'_>,
    totals: &mut LotTotals,
    blockers: &mut Blockers,
) -> Result<(), FundingError> {
    if lot["payment_proof"] != "mooglemail_sent_collected" {
        blockers
            .push(BlockerClass::Proof, format!("lot:{}:payment_source_unproven", lot["lot_id"]));
    }
    let b = number(lot, "buyer_amount")?;
    let c = number(lot, "compensation_amount")?;
    let s = number(lot, "seller_amount")?;
    let t = number(lot, "tax_amount")?;
    let seller = LegacyLeg::read(lot, "seller", "seller_payout");
    let refund = LegacyLeg::read(lot, "refund", "buyer_refund");
    let amount = if refund.out {
        c
    } else if seller.out {
        t
    } else {
        s.checked_add(t).ok_or(FundingError::Invalid)?
    };
    totals.liabilities = totals.liabilities.checked_add(amount).ok_or(FundingError::Invalid)?;
    let refund_target = lot["refund_business"] == "ready";
    if refund_target
        && (lot["resolution"] != "equipment_recovered" || lot["seller_business"] != "blocked")
    {
        blockers.push(
            BlockerClass::Proof,
            format!("lot:{}:refund_alternative_unproven", lot["lot_id"]),
        );
    }
    // 留箱结案的钱在 Bot 收件箱的邮件里，不在观察现金中：只列出，不隔离。
    for (leg, face) in [(&seller, s), (&refund, b)] {
        if leg.inbox {
            totals.notices.push(format!("lot:{}:legacy_inbox_liability", lot["lot_id"]));
            totals.inbox_liabilities.push(json!({
                "lot_id": lot_id,
                "obligation_kind": leg.obligation_kind,
                "amount": face,
            }));
        }
    }
    // 目标义务：退款已就绪时是买方退款，否则是卖方货款。
    let (leg, settled, closed, unsettled_code) = if refund_target {
        let exempt = context.loss_lots.contains(lot_id);
        (&refund, refund.out || refund.held || exempt, exempt, "legacy_refund_unsettled")
    } else {
        (
            &seller,
            seller.out || seller.held || seller_closed,
            seller_closed,
            "legacy_seller_unsettled",
        )
    };
    let satisfied = leg.state.as_deref() == Some("satisfied");
    let reason = if leg.held {
        "return_held"
    } else if leg.sent_unsatisfied {
        "sent_unclaimed"
    } else {
        "unsent"
    };
    let notice = if context.account_exists {
        // 账户建立后，旧 lot 的现金外发没有资金分配，会停在现金门前；本轮没有出口，只列出。
        (!satisfied && !closed && !leg.inbox).then_some("legacy_unfunded_after_opening")
    } else if !settled {
        // 账户一经建立，这笔钱就再也付不出去：先寄完（或结案）再开户。只挡首次开户。
        blockers.push(BlockerClass::Opening, format!("lot:{}:{unsettled_code}", lot["lot_id"]));
        None
    } else {
        // 开户时算已结清，但之后被退回或仍在代管时没有资金分配，退件台不授权再寄或补寄。
        (leg.held || leg.sent_unsatisfied).then_some("legacy_resend_unfunded")
    };
    if let Some(notice) = notice {
        totals.notices.push(format!("lot:{}:{notice}", lot["lot_id"]));
        totals.legacy_unfunded.push(json!({
            "lot_id": lot_id,
            "obligation_kind": leg.obligation_kind,
            "execution_state": leg.state,
            "reason": reason,
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::{Value, json};

    use super::{LotContext, scan};
    use crate::database::settlement::funding::preview::actions::ActionIndex;
    use crate::database::settlement::funding::preview::blockers::Blockers;

    const SETTLED: &str = "lot:\"lot\":relist_blocked_settled";
    const BLOCKED: &str = "lot:\"lot\":recovery_blocked";

    /// lot 查询投影出的一行；未给出的列为 SQL NULL，`fields` 覆盖模板。
    fn row(base: &Value, fields: Value) -> Value {
        let mut row = base.clone();
        for (key, value) in fields.as_object().into_iter().flatten() {
            row[key] = value.clone();
        }
        row
    }

    /// 形态 A：已注资、付款已满足、`equipment_recovered` 精确收口、退款已放行并付清，重挂被赛季
    /// 边界阻断。
    fn recovered() -> Value {
        json!({
            "lot_id": "lot", "buyer_amount": 100, "compensation_amount": 0, "seller_amount": 100,
            "tax_amount": 0, "payment_id": "payment", "payment_state": "satisfied",
            "payment_delivery": "payment_delivery", "seller_state": "failed",
            "seller_error": "recovery_sale_voided", "seller_delivery": null,
            "handoff_id": "handoff", "handoff_state": "failed",
            "handoff_error": "recovery_equipment_recovered", "refund_business": "ready",
            "refund_state": "satisfied", "refund_delivery": "refund_delivery",
            "recovery_id": "recovery", "recovery_stage": "relist_pending",
            "resolution": "equipment_recovered", "blocking_code": "relist_season_closed",
            "manual_reconcile_delivery_id": null, "custody_proof_digest": "\\x2a",
            "refund_released_at": "2026-12-01T00:00:00Z", "equipment_recovered_closed": true,
            "funded_uid": "7003",
        })
    }

    /// 形态 B：isekai 成交已取消、从未收款，付款、交付与卖方货款由恢复处置收口，退款从未激活。
    fn voided() -> Value {
        json!({
            "lot_id": "lot", "buyer_amount": 100, "compensation_amount": 0, "seller_amount": 100,
            "tax_amount": 0, "payment_id": "payment", "payment_state": "failed",
            "payment_delivery": "payment_delivery", "payment_recovery_closed": true,
            "seller_state": "failed", "seller_recovery_closed": true, "handoff_id": "handoff",
            "handoff_state": "failed", "handoff_recovery_closed": true,
            "refund_business": "contingent", "refund_state": "pending", "refund_delivery": null,
            "recovery_id": "recovery", "recovery_stage": "relist_pending",
            "resolution": "cancelled", "blocking_code": "relist_season_closed",
            "manual_reconcile_delivery_id": null, "custody_proof_digest": "\\x2a",
            "refund_released_at": null, "funded_uid": null,
        })
    }

    /// 扫描单个 lot，返回（追加额度的有效阻断，notices）。
    fn scanned(lot: Value) -> (Vec<String>, Vec<String>) {
        let none = HashSet::new();
        let actions = ActionIndex::new(&[], &none, &none);
        let context = LotContext {
            deliveries: &[],
            loss_lots: &none,
            actions: &actions,
            account_exists: true,
        };
        let mut blockers = Blockers::default();
        let totals = scan(&[lot], &context, &mut blockers).expect("扫描 lot");
        (blockers.finish().1.add_funds, totals.notices)
    }

    /// 正例：两种形态，以及各自允许的变体，都只给 notice、不留任何挡追加额度的阻断。
    #[test]
    fn settled_relist_block_is_a_notice() {
        let (a, b) = (recovered(), voided());
        let cases = [
            ("A 退款付清", row(&a, json!({}))),
            ("A 寄售占用阻断", row(&a, json!({"blocking_code": "relist_equipment_held"}))),
            (
                "A 退款退件已代管",
                row(&a, json!({"refund_state": "failed", "refund_return_held": true})),
            ),
            ("B isekai 取消", row(&b, json!({}))),
            (
                "B main 收回（无交付义务）",
                row(
                    &b,
                    json!({
                        "resolution": "reclaimed", "handoff_id": null, "handoff_state": null,
                        "handoff_recovery_closed": null,
                    }),
                ),
            ),
            (
                "B 付款先被 Admin 判失败",
                row(
                    &b,
                    json!({"payment_recovery_closed": false, "payment_admin_failed_closed": true}),
                ),
            ),
        ];
        for (name, lot) in cases {
            let (add_funds, notices) = scanned(lot);
            assert_eq!(add_funds, Vec::<String>::new(), "{name}");
            assert_eq!(notices, vec![SETTLED.to_owned()], "{name}");
        }
    }

    /// 反例（R-N1 至 R-N10）：任一条件不成立，`recovery_blocked` 仍归证明类并挡追加额度，不给
    /// notice。
    #[test]
    fn unsettled_relist_block_stays_a_proof_blocker() {
        let (a, b) = (recovered(), voided());
        let cases = [
            ("R-N1 退款待发", row(&a, json!({"refund_state": "pending"}))),
            ("R-N1 退款已入队", row(&a, json!({"refund_state": "enqueued"}))),
            ("R-N2 没有放行时刻", row(&a, json!({"refund_released_at": null}))),
            ("R-N3 恢复投递失败", row(&a, json!({"blocking_code": "recovery_delivery_failed"}))),
            ("R-N3 归属不明", row(&a, json!({"blocking_code": "send_unattributed"}))),
            ("R-N3 证据不符", row(&a, json!({"blocking_code": "evidence_mismatch"}))),
            ("R-N3 COD 被判失败", row(&a, json!({"blocking_code": "cod_delivery_admin_failed"}))),
            ("R-N4 人工核对指针", row(&a, json!({"manual_reconcile_delivery_id": "take"}))),
            ("R-N5 没有在库证明", row(&a, json!({"custody_proof_digest": null}))),
            ("R-N6 阶段已完成", row(&a, json!({"recovery_stage": "completed"}))),
            ("R-N6 阶段在退款", row(&a, json!({"recovery_stage": "refunding"}))),
            ("R-N7 未注资", row(&a, json!({"funded_uid": null}))),
            ("R-N8 退款普通失败", row(&a, json!({"refund_state": "failed"}))),
            ("R-N8 退款转人工", row(&a, json!({"refund_state": "manual_reconcile"}))),
            (
                "R-N8 退款退件留箱结案",
                row(&a, json!({"refund_state": "failed", "refund_return_inbox": true})),
            ),
            ("R-N9 收口处置不成立", row(&a, json!({"equipment_recovered_closed": false}))),
            ("R-N9 交付普通失败", row(&a, json!({"handoff_error": "send_rejected"}))),
            ("R-N9 卖方货款普通失败", row(&a, json!({"seller_error": "send_rejected"}))),
            ("R-N9 卖方货款已有投递", row(&a, json!({"seller_delivery": "payout"}))),
            ("A 付款未满足", row(&a, json!({"payment_state": "enqueued"}))),
            ("R-N10 付款未收口", row(&b, json!({"payment_recovery_closed": false}))),
            (
                "R-N10 只判失败的标记而付款不是 failed",
                row(
                    &b,
                    json!({
                        "payment_recovery_closed": false, "payment_admin_failed_closed": true,
                        "payment_state": "manual_reconcile",
                    }),
                ),
            ),
            ("R-N10 退款义务已就绪", row(&b, json!({"refund_business": "ready"}))),
            ("R-N10 退款已有投递", row(&b, json!({"refund_delivery": "refund_delivery"}))),
            ("R-N10 退款履约已入队", row(&b, json!({"refund_state": "enqueued"}))),
            ("R-N10 已注资", row(&b, json!({"funded_uid": "7003"}))),
            ("R-N10 交付未收口", row(&b, json!({"handoff_recovery_closed": false}))),
            ("R-N10 卖方货款未收口", row(&b, json!({"seller_recovery_closed": false}))),
            ("B 带人工核对指针", row(&b, json!({"manual_reconcile_delivery_id": "take"}))),
            ("B 没有在库证明", row(&b, json!({"custody_proof_digest": null}))),
            ("B 其他阻断码", row(&b, json!({"blocking_code": "send_unattributed"}))),
            ("其他 resolution", row(&b, json!({"resolution": "returned_after_three_cod_returns"}))),
            ("没有 resolution", row(&b, json!({"resolution": null}))),
        ];
        for (name, lot) in cases {
            let (add_funds, notices) = scanned(lot);
            assert!(add_funds.iter().any(|item| item == BLOCKED), "{name}：{add_funds:?}");
            assert!(!notices.iter().any(|item| item == SETTLED), "{name}：{notices:?}");
        }
    }

    /// 没有阻断码的记录既不阻断也不给 notice。
    #[test]
    fn unblocked_recovery_reports_nothing() {
        for base in [recovered(), voided()] {
            let (add_funds, notices) = scanned(row(&base, json!({"blocking_code": null})));
            assert_eq!(add_funds, Vec::<String>::new());
            assert_eq!(notices, Vec::<String>::new());
        }
    }
}
