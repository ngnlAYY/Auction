//! 完整责任快照：旧无UID责任只隔离扣占，绝不改历史归属或生成收款事实。
//!
//! 阻断项在产生时带类别（`blockers`），首次开户看全集，已有账户的追加额度与零额复核各看自己的
//! 有效集合；在途收款按面额给出预留（追加额度不被它挡住，提交时逐笔登记预留事实），只提示不阻断
//! 的事项进 `notices`。预览只读，最终写在同一
//! 事务内重算同一快照，预览列出的拒绝原因就是最终写会拒绝的原因（不变量 2、6）。

use std::collections::HashSet;

use auction_application::settlement::FundingError;
use auction_application::settlement::{
    FundingCashFloor, FundingFuture, FundingPreview, FundingReconciliationCommand,
    FundingReconciliationReader, FundingReconciliationResult,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Postgres;

use self::actions::ActionIndex;
use self::blockers::{BlockerClass, Blockers};
use self::lots::LotContext;
use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::classification;
use crate::database::settlement::funding::consignment::preview::consignment_preview;
use crate::database::settlement::funding::{invalid, storage};

mod actions;
mod blockers;
mod deliveries;
mod lots;

impl FundingReconciliationReader for crate::DatabaseStore {
    fn preview_funding(&self, expected_uid: String) -> FundingFuture<'_, FundingPreview> {
        Box::pin(async move {
            auction_domain::FundingAccountKey::new(&expected_uid).map_err(invalid)?;
            // 只读的序列化事务同样可能在并发资金写入下以 40001 中止；与写路径同口径有界重试。
            crate::database::retry_serializable(
                self.pool(),
                auction_observability::DatabaseTransactionOwner::Funding,
                |error: &FundingError| matches!(error, FundingError::SerializationConflict),
                || read_preview(self, &expected_uid),
            )
            .await
        })
    }
    fn replay_funding(
        &self,
        command: FundingReconciliationCommand,
    ) -> FundingFuture<'_, Option<FundingReconciliationResult>> {
        Box::pin(self.pool().observe_transaction(
            auction_observability::DatabaseTransactionOwner::Funding,
            async move {
                command.validate()?;
                let mut tx = self.pool().begin_with("BEGIN READ ONLY").await.map_err(storage)?;
                let result = super::reconciliation::replay_command(&mut tx, &command).await?;
                tx.commit().await.map_err(storage)?;
                Ok(result)
            },
        ))
    }
}

async fn read_preview(
    store: &crate::DatabaseStore,
    expected_uid: &str,
) -> Result<FundingPreview, FundingError> {
    let mut tx = store
        .pool()
        .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE, READ ONLY")
        .await
        .map_err(storage)?;
    let result = snapshot(&mut tx, expected_uid).await?;
    tx.commit().await.map_err(storage)?;
    Ok(result)
}

async fn array(
    tx: &mut Transaction<'_, Postgres>,
    query: &'static str,
) -> Result<Value, FundingError> {
    sqlx::query_scalar(query).fetch_one(&mut **tx).await.map_err(storage)
}

fn rows(value: &Value) -> Result<&[Value], FundingError> {
    value.as_array().map(Vec::as_slice).ok_or(FundingError::Storage)
}

/// 本 UID 的账户与未支出占用。
struct AccountTotals {
    version: i64,
    status: String,
    exists: bool,
    allocated: i64,
    isolated: i64,
    /// 已有补偿分配的未支出合计，用来抵减新增补偿需求。
    compensation: i64,
}

fn account_totals(
    uid: &str,
    accounts: &[Value],
    allocations: &[Value],
    blockers: &mut Blockers,
) -> Result<AccountTotals, FundingError> {
    let mut totals = AccountTotals {
        version: 0,
        status: "unreconciled".to_owned(),
        exists: false,
        allocated: 0,
        isolated: 0,
        compensation: 0,
    };
    for account in accounts {
        if account["uid"] == uid {
            totals.exists = true;
            totals.version = number(account, "state_version")?;
            totals.status = account["status"].as_str().ok_or(FundingError::Storage)?.to_owned();
        } else if matches!(account["status"].as_str(), Some("ready" | "frozen")) {
            blockers.push(
                BlockerClass::Structural,
                "other_uid_protected_account_requires_reconciliation".to_owned(),
            );
        }
    }
    for allocation in allocations {
        if allocation["uid"] != uid {
            continue;
        }
        if matches!(allocation["state"].as_str(), Some("unknown" | "in_flight")) {
            blockers.push(BlockerClass::Structural, "funding_outcome_unknown".to_owned());
        }
        if allocation["state"] != "spent" {
            let amount = number(allocation, "amount")?;
            totals.allocated = totals.allocated.checked_add(amount).ok_or(FundingError::Invalid)?;
            if allocation["purpose"] == "quarantine" {
                totals.isolated =
                    totals.isolated.checked_add(amount).ok_or(FundingError::Invalid)?;
            }
            if allocation["purpose"] == "compensation" {
                totals.compensation = totals.compensation.saturating_add(amount);
            }
        }
    }
    Ok(totals)
}

pub(super) async fn snapshot(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
) -> Result<FundingPreview, FundingError> {
    let lots = lots::query(tx).await?;
    let deliveries = deliveries::query(tx, uid).await?;
    let recovery_actions = actions::query(tx).await?;
    let economics = array(
        tx,
        r#"SELECT COALESCE(jsonb_agg(to_jsonb(x) ORDER BY x.settled_at,x.auction_id),'[]')
           FROM (
               SELECT s.auction_id,
                      a.world_id,
                      s.opening_pool_balance,
                      s.closing_pool_balance,
                      s.tax_total,
                      s.compensation_total,
                      s.settled_at
               FROM public.auction_settlements s
               JOIN public.auctions a ON a.id=s.auction_id
           ) x"#,
    )
    .await?;
    let pools =
        array(tx, "SELECT COALESCE(jsonb_agg(to_jsonb(p)),'[]') FROM public.compensation_pool p")
            .await?;
    let all_accounts = array(
        tx,
        r#"SELECT COALESCE(jsonb_agg(to_jsonb(a) ORDER BY uid),'[]')
           FROM public.settlement_funding_accounts a"#,
    )
    .await?;
    let allocations = array(
        tx,
        r#"SELECT COALESCE(jsonb_agg(to_jsonb(a) ORDER BY uid,id),'[]')
           FROM public.settlement_funding_allocations a"#,
    )
    .await?;
    let repaired = classification::repaired_deliveries(tx, uid).await?;
    let assetless = classification::assetless_notifications(tx).await?;
    let assetless_failed = classification::assetless_terminal_failures(tx).await?;
    let unwritten_recalls = classification::unwritten_recalls(tx).await?;
    let assetless_failed_ids = classification::ids(&assetless_failed);
    let unwritten_recall_ids = classification::ids(&unwritten_recalls);
    let mut excluded = classification::ids(&repaired);
    excluded.extend(classification::ids(&assetless));
    excluded.extend(assetless_failed_ids.iter().cloned());
    excluded.extend(unwritten_recall_ids.iter().cloned());
    let losses = crate::database::delivery::equipment_loss::trusted_losses(tx, uid).await?;
    excluded.extend(losses.iter().map(|(_, delivery)| delivery.to_string()));
    let loss_lots: HashSet<String> = losses.iter().map(|(lot, _)| lot.to_string()).collect();
    // 寄售段：本 UID 的现金退件阻断与全局 record_only 门，与 opening 最终写同一事实（不变量 2、6）。
    let consignment = consignment_preview(tx, uid).await?;

    let mut blockers = Blockers::default();
    let account = account_totals(uid, rows(&all_accounts)?, rows(&allocations)?, &mut blockers)?;
    let delivery_rows = rows(&deliveries)?;
    let action_rows = rows(&recovery_actions)?;
    let action_index = ActionIndex::new(action_rows, &unwritten_recall_ids, &assetless_failed_ids);
    let mut lot_totals = lots::scan(
        rows(&lots)?,
        &LotContext {
            deliveries: delivery_rows,
            loss_lots: &loss_lots,
            actions: &action_index,
            account_exists: account.exists,
        },
        &mut blockers,
    )?;
    let mut delivery_notices = Vec::new();
    let delivery_liabilities = deliveries::scan(
        delivery_rows,
        &excluded,
        &action_index,
        matches!(account.status.as_str(), "ready" | "frozen"),
        &mut blockers,
        &mut delivery_notices,
    )?;
    action_index.scan(action_rows, &lot_totals.collection_recoveries, &mut blockers);
    let mut worlds = HashSet::new();
    for row in rows(&economics)? {
        let world = row["world_id"].as_str().ok_or(FundingError::Storage)?;
        if worlds.insert(world) && row["opening_pool_balance"].as_i64() != Some(0) {
            blockers.push(BlockerClass::Proof, format!("legacy_opening_pool_unexplained:{world}"));
        }
    }
    // 新增需求下限为零；既有补偿仍完整计入allocated，不释放多余占用。
    let compensation = lot_totals.compensation.saturating_sub(account.compensation).max(0);
    // 既有隔离永不自动释放；新增隔离只覆盖责任上界增加值，且明确不低于零。
    let liabilities = lot_totals
        .liabilities
        .checked_add(delivery_liabilities)
        .ok_or(FundingError::Invalid)?
        .saturating_sub(account.isolated)
        .max(0);
    for blocker in consignment.blockers {
        blockers.push(BlockerClass::Structural, blocker);
    }
    for blocker in consignment.attribution_blockers {
        blockers.push(BlockerClass::Attribution, blocker);
    }
    // 预留 = 在途收款 lot 的付款 COD 面额 + 已断链寄售成交的付款面额。拍卖 COD 的部分只从类型化
    // 条目求和：追加额度按同一份条目登记预留，写了预留行的面额必然已计入容量（不变量 2、6）。
    let mut collection_reserve = 0i64;
    for item in &lot_totals.reserve_lots {
        collection_reserve =
            collection_reserve.checked_add(item.face_amount).ok_or(FundingError::Invalid)?;
    }
    for item in &consignment.reserve_items {
        collection_reserve =
            collection_reserve.checked_add(number(item, "amount")?).ok_or(FundingError::Invalid)?;
    }
    lot_totals.reserve_items.extend(consignment.reserve_items);
    let mut notices = lot_totals.notices;
    notices.extend(consignment.notices);
    notices.extend(delivery_notices);
    notices.sort();
    notices.dedup();
    let (blockers, blocks) = blockers.finish();
    let record_only_eligible = rows(&all_accounts)?.is_empty();
    let facts = json!({
        "lots": lots,
        "deliveries": deliveries,
        "recovery_actions": recovery_actions,
        "economics": economics,
        "pools": pools,
        "accounts": all_accounts,
        "allocations": allocations,
        "record_only_initialization": {
            "eligible": record_only_eligible,
            "reason": if record_only_eligible {
                "no_existing_account"
            } else {
                "existing_account_requires_dedicated_transition"
            }
        },
        "verified_legacy_self_deliveries": repaired,
        "assetless_notification_deliveries": assetless,
        "assetless_failed_deliveries": assetless_failed,
        "verified_unwritten_recalls": unwritten_recalls,
        "verified_equipment_losses": losses,
        "collection_reserve_items": lot_totals.reserve_items,
        "legacy_unfunded_lots": lot_totals.legacy_unfunded,
        "legacy_inbox_liabilities": lot_totals.inbox_liabilities,
        "consignment": consignment.facts
    });
    let digest = Sha256::digest(
        serde_json::to_vec(&json!({"version":1,"uid":uid,"facts":facts})).map_err(invalid)?,
    )
    .into();
    let add_funds_base = account
        .allocated
        .checked_add(liabilities)
        .and_then(|value| value.checked_add(collection_reserve))
        .ok_or(FundingError::Invalid)?;
    Ok(FundingPreview {
        expected_uid: uid.to_owned(),
        account_version: account.version,
        account_status: account.status,
        allocated_local: account.allocated,
        isolated_liabilities: liabilities,
        unfunded_compensation: compensation,
        blockers,
        blocks,
        collection_reserve,
        collection_reserve_lots: lot_totals.reserve_lots,
        notices,
        cash_floor: FundingCashFloor { reverify: account.allocated, add_funds_base },
        facts,
        digest,
    })
}

fn number(value: &Value, key: &str) -> Result<i64, FundingError> {
    value[key].as_i64().filter(|n| *n >= 0).ok_or(FundingError::Invalid)
}
