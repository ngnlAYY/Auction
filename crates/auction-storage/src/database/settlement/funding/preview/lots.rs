//! 预览的 lot 段：逐 lot 的责任证明、在途收款与未注资旧 lot 的隔离额。
//!
//! 未注资旧 lot（付款已收、没有资金记录）的阻断与金额用同一组事实判定：货款或退款是否已经离开
//! Bot，只认履约 `satisfied`、退件留箱结案与全仓共用的寄出证明（`delivery_has_frozen_sent_proof`）。
//! 只是状态为 `succeeded` 而没有证明的投递既不算结清，也不减金额（不变量 6）。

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
    // 未收口的收款。
    let payment_closed = lot["payment_recovery_closed"] == true;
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
    if !lot["blocking_code"].is_null() {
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
