//! Bot 资金账户：数据库只读预览、record_only 开户与 strict_cash 现金对账。
//! 写入前先按原命令重放；真实身份/现金只在显式执行时经同一 opaque guard 取得，30 秒共享预算。

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use auction_application::core::lower_hex;
use auction_application::settlement::{
    FundingCashGateProvider, FundingCommitOutcome, FundingPreview, FundingReconciliationCommand,
    FundingReconciliationReader, FundingReconciliationService, FundingRecordOnlyCommand,
    FundingRecordOnlyStore,
};
use auction_config::AppConfig;
use auction_storage::DatabaseStore;
use serde_json::json;
use uuid::Uuid;

use crate::app::print_json;
use crate::cli::{FundsCommand, FundsWriteArgs};
use crate::config_dir::ConfigDir;
use crate::support::text;

mod evidence;

const BUDGET: Duration = Duration::from_secs(30);

pub(crate) async fn run(config_dir: &ConfigDir, command: FundsCommand) -> anyhow::Result<()> {
    super::with_worker_store(
        config_dir,
        auction_storage::DatabaseConnectionPurpose::CliOperations,
        async |config, store| match command {
            FundsCommand::Preview { uid } => preview(store, uid).await,
            FundsCommand::OpenRecordOnly { write } => open_record_only(config, store, write).await,
            FundsCommand::Reconcile {
                write,
                proprietary_credits,
                compensation_credits,
                dedicated_account,
            } => {
                let command = FundingReconciliationCommand {
                    command_id: text::command_id(write.command_id, "--command-id")?,
                    actor: text::actor(&write.actor)?.to_owned(),
                    operator_identity: Some(super::operator_identity::capture()?),
                    expected_uid: write.uid,
                    expected_version: write.expected_version,
                    preview_digest: text::sha256_hex(&write.preview_digest)?,
                    proprietary_credits,
                    compensation_credits,
                    confirm: write.confirm,
                    dedicated_account_no_external_liabilities: dedicated_account,
                };
                reconcile(config, store, command).await
            }
        },
    )
    .await
}

async fn preview(store: &DatabaseStore, uid: String) -> anyhow::Result<()> {
    let preview = store.preview_funding(uid.clone()).await.context("读取资金预览失败")?;
    let digest = lower_hex(&preview.digest);
    let record_only = FundingRecordOnlyCommand {
        command_id: Uuid::nil(),
        actor: String::new(),
        operator_identity: None,
        expected_uid: uid.clone(),
        expected_version: preview.account_version,
        preview_digest: preview.digest,
        confirm: String::new(),
    };
    print_json(&json!({
        "preview": preview_projection(&preview)?,
        "preview_digest": digest,
        "record_only_eligible": record_only_eligible(&preview),
        "confirm_templates": {
            "open_record_only": record_only.confirmation(),
            "reconcile": format!(
                "RECONCILE BOT FUNDS {uid} {} <PROPRIETARY> <COMPENSATION> {digest}",
                preview.account_version
            ),
        },
        "note": "只读预览：未核验远端身份或余额，不代表任何可用额度",
    }))
}

/// 追加额度所需现金的算法说明，随 `cash_floor` 一起输出。
const CASH_FLOOR_NOTE: &str = "追加额度所需观察现金 = add_funds_base + P + C；add_funds_base 已含全部已外发未入账拍卖 COD 的面额（含买家尚未付款的），这些付款在提交时逐笔登记预留，见 collection_reserve_lots";

/// 预览的输出形状：三种对账意图各自会被拒绝的原因并列在 `blocks` 下，与最终写入拒绝的原因一致。
///
/// `open` 即 `blockers` 全集，另两项原样取自预览端口。在途收款（已外发未入账的拍卖 COD）只在 `open`
/// 里：追加额度不被它挡住，而是按 `collection_reserve_lots` 逐笔预留面额并登记，COD 实收的寄出边界
/// 只对登记过的付款放行。
fn preview_projection(preview: &FundingPreview) -> serde_json::Result<serde_json::Value> {
    let mut projection = serde_json::to_value(preview)?;
    if let Some(object) = projection.as_object_mut() {
        // 摘要只以规范十六进制输出一次，避免字节数组与 preview_digest 并存造成误抄。
        object.remove("digest");
        object.insert(
            "blocks".to_owned(),
            json!({
                "open": preview.blockers,
                "add_funds": preview.blocks.add_funds,
                "reverify": preview.blocks.reverify,
            }),
        );
        if let Some(floor) = object.get_mut("cash_floor").and_then(serde_json::Value::as_object_mut)
        {
            floor.insert("note".to_owned(), json!(CASH_FLOOR_NOTE));
        }
    }
    Ok(projection)
}

/// 开户资格由数据库 owner 投影；已有账户不能经本命令切换为 record_only。
fn record_only_eligible(preview: &FundingPreview) -> bool {
    preview.facts["record_only_initialization"]["eligible"].as_bool() == Some(true)
}

async fn open_record_only(
    config: &AppConfig,
    store: &Arc<DatabaseStore>,
    write: FundsWriteArgs,
) -> anyhow::Result<()> {
    let command = FundingRecordOnlyCommand {
        command_id: text::command_id(write.command_id, "--command-id")?,
        actor: text::actor(&write.actor)?.to_owned(),
        operator_identity: Some(super::operator_identity::capture()?),
        expected_uid: write.uid,
        expected_version: write.expected_version,
        preview_digest: text::sha256_hex(&write.preview_digest)?,
        confirm: write.confirm,
    };
    command.validate().map_err(|_| {
        anyhow::anyhow!("参数或确认短语无效；须逐字使用 funds preview 输出的 open_record_only 模板")
    })?;
    // 先恢复原命令，已提交的开户不应因当前预览变化而被拒绝。
    if let Some(result) = store.replay_record_only(command.clone()).await? {
        return print_json(&json!({ "outcome": "replayed", "result": result }));
    }
    let preview = store.preview_funding(command.expected_uid.clone()).await?;
    if !record_only_eligible(&preview) {
        anyhow::bail!("已存在资金账户，record_only 开户被拒绝");
    }
    if preview.account_version != command.expected_version
        || preview.digest != command.preview_digest
    {
        anyhow::bail!("账户版本或责任摘要已变化；请重新 preview（未知命令须保留原参数）");
    }
    let deadline = Instant::now() + BUDGET;
    let mut commit_started = false;
    let outcome = tokio::time::timeout(BUDGET, async {
        let request = command.evidence_request(deadline)?;
        let reader = evidence::build(config, Arc::clone(store)).await?;
        let mut prepared = reader
            .prepare_internal_evidence(request)
            .await
            .map_err(|error| anyhow::anyhow!("真实身份或干净草稿证据未通过：{error}"))?;
        prepared.check_current().await.context("证据 owner 已失效或超时")?;
        let guard = prepared.begin_commit()?;
        commit_started = true;
        match store.initialize_record_only(&command, guard.snapshot()).await {
            Ok(FundingCommitOutcome::Committed(result)) => {
                guard.confirm_committed();
                Ok(Ok(result))
            }
            Ok(FundingCommitOutcome::RolledBack(error)) => {
                guard.confirm_rolled_back();
                Ok(Err(error))
            }
            Err(error) => Err(anyhow::Error::from(error)),
        }
    })
    .await;
    match outcome {
        Ok(Ok(Ok(result))) => print_json(&json!({ "outcome": "committed", "result": result })),
        Ok(Ok(Err(error))) => {
            print_json(&json!({ "outcome": "rolled_back", "error": error.to_string() }))?;
            anyhow::bail!("record_only 开户已确定回滚：{error}")
        }
        Ok(Err(error)) => unknown(commit_started, &error.to_string()),
        Err(_) => unknown(commit_started, "30 秒预算已耗尽"),
    }
}

async fn reconcile(
    config: &AppConfig,
    store: &Arc<DatabaseStore>,
    command: FundingReconciliationCommand,
) -> anyhow::Result<()> {
    command.validate().map_err(|_| {
        anyhow::anyhow!(
            "参数或确认短语无效；须声明 --dedicated-account，并按 funds preview 的 reconcile 模板填入额度"
        )
    })?;
    if let Some(result) = store.replay_funding(command.clone()).await? {
        print_json(&json!({ "outcome": "replayed", "result": result }))?;
        return ready(&result.account_status);
    }
    store.funding_cash_gate().context("完整现金发送门尚未接线，不能执行对账")?;
    // 证据装配与提交共用同一截止时刻，外层超时只兜底。
    let deadline = Instant::now() + BUDGET;
    let result = tokio::time::timeout(BUDGET, async {
        let reader = evidence::build(config, Arc::clone(store)).await?;
        let service =
            FundingReconciliationService::new(store.clone(), store.clone(), reader, store.clone());
        service.apply(command, deadline).await.map_err(anyhow::Error::from)
    })
    .await
    .context("资金对账超出 30 秒预算；如已开始提交，必须按原 command-id 与参数重新执行核对")??;
    print_json(&json!({ "outcome": "committed", "result": result }))?;
    ready(&result.account_status)
}

fn ready(status: &str) -> anyhow::Result<()> {
    if status == "ready" {
        Ok(())
    } else {
        anyhow::bail!("资金账户状态为 {status}：存在账实缺口，新增支出已冻结")
    }
}

fn unknown(commit_started: bool, reason: &str) -> anyhow::Result<()> {
    let outcome = if commit_started { "outcome_unknown" } else { "evidence_unavailable" };
    print_json(&json!({ "outcome": outcome, "error": reason }))?;
    anyhow::bail!("开户未确认完成（{outcome}）；保留原 command-id 与全部参数重新执行以核对")
}

#[cfg(test)]
mod tests {
    use auction_application::settlement::{
        FundingBlocks, FundingCashFloor, FundingCollectionReserveItem, FundingPreview,
    };
    use serde_json::json;
    use uuid::Uuid;

    use super::preview_projection;

    /// 预览输出并列三种意图的拒绝原因、预留、提示与现金下限说明，且不带原始摘要字节。
    #[test]
    fn preview_projection_lists_blocks_per_intent_with_cash_floor_note() {
        let preview = FundingPreview {
            expected_uid: "7001".to_owned(),
            account_version: 3,
            account_status: "frozen".to_owned(),
            allocated_local: 104,
            isolated_liabilities: 0,
            unfunded_compensation: 4,
            blockers: vec!["a".to_owned(), "b".to_owned()],
            blocks: FundingBlocks { add_funds: vec!["a".to_owned()], reverify: Vec::new() },
            collection_reserve: 86,
            collection_reserve_lots: vec![FundingCollectionReserveItem {
                lot_id: Uuid::from_u128(1),
                payment_obligation_id: Uuid::from_u128(2),
                delivery_id: Uuid::from_u128(3),
                face_amount: 86,
            }],
            notices: vec!["n".to_owned()],
            cash_floor: FundingCashFloor { reverify: 104, add_funds_base: 190 },
            facts: json!({}),
            digest: [7; 32],
        };
        let projection = preview_projection(&preview).expect("预览可序列化");
        assert_eq!(
            projection["blocks"],
            json!({"open": ["a", "b"], "add_funds": ["a"], "reverify": []}),
            "open 取全集，另两项取端口值"
        );
        assert_eq!(projection["blockers"], json!(["a", "b"]));
        assert_eq!(projection["collection_reserve"], json!(86));
        assert_eq!(projection["notices"], json!(["n"]));
        assert_eq!(projection["cash_floor"]["reverify"], json!(104));
        assert_eq!(projection["cash_floor"]["add_funds_base"], json!(190));
        assert_eq!(
            projection["collection_reserve_lots"],
            json!([{
                "lot_id": Uuid::from_u128(1),
                "payment_obligation_id": Uuid::from_u128(2),
                "delivery_id": Uuid::from_u128(3),
                "face_amount": 86,
            }]),
            "追加额度将登记预留的在途拍卖 COD"
        );
        let note = projection["cash_floor"]["note"].as_str().expect("现金下限说明");
        assert!(note.contains("add_funds_base + P + C") && note.contains("逐笔登记预留"), "{note}");
        assert!(!note.contains("仍被拒绝"), "{note}");
        assert!(projection.get("digest").is_none());
    }
}
