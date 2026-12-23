//! 预览的投递段：结果未知、资产不明的投递与尚未寄出的旧附件隔离额。
//!
//! 原付款投递停在 Admin 判失败或 `manual_reconcile`、成交已由同一恢复记录撤销收口时（查询投影的
//! `admin_failed_recovery_closed`、`manual_reconcile_recovery_closed`，判据见
//! `settlement/fulfillment/recovery_closure.rs`），外部结果已由被消费的退件给出、装备与 COD 的去向
//! 由恢复处置说明，不再按结果未知或资产不明阻断。两列都进 `facts.deliveries`，由预览摘要覆盖。
//!
//! 寄售退件接管的 Take 在写前重读原信页面、得到否定结论而转 `manual_reconcile` 时没有任何外写
//! （查询投影的 `return_take_unwritten_reconciled`），不按结果未知阻断，只进提示。

use std::collections::HashSet;

use auction_application::settlement::FundingError;
use serde_json::Value;
use sqlx::Postgres;

use super::actions::ActionIndex;
use super::blockers::{BlockerClass, Blockers};
use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::storage;

/// 投递连同本 UID 对其结算义务的用途分配覆盖，以及以它为 Take 投递的结算退件领回事实；每个义务
/// 至多一行分配（`settlement_funding_obligation_once`），`take_delivery_id` 唯一，连接不放大行数。
/// 两个 `*_recovery_closed` 与 `return_take_unwritten_reconciled` 是相关子查询的布尔投影，同样不
/// 放大行数。
///
/// `return_take_unwritten_reconciled` 的每一项都对照生产写入的行形态（不变量 4、6）：
/// - 来源与操作：处置投递由 `create_work_in_tx` 以 `consignment_disposition`、`operation = take`、
///   顶层 `credits = 0`、`cod = 0` 写入，冻结清单的金额在 `expected_manifest` 里，这里两处都要求为 0；
/// - 属于退件接管：接管行以 `take_work_id`、`take_delivery_id`、`decision_id` 三项指认它唯一的
///   Take 工作，与退件 Take 领取用同一组连接条件；
/// - 没有起写事实：POST 许可只由起写事务首次提交铸造（`mail_disposition_write_starts`，只追加），
///   起写先于任何写请求持久化，进程在两者之间崩溃留下的是“有起写、无证明”；起写要求投递仍是
///   当前领取的 `claimed`，所以已转 `manual_reconcile` 的投递之后也不可能再起写。没有起写行即
///   确知这份工作从未发出过写请求。
pub(super) async fn query(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
) -> Result<Value, FundingError> {
    sqlx::query_scalar(concat!(
        r#"SELECT COALESCE(jsonb_agg(to_jsonb(x) ORDER BY x.id),'[]')
           FROM (
               SELECT d.id,
                      d.origin_kind,
                      d.origin_id,
                      d.status,
                      d.fencing_version,
                      d.sending_at,
                      d.completed_at,
                      d.failure_code,
                      d.external_reference,
                      d.request_digest,
                      d.payload->'operation' operation,
                      d.payload->'world' world,
                      d.payload->'credits' credits,
                      d.payload->'cod' cod,
                      d.result_metadata->'resolution' resolution,
                      a.uid funded_uid,
                      a.state funded_state,
                      o.obligation_kind,
                      o.carrier_credit,
                      o.business_state obligation_business,
                      cover.amount covered_amount,
                      rt.credits return_take_credits,
                      rt.cod return_take_cod,
                      "#,
        crate::database::settlement::fulfillment::admin_failed_payment_closure_sql!("d"),
        r#" admin_failed_recovery_closed,
                      "#,
        crate::database::settlement::fulfillment::unknown_outcome_payment_closure_sql!("d"),
        r#" manual_reconcile_recovery_closed,
                      (d.origin_kind='consignment_disposition'
                       AND d.status='manual_reconcile'
                       AND d.sending_at IS NULL
                       AND d.external_reference IS NULL
                       AND d.payload->'operation'='"take"'::jsonb
                       AND d.payload->'credits'='0'::jsonb
                       AND d.payload->'cod'='0'::jsonb
                       AND d.payload#>'{expected_manifest,credits}'='0'::jsonb
                       AND d.payload#>'{expected_manifest,cod}'='0'::jsonb
                       AND EXISTS(
                           SELECT 1
                           FROM public.consignment_return_intakes intake
                           JOIN public.mail_disposition_work w
                             ON w.id=intake.take_work_id
                            AND w.delivery_id=intake.take_delivery_id
                            AND w.decision_id=intake.decision_id
                           WHERE intake.take_delivery_id=d.id AND w.action='take')
                       AND NOT EXISTS(
                           SELECT 1 FROM public.mail_disposition_write_starts s
                           WHERE s.delivery_id=d.id)
                       AND NOT EXISTS(
                           SELECT 1
                           FROM public.mail_disposition_write_starts s
                           JOIN public.mail_disposition_work w ON w.id=s.work_id
                           WHERE w.delivery_id=d.id)
                      ) return_take_unwritten_reconciled
               FROM public.deliveries d
               LEFT JOIN public.settlement_funding_allocations a ON a.delivery_id=d.id
               LEFT JOIN public.settlement_obligations o
                 ON d.origin_kind='settlement'
                AND o.id=CASE WHEN pg_input_is_valid(d.origin_id,'uuid')
                              THEN d.origin_id::uuid END
               LEFT JOIN public.settlement_funding_allocations cover
                 ON cover.obligation_id=o.id
                AND cover.uid=$1
                AND cover.state='available'
                AND cover.purpose IN ('seller','refund')
               LEFT JOIN public.settlement_return_takes rt ON rt.take_delivery_id=d.id
           ) x"#
    ))
    .bind(uid)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)
}

/// 扫描全部投递，返回尚未寄出的旧附件隔离额。`account_protected` 表示本 UID 已有 `ready` 或
/// `frozen` 账户。不阻断、只需列出的事项追加到 `notices`。
pub(super) fn scan(
    rows: &[Value],
    excluded: &HashSet<String>,
    actions: &ActionIndex<'_>,
    account_protected: bool,
    blockers: &mut Blockers,
    notices: &mut Vec<String>,
) -> Result<i64, FundingError> {
    let mut liabilities = 0i64;
    for delivery in rows {
        // 只解除该旧投递的未知结果门；不标成功、不重发，也不授予任何可消费资金。
        if delivery["id"].as_str().is_some_and(|id| excluded.contains(id)) {
            continue;
        }
        let state = delivery["status"].as_str().ok_or(FundingError::Storage)?;
        // 资金占用已按系统证明释放的未寄出投递：没有外写，不是结果未知，资产也没有离开 Bot。
        // 即使这两个字段被伪造，分配级的 funding_outcome_unknown 仍独立阻断。
        let released = state == "failed"
            && delivery["failure_code"] == "funding_released_unsent"
            && delivery["resolution"] == "operator_released_unsent";
        // 原付款投递被 Admin 判失败、或停在结果未知，之后由同一恢复记录撤销成交并在当前 fence 上
        // 留下收口处置：退件已被消费、装备已取回，外部结果与资产去向都有只追加的事实说明。判据
        // 各自绑定投递状态，状态一变（如被更正为已寄出）即失效；`sending` 从不放行（不变量 6）。
        let admin_failed_closed =
            state == "failed" && delivery["admin_failed_recovery_closed"] == true;
        let unknown_closed =
            state == "manual_reconcile" && delivery["manual_reconcile_recovery_closed"] == true;
        // 退件接管的 Take 在写前重读原信页面、得到否定结论而转人工：没有起写事实、零外写，
        // 冻结清单不带 Credits 与 COD。系统确知没有写请求发出，不是结果未知；这一行没有任何
        // 命令能再改，照旧阻断会让所有 UID 的开户与追加额度永久被一封退件挡住。判据绑定来源、
        // 状态与金额，任一项不符（含已起写）即照常阻断（不变量 4、6）。
        let unwritten_return_take = state == "manual_reconcile"
            && delivery["origin_kind"] == "consignment_disposition"
            && delivery["credits"].as_i64() == Some(0)
            && delivery["cod"].as_i64() == Some(0)
            && delivery["return_take_unwritten_reconciled"] == true;
        if unwritten_return_take {
            notices.push(format!("delivery:{}:return_take_reconciled_unwritten", delivery["id"]));
        }
        if !released
            && !admin_failed_closed
            && !unknown_closed
            && !unwritten_return_take
            && (matches!(state, "sending" | "manual_reconcile")
                || (state == "failed" && !delivery["sending_at"].is_null()))
        {
            blockers
                .push(BlockerClass::Proof, format!("delivery:{}:outcome_unknown", delivery["id"]));
        }
        if !delivery["funded_uid"].is_null() {
            continue;
        }
        let credits = delivery["credits"].as_i64();
        let cod = delivery["cod"].as_i64();
        if credits.is_none()
            || cod.is_none()
            || credits.is_some_and(|n| n < 0)
            || cod.is_some_and(|n| n < 0)
        {
            blockers
                .push(BlockerClass::Proof, format!("delivery:{}:assets_unbounded", delivery["id"]));
            continue;
        }
        // 恢复接管退件后被终结的原结算投递从未进入发送围栏，资产没有离开 Bot（由同事务的恢复
        // 收口处置说明去向），不是失败但资产不明的投递。
        let superseded =
            delivery["failure_code"] == "recovery_superseded" && delivery["sending_at"].is_null();
        if state == "failed"
            && !superseded
            && !released
            && !admin_failed_closed
            && (credits != Some(0) || cod != Some(0))
        {
            blockers.push(
                BlockerClass::Proof,
                format!("delivery:{}:failed_assets_unproven", delivery["id"]),
            );
        }
        if matches!(state, "prepared" | "pending" | "claimed")
            && credits.is_some_and(|n| n > 0)
            && !covered_by_allocation(delivery, credits, account_protected)
        {
            // 即使已在lot上界中计入，也保守重复隔离旧附件；不让旧prepared逃过门。
            liabilities = liabilities
                .checked_add(credits.ok_or(FundingError::Invalid)?)
                .ok_or(FundingError::Invalid)?;
        }
        if state == "succeeded"
            && delivery["origin_kind"] != "settlement"
            && credits.is_some_and(|n| n > 0)
            && !proven_return_take(delivery, credits, cod)
            && !actions.settled_cash_action(delivery, credits, cod)
        {
            blockers.push(
                BlockerClass::Proof,
                format!("delivery:{}:legacy_generic_cash_unattributed", delivery["id"]),
            );
        }
    }
    Ok(liabilities)
}

/// 结算退件的 Take 投递领回的现金已有归属：领回事实（`settlement_return_takes`，只追加，只在精确
/// 领取证明成立时与资金返还同事务写入）以它为 Take 投递，且金额与载荷逐项相等。未注资 lot 的这笔钱
/// 由 lot 段按 s+t 隔离，已注资 lot 的原分配已恢复为 `available`。
///
/// 不变量 6：只认来源、操作与领回事实三项俱全的；已成功但尚未收口、证明不成立而转人工的 Take，
/// 以及其他来源的现金投递，继续按去向不明阻断（已凭证明收口的恢复动作投递见
/// `ActionIndex::settled_cash_action`）。
fn proven_return_take(delivery: &Value, credits: Option<i64>, cod: Option<i64>) -> bool {
    delivery["origin_kind"] == "settlement_return_action"
        && delivery["operation"] == "take"
        && credits.is_some()
        && cod.is_some()
        && delivery["return_take_credits"].as_i64() == credits
        && delivery["return_take_cod"].as_i64() == cod
}

/// 待寄投递的现金已在本 UID 的账本内、不是旧责任：
///
/// 1. 钱已在该结算义务的 `seller` / `refund` 用途分配里。查询已限定 义务、UID、`available`、用途
///    四项，这里再要求金额与投递现金相等；不看分配的投递指针：退件返还后分配恢复为
///    `available` 且指针清空，补寄投递在预留前尚未绑定。
/// 2. 账户内的付款载体：载体的 1C 在预留时才从自有额度划拨，此前没有用途分配。只认形状完全
///    相符的（载体义务、`ready`、现金等于冻结的载体额）。
///
/// 任一项写宽都会少隔离旧责任（不变量 6）：形状不符的仍按旧附件隔离。
fn covered_by_allocation(delivery: &Value, credits: Option<i64>, account_protected: bool) -> bool {
    if credits.is_none() {
        return false;
    }
    if delivery["covered_amount"].as_i64() == credits {
        return true;
    }
    account_protected
        && delivery["obligation_kind"] == "winner_payment_carrier_cod"
        && delivery["obligation_business"] == "ready"
        && delivery["carrier_credit"].as_i64() == credits
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::{Value, json};

    use super::scan;
    use crate::database::settlement::funding::preview::actions::ActionIndex;
    use crate::database::settlement::funding::preview::blockers::Blockers;

    /// 投递查询投影出的一行；未给出的列为 SQL NULL。
    fn row(id: &str, fields: Value) -> Value {
        let mut row = json!({
            "id": id, "origin_kind": "settlement", "status": "pending", "sending_at": null,
            "failure_code": null, "operation": "send", "credits": 0, "cod": 0,
            "resolution": null, "funded_uid": null, "obligation_kind": null,
            "carrier_credit": null, "obligation_business": null, "covered_amount": null,
            "return_take_credits": null, "return_take_cod": null,
            "admin_failed_recovery_closed": false, "manual_reconcile_recovery_closed": false,
            "return_take_unwritten_reconciled": false,
        });
        for (key, value) in fields.as_object().into_iter().flatten() {
            row[key] = value.clone();
        }
        row
    }

    fn scanned(rows: &[Value], account_protected: bool) -> (i64, Vec<String>) {
        scanned_with(rows, &[], account_protected)
    }

    fn scanned_with(
        rows: &[Value],
        actions: &[Value],
        account_protected: bool,
    ) -> (i64, Vec<String>) {
        let (liabilities, blockers, _) = scanned_with_notices(rows, actions, account_protected);
        (liabilities, blockers)
    }

    fn scanned_with_notices(
        rows: &[Value],
        actions: &[Value],
        account_protected: bool,
    ) -> (i64, Vec<String>, Vec<String>) {
        let none = HashSet::new();
        let actions = ActionIndex::new(actions, &none, &none);
        let mut blockers = Blockers::default();
        let mut notices = Vec::new();
        let liabilities =
            scan(rows, &none, &actions, account_protected, &mut blockers, &mut notices)
                .expect("扫描投递");
        (liabilities, blockers.finish().0, notices)
    }

    /// 写前转人工的退件接管 Take：投影为真且来源、状态、金额都相符时只给提示；投影为假（已起写、
    /// 不是退件 Take）、金额非 0、其他来源或其他状态一律照常阻断。
    #[test]
    fn unwritten_reconciled_return_take_is_a_notice_only_in_its_exact_shape() {
        let take = |id: &str, fields: Value| {
            let mut take = row(
                id,
                json!({
                    "origin_kind": "consignment_disposition", "operation": "take",
                    "status": "manual_reconcile", "return_take_unwritten_reconciled": true,
                }),
            );
            for (key, value) in fields.as_object().into_iter().flatten() {
                take[key] = value.clone();
            }
            take
        };
        let rows = [
            take("a_unwritten", json!({})),
            take("b_started_or_plain_work", json!({"return_take_unwritten_reconciled": false})),
            take("c_credits", json!({"credits": 1})),
            take("d_cod", json!({"cod": 1})),
            take("e_other_origin", json!({"origin_kind": "settlement"})),
            take("f_sending", json!({"status": "sending"})),
            take("g_null_flag", json!({"return_take_unwritten_reconciled": null})),
        ];
        let (liabilities, blockers, notices) = scanned_with_notices(&rows, &[], true);
        assert_eq!(liabilities, 0);
        assert_eq!(notices, ["delivery:\"a_unwritten\":return_take_reconciled_unwritten"]);
        let expected: Vec<String> = [
            "b_started_or_plain_work",
            "c_credits",
            "d_cod",
            "e_other_origin",
            "f_sending",
            "g_null_flag",
        ]
        .iter()
        .map(|id| format!("delivery:\"{id}\":outcome_unknown"))
        .collect();
        assert_eq!(blockers, expected);
    }

    /// 带载体现金的恢复投递（isekai 的违约召回与取消领回）：动作以它为投递、已 `satisfied`、
    /// 种类与操作及证明对应、冻结预期等于载荷时才不报去向不明；任一项不符照常阻断。
    #[test]
    fn succeeded_cash_recovery_delivery_needs_a_settled_matching_action() {
        let delivery = |id: &str, operation: &str| {
            row(
                id,
                json!({
                    "origin_kind": "settlement_recovery_action", "operation": operation,
                    "status": "succeeded", "sending_at": "2026-01-01T00:00:00Z",
                    "credits": 1, "cod": if operation == "return" { 101 } else { 0 },
                }),
            )
        };
        let action = |delivery_id: &str, kind: &str, proof: &str, fields: Value| {
            let mut action = json!({
                "id": format!("action-{delivery_id}"), "recovery_id": "recovery", "kind": kind,
                "execution_state": "satisfied", "delivery_id": delivery_id, "proof_kind": proof,
                "expected_credits": 1,
                "expected_cod": if kind == "payment_recall" { 101 } else { 0 },
            });
            for (key, value) in fields.as_object().into_iter().flatten() {
                action[key] = value.clone();
            }
            action
        };
        const RECALLED: &str = "delivery_recovery_recall_succeeded";
        const RETURNED: &str = "recovery_recall_return_recorded";
        const TAKEN: &str = "delivery_recovery_take_succeeded";
        let mut foreign = delivery("other_origin", "take");
        foreign["origin_kind"] = json!("mail_intake");
        let rows = [
            delivery("recalled", "return"),
            delivery("returned", "return"),
            delivery("taken", "take"),
            delivery("no_action", "take"),
            delivery("manual", "take"),
            delivery("failed", "return"),
            delivery("paid", "return"),
            delivery("credits_differ", "take"),
            delivery("cod_differs", "return"),
            delivery("kind_mismatch", "return"),
            delivery("other_kind", "take"),
            foreign,
        ];
        let actions = [
            action("recalled", "payment_recall", RECALLED, json!({})),
            action("returned", "payment_recall", RETURNED, json!({})),
            action("taken", "cancel_carrier_take", TAKEN, json!({})),
            action(
                "manual",
                "cancel_carrier_take",
                TAKEN,
                json!({"execution_state": "manual_reconcile", "proof_kind": null}),
            ),
            action(
                "failed",
                "payment_recall",
                RECALLED,
                json!({"execution_state": "failed", "proof_kind": null}),
            ),
            action("paid", "payment_recall", "recovery_recall_payment_observed", json!({})),
            action("credits_differ", "cancel_carrier_take", TAKEN, json!({"expected_credits": 2})),
            action("cod_differs", "payment_recall", RECALLED, json!({"expected_cod": 100})),
            action("kind_mismatch", "cancel_carrier_take", TAKEN, json!({"expected_cod": 101})),
            action("other_kind", "recover_equipment_take", TAKEN, json!({})),
            action("other_origin", "cancel_carrier_take", TAKEN, json!({})),
        ];
        let (liabilities, blockers) = scanned_with(&rows, &actions, true);
        assert_eq!(liabilities, 0);
        let expected: Vec<String> = [
            "cod_differs",
            "credits_differ",
            "failed",
            "kind_mismatch",
            "manual",
            "no_action",
            "other_kind",
            "other_origin",
            "paid",
        ]
        .iter()
        .map(|id| format!("delivery:\"{id}\":legacy_generic_cash_unattributed"))
        .collect();
        assert_eq!(blockers, expected);
    }

    /// 成功的结算退件 Take：领回事实的金额与载荷逐项相等才算有归属；没有事实、金额不等、
    /// 其他来源或其他操作的现金投递照常报去向不明。
    #[test]
    fn succeeded_cash_take_needs_a_matching_return_take_fact() {
        let take = |id: &str, fields: Value| {
            let mut take = row(
                id,
                json!({
                    "origin_kind": "settlement_return_action", "operation": "take",
                    "status": "succeeded", "sending_at": "2026-01-01T00:00:00Z", "credits": 90,
                    "return_take_credits": 90, "return_take_cod": 0,
                }),
            );
            for (key, value) in fields.as_object().into_iter().flatten() {
                take[key] = value.clone();
            }
            take
        };
        let rows = [
            take("proven", json!({})),
            take("unsettled", json!({"return_take_credits": null, "return_take_cod": null})),
            take("credits_differ", json!({"return_take_credits": 89})),
            take("cod_differs", json!({"return_take_cod": 1})),
            take("other_origin", json!({"origin_kind": "settlement_recovery_action"})),
            take("other_operation", json!({"operation": "send"})),
        ];
        let (liabilities, blockers) = scanned(&rows, true);
        assert_eq!(liabilities, 0);
        let expected: Vec<String> =
            ["cod_differs", "credits_differ", "other_operation", "other_origin", "unsettled"]
                .iter()
                .map(|id| format!("delivery:\"{id}\":legacy_generic_cash_unattributed"))
                .collect();
        assert_eq!(blockers, expected);
    }

    /// 待寄投递的隔离：等额的用途分配覆盖、账户内形状相符的载体不计；金额不等、没有账户的
    /// 载体、现金与载体额不符的仍按旧附件隔离。
    #[test]
    fn pending_cash_is_isolated_unless_covered() {
        let carrier = |credits: i64| {
            row(
                "carrier",
                json!({
                    "credits": credits, "cod": 101, "carrier_credit": 1,
                    "obligation_kind": "winner_payment_carrier_cod",
                    "obligation_business": "ready",
                }),
            )
        };
        let payout = |covered: Value| {
            row(
                "payout",
                json!({
                    "credits": 90, "obligation_kind": "seller_payout",
                    "obligation_business": "ready", "carrier_credit": 0,
                    "covered_amount": covered,
                }),
            )
        };
        for (rows, account_protected, expected) in [
            (vec![payout(json!(90))], false, 0),
            (vec![payout(json!(89))], true, 90),
            (vec![payout(Value::Null)], true, 90),
            (vec![carrier(1)], true, 0),
            (vec![carrier(1)], false, 1),
            (vec![carrier(2)], true, 2),
        ] {
            let (liabilities, blockers) = scanned(&rows, account_protected);
            assert_eq!(liabilities, expected, "{rows:?} {account_protected}");
            assert_eq!(blockers, Vec::<String>::new());
        }
    }

    /// 原付款投递由恢复撤销收口：判据列为真且状态与之对应时不报结果未知与资产不明；列为真但
    /// 状态不符（被更正为已寄出、仍在发送）或列为假时照报。
    #[test]
    fn recovery_closed_payment_delivery_is_not_unknown_only_in_its_own_state() {
        let sent = |id: &str, status: &str, fields: Value| {
            let mut delivery = row(
                id,
                json!({"status": status, "sending_at": "2026-01-01T00:00:00Z", "cod": 100}),
            );
            for (key, value) in fields.as_object().into_iter().flatten() {
                delivery[key] = value.clone();
            }
            delivery
        };
        let admin = json!({"admin_failed_recovery_closed": true});
        let unknown = json!({"manual_reconcile_recovery_closed": true});
        let rows = [
            sent("a_failed_closed", "failed", admin.clone()),
            sent("b_failed_open", "failed", json!({})),
            sent("c_failed_other_flag", "failed", unknown.clone()),
            sent("d_manual_closed", "manual_reconcile", unknown.clone()),
            sent("e_manual_open", "manual_reconcile", json!({})),
            sent("f_manual_other_flag", "manual_reconcile", admin.clone()),
            sent("g_sending_flagged", "sending", unknown),
            sent("h_succeeded_flagged", "succeeded", admin),
        ];
        let (liabilities, blockers) = scanned(&rows, true);
        assert_eq!(liabilities, 0);
        let mut expected: Vec<String> = [
            "b_failed_open:failed_assets_unproven",
            "b_failed_open:outcome_unknown",
            "c_failed_other_flag:failed_assets_unproven",
            "c_failed_other_flag:outcome_unknown",
            "e_manual_open:outcome_unknown",
            "f_manual_other_flag:outcome_unknown",
            "g_sending_flagged:outcome_unknown",
        ]
        .iter()
        .map(|item| {
            let (id, code) = item.split_once(':').expect("id:code");
            format!("delivery:\"{id}\":{code}")
        })
        .collect();
        expected.sort();
        assert_eq!(blockers, expected);
    }
}
