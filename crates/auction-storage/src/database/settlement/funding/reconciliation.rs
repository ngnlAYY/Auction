//! 显式对账提交；完整责任快照CAS、真实现金与用途授权同Serializable事务。
//!
//! 对账按命令意图分三种模式，各自只需证明自己会改动的东西：首次开户与追加额度写 opening 来源，
//! 须证明新额度不来自别人的钱；零额复核（含解冻）不发行、不划拨，只把状态写回 `ready`，前提与
//! 现金门相同（观察现金不低于未支出占用，且没有结果未知的占用）。`ready` 之后每一笔支出仍要
//! 单独过现金门，入账侧与现金门对 `ready` 的要求不因本模块放松。
//!
//! 有效阻断集合由预览按意图给出（`blockers` 全集、`blocks.add_funds`、`blocks.reverify`）。在途
//! 收款不挡追加额度：已外发未入账的拍卖 COD 逐笔按面额从观察现金里预留，并与新的 opening 来源同
//! 事务写成只追加的收款预留事实。COD 实收的寄出边界
//! （`CodReceiptBlocker::SendBeforeFundingBoundary`）只对有这条事实的付款放行，没有被预览点名的付款
//! 仍以最近一次 opening 来源为边界拒绝入账（失败关闭）。

use auction_application::settlement::{
    FundingCashGate, FundingCollectionReserveItem, FundingCommitOutcome, FundingError,
    FundingFuture, FundingMutation, FundingPreview, FundingReconciliationCommand,
    FundingReconciliationResult, FundingReconciliationWriter, InternalEvidencePurpose,
    SettlementInternalEvidenceSnapshot,
};
use auction_domain::{SettlementAmount, World, funding_reconciliation_capacity};
use sha2::{Digest, Sha256};
use sqlx::Postgres;

use crate::database::TrackedTransaction as Transaction;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::settlement::funding::account::{LockedFundingAccount, lock_funding_account};
use crate::database::settlement::funding::commit::commit_outcome;
use crate::database::settlement::funding::consignment::blockers::ensure_opening_allowed;
use crate::database::settlement::funding::ledger::{allocation, find_command, issue, source};
use crate::database::settlement::funding::{
    evidence_error, invalid, lock_funding_liabilities, lock_funding_worlds, storage,
};

fn command_digest(command: &FundingReconciliationCommand) -> Result<[u8; 32], FundingError> {
    Ok(Sha256::digest(serde_json::to_vec(command).map_err(invalid)?).into())
}

pub(super) async fn replay_command(
    tx: &mut Transaction<'_, Postgres>,
    command: &FundingReconciliationCommand,
) -> Result<Option<FundingReconciliationResult>, FundingError> {
    let Some(row) = find_command(tx, command.command_id).await? else { return Ok(None) };
    if row.uid != command.expected_uid
        || row.action != "reconcile"
        || row.request_digest != command_digest(command)?
    {
        return Err(FundingError::Conflict);
    }
    serde_json::from_value(row.result).map(Some).map_err(invalid)
}

/// 对账意图；由命令与账户是否存在决定，不看系统算出的隔离增量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 账户不存在：建立账户与 opening 边界，须通过预览的全部阻断。
    Open,
    /// 已有账户且自有或补偿额度大于 0：写 opening 来源。
    AddFunds,
    /// 已有账户且两项额度都为 0：复核或解冻。
    Reverify,
}

impl Mode {
    fn of(account_exists: bool, command: &FundingReconciliationCommand) -> Self {
        if !account_exists {
            Self::Open
        } else if command.proprietary_credits == 0 && command.compensation_credits == 0 {
            Self::Reverify
        } else {
            Self::AddFunds
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::AddFunds => "add_funds",
            Self::Reverify => "reverify",
        }
    }
}

/// 通过阻断与容量判断之后的写入计划。
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    mode: Mode,
    /// 本次写入隔离用途的金额；零额复核不能安全写入时为 0。
    isolation: i64,
    /// 写入 opening 来源的合计（隔离、自有、补偿）。
    amount: i64,
    /// 预览算出但本次没有写入的隔离增量；下一次写来源的对账会重新计算并写入。
    deferred_isolation: i64,
    /// 预览列出、但对本次意图不构成阻断的项，留在审计里备查。
    suppressed_blockers: Vec<String>,
}

/// 按意图取有效阻断集合并做容量判断；不读写数据库。
///
/// 保护的不变量（2、6、9）：
/// - 写来源的两种模式要求各自的有效阻断全空（追加额度的集合不含在途收款与开户类），并让
///   观察现金 >= 未支出占用 + 隔离增量 + 自有 + 补偿 + 预留；预留是在途拍卖 COD 的面额加已断链
///   寄售成交的付款面额，这些可能已付的现金不会被当成新额度。
/// - 在途拍卖 COD 的预留条目合计不得超过预留；只有追加额度会在这些条目之上写来源，其余模式
///   带着条目写来源一律拒绝（按现有阻断规则不会出现，出现即失败关闭）。
/// - 零额复核只在预览阻断全空、且容量足够时才写入隔离增量（与修复前能提交的零额对账写入相同）；
///   否则退回纯状态复核，不写来源、不动任何分配，未写的增量记入审计。
/// - 结构类阻断（未知占用、账户结构冲突）对任何模式都失败关闭。
fn plan(
    command: &FundingReconciliationCommand,
    preview: &FundingPreview,
    account_exists: bool,
    observed_credits: i64,
) -> Result<Plan, FundingError> {
    let mode = Mode::of(account_exists, command);
    let effective = match mode {
        Mode::Open => &preview.blockers,
        Mode::AddFunds => &preview.blocks.add_funds,
        Mode::Reverify => &preview.blocks.reverify,
    };
    if !effective.is_empty() {
        return Err(FundingError::Unproven);
    }
    if command.compensation_credits > preview.unfunded_compensation {
        return Err(FundingError::Invalid);
    }
    let reserved_faces = preview
        .collection_reserve_lots
        .iter()
        .try_fold(0i64, |sum, item| sum.checked_add(item.face_amount))
        .ok_or(FundingError::Invalid)?;
    if reserved_faces > preview.collection_reserve {
        return Err(FundingError::Invalid);
    }
    let fits = funding_reconciliation_capacity(
        SettlementAmount::new(observed_credits).map_err(invalid)?,
        SettlementAmount::new(preview.allocated_local).map_err(invalid)?,
        SettlementAmount::new(preview.isolated_liabilities).map_err(invalid)?,
        SettlementAmount::new(command.proprietary_credits).map_err(invalid)?,
        SettlementAmount::new(command.compensation_credits).map_err(invalid)?,
        SettlementAmount::new(preview.collection_reserve).map_err(invalid)?,
    )
    .is_ok();
    let write = match mode {
        Mode::Open | Mode::AddFunds if !fits => return Err(FundingError::Unavailable),
        Mode::Open | Mode::AddFunds => true,
        Mode::Reverify => fits && preview.blockers.is_empty() && preview.isolated_liabilities > 0,
    };
    if write && mode != Mode::AddFunds && !preview.collection_reserve_lots.is_empty() {
        return Err(FundingError::Unproven);
    }
    let isolation = if write { preview.isolated_liabilities } else { 0 };
    let amount = isolation
        .checked_add(command.proprietary_credits)
        .and_then(|value| value.checked_add(command.compensation_credits))
        .ok_or(FundingError::Invalid)?;
    Ok(Plan {
        mode,
        isolation,
        amount,
        deferred_isolation: preview.isolated_liabilities - isolation,
        suppressed_blockers: preview
            .blockers
            .iter()
            .filter(|blocker| !effective.contains(blocker))
            .cloned()
            .collect(),
    })
}

impl FundingReconciliationWriter for crate::DatabaseStore {
    fn reconcile_funding<'a>(
        &'a self,
        command: &'a FundingReconciliationCommand,
        evidence: &'a SettlementInternalEvidenceSnapshot,
        _gate: FundingCashGate,
    ) -> FundingFuture<'a, FundingCommitOutcome> {
        Box::pin(self.pool().observe_transaction(
            auction_observability::DatabaseTransactionOwner::Funding,
            async move {
                command.validate()?;
                commit_outcome(self.pool(), command, evidence, |tx, command, evidence| {
                    Box::pin(apply(tx, command, evidence))
                })
                .await
            },
        ))
    }
}

async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    command: &FundingReconciliationCommand,
    evidence: &SettlementInternalEvidenceSnapshot,
) -> Result<FundingReconciliationResult, FundingError> {
    if let Some(result) = replay_command(tx, command).await? {
        return Ok(result);
    }
    let expected = u64::try_from(command.expected_version).map_err(invalid)?;
    if evidence.operation_id != command.command_id
        || evidence.identity.authenticated_uid != command.expected_uid
        || evidence.identity.world != World::Main
        || !matches!(
            &evidence.purpose,
            InternalEvidencePurpose::FundingReconciliation { command_id, expected_account_version }
                if *command_id == command.command_id && *expected_account_version == expected
        )
    {
        return Err(FundingError::Unproven);
    }
    let cash = evidence.main_cash.as_ref().ok_or(FundingError::Unproven)?;
    if cash.binding.authenticated_uid != command.expected_uid || cash.credits < 0 {
        return Err(FundingError::Unproven);
    }
    crate::lock_mail_runtime_generation(tx, &evidence.identity.runtime)
        .await
        .map_err(evidence_error)?;
    // 完整对账是低频全局操作，按统一顺序锁完整财务责任集合而不是抽样。
    lock_funding_worlds(tx).await?;
    let account = lock_funding_account(tx, &command.expected_uid).await?;
    if account.as_ref().is_some_and(LockedFundingAccount::records_only) {
        return Err(FundingError::Conflict);
    }
    // scope锁覆盖反向开户：已有record_only时旧strict入口也不能新建另一UID形成混用。
    let record_only_exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(
               SELECT 1
               FROM public.settlement_funding_accounts
               WHERE accounting_mode='record_only'
           )"#,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    if record_only_exists {
        return Err(FundingError::Conflict);
    }
    // 寄售的现金退件可能已 Take、资金尚未回补时，本 UID 的任何现金 opening（含零额建界、调整与结转）
    // 一律拒绝；在 UID 账户锁内重验，已通过的旧预览不能绕过（不变量 2、6）。
    ensure_opening_allowed(tx, &command.expected_uid).await?;
    if account.as_ref().map_or(0, LockedFundingAccount::version) != command.expected_version {
        return Err(FundingError::Conflict);
    }
    lock_funding_liabilities(tx, evidence).await?;
    let preview = super::preview::snapshot(tx, &command.expected_uid).await?;
    if preview.digest != command.preview_digest
        || preview.account_version != command.expected_version
    {
        return Err(FundingError::Conflict);
    }
    crate::validate_mail_evidence_time(tx, evidence).await.map_err(evidence_error)?;
    if cash.credits < preview.allocated_local {
        return freeze_on_shortfall(tx, command, evidence, cash.credits, preview.allocated_local)
            .await;
    }
    let plan = plan(command, &preview, account.is_some(), cash.credits)?;
    if account.is_none() {
        sqlx::query("INSERT INTO public.settlement_funding_accounts(uid) VALUES($1)")
            .bind(&command.expected_uid)
            .execute(&mut **tx)
            .await
            .map_err(storage)?;
    }
    let amount = plan.amount;
    // 首次零额度也建立明确边界；已有账户的纯复核不伪造一次opening调整：不写来源就不会打断在途
    // 寄售成交的边界链，买家已付未入账的钱也不被任何用途吸收，原实收路径照常为它发行来源。
    let source_id = if amount > 0 || plan.mode == Mode::Open {
        Some(
            source(
                tx,
                &command.expected_uid,
                "reconciliation",
                command.command_id,
                amount,
                &evidence.digest,
            )
            .await?,
        )
    } else {
        None
    };
    let mutation = FundingMutation {
        command_id: command.command_id,
        request_digest: command_digest(command)?,
    };
    if let Some(source_id) = source_id {
        for (purpose, amount) in [
            ("quarantine", plan.isolation),
            ("proprietary", command.proprietary_credits),
            ("compensation", command.compensation_credits),
        ] {
            let target = allocation(tx, &command.expected_uid, purpose, None, None).await?;
            issue(tx, &command.expected_uid, &mutation, source_id, target, amount).await?;
        }
    }
    let reserved: &[FundingCollectionReserveItem] = match (plan.mode, source_id) {
        (Mode::AddFunds, Some(source_id)) => {
            let items = &preview.collection_reserve_lots;
            record_collection_reserves(tx, &command.expected_uid, source_id, items).await?;
            items
        }
        _ => &[],
    };
    crate::validate_mail_evidence_time(tx, evidence).await.map_err(evidence_error)?;
    let version: i64 = sqlx::query_scalar(
        r#"UPDATE public.settlement_funding_accounts
           SET status='ready',
               state_version=state_version+1,
               updated_at=clock_timestamp()
           WHERE uid=$1
             AND state_version=$2
           RETURNING state_version"#,
    )
    .bind(&command.expected_uid)
    .bind(command.expected_version)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    let result = FundingReconciliationResult {
        command_id: command.command_id,
        uid: command.expected_uid.clone(),
        account_version: version,
        source_id,
        account_status: "ready".to_owned(),
        allocated_credits: amount,
    };
    let authorization = serde_json::json!({
        "command": command,
        "mode": plan.mode.as_str(),
        "collection_reserve": preview.collection_reserve,
        "collection_reserve_items": reserved,
        "deferred_isolation": plan.deferred_isolation,
        "suppressed_blockers": plan.suppressed_blockers,
        "evidence": {
            "credential_id": evidence.identity.credential_id,
            "credential_version": evidence.identity.credential_version,
            "runtime_generation": evidence.identity.runtime.generation,
            "uid": evidence.identity.authenticated_uid,
            "player_name": evidence.identity.player_name,
            "protocol": evidence.identity.protocol_version,
            "observed_from": evidence.observed_from,
            "expires_at": evidence.expires_at,
            "digest": evidence.digest,
            "cash_credits": cash.credits,
            "cash_observed_at": cash.observed_at,
            "cash_digest": cash.digest,
            "isolated_liabilities": preview.isolated_liabilities,
            "allocated_local": preview.allocated_local
        }
    });
    record_result(tx, command, &result, authorization).await?;
    append_audit(
        tx,
        command,
        "auction.funding.reconciled",
        serde_json::json!({
            "command_id": command.command_id,
            "opened": account.is_none(),
            "mode": plan.mode.as_str(),
            "source_id": source_id,
            "account_version": version,
            "account_status": "ready",
            "allocated_credits": amount,
            "isolated_liabilities": preview.isolated_liabilities,
            "deferred_isolation": plan.deferred_isolation,
            "collection_reserve": preview.collection_reserve,
            "collection_reserve_items": reserved,
            "suppressed_blockers": plan.suppressed_blockers,
            "proprietary_credits": command.proprietary_credits,
            "compensation_credits": command.compensation_credits,
            "evidence_digest": evidence.digest,
        }),
    )
    .await?;
    Ok(result)
}

/// 把追加额度为在途拍卖 COD 预留的面额逐笔写成只追加事实，与新来源同事务（不变量 3、8）。
///
/// 保护的不变量（2、6）：COD 实收的寄出边界只对有这条事实的 (来源, 付款, 派发, 寄出时刻, 面额)
/// 放行。寄出时刻由服务端从已锁定的投递行复制（`lock_funding_liabilities` 持有义务、投递与履约的
/// 行锁直到提交），不经预览 JSON 往返；插入守卫再核对来源、义务、当前派发、面额与未入账。定位
/// 不到恰好一行时整笔回滚，不写出“有来源、缺预留”的半截状态。
async fn record_collection_reserves(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    source_id: uuid::Uuid,
    items: &[FundingCollectionReserveItem],
) -> Result<(), FundingError> {
    for item in items {
        let inserted = sqlx::query(
            r#"INSERT INTO public.settlement_funding_collection_reserves
                   (source_id, uid, payment_obligation_id, delivery_id, sending_at, face_amount)
               SELECT $1, $2, payment.id, delivery.id, delivery.sending_at, $5
               FROM public.settlement_obligations AS payment
               JOIN public.settlement_obligation_fulfillments AS fulfillment
                 ON fulfillment.obligation_id = payment.id
               JOIN public.deliveries AS delivery ON delivery.id = fulfillment.delivery_id
               WHERE payment.id = $3
                 AND delivery.id = $4
                 AND delivery.sending_at IS NOT NULL"#,
        )
        .bind(source_id)
        .bind(uid)
        .bind(item.payment_obligation_id)
        .bind(item.delivery_id)
        .bind(item.face_amount)
        .execute(&mut **tx)
        .await
        .map_err(storage)?
        .rows_affected();
        if inserted != 1 {
            return Err(FundingError::Unproven);
        }
    }
    Ok(())
}

/// 观察现金低于未支出占用：提交冻结并留下命令与审计（不变量 3、6、8），在任何阻断判断之前。
async fn freeze_on_shortfall(
    tx: &mut Transaction<'_, Postgres>,
    command: &FundingReconciliationCommand,
    evidence: &SettlementInternalEvidenceSnapshot,
    observed_credits: i64,
    allocated_local: i64,
) -> Result<FundingReconciliationResult, FundingError> {
    let version: i64 = sqlx::query_scalar(
        r#"UPDATE public.settlement_funding_accounts
           SET status='frozen',
               state_version=state_version+1,
               updated_at=clock_timestamp()
           WHERE uid=$1
           RETURNING state_version"#,
    )
    .bind(&command.expected_uid)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    let result = FundingReconciliationResult {
        command_id: command.command_id,
        uid: command.expected_uid.clone(),
        account_version: version,
        source_id: None,
        account_status: "frozen".to_owned(),
        allocated_credits: 0,
    };
    let authorization = serde_json::json!({
        "command": command,
        "reason": "cash_shortfall",
        "observed_credits": observed_credits,
        "allocated_local": allocated_local,
        "evidence_digest": evidence.digest
    });
    record_result(tx, command, &result, authorization).await?;
    append_audit(
        tx,
        command,
        "auction.funding.reconciliation_frozen",
        serde_json::json!({
            "command_id": command.command_id,
            "account_version": version,
            "account_status": "frozen",
            "reason": "cash_shortfall",
            "observed_credits": observed_credits,
            "allocated_local": allocated_local,
            "evidence_digest": evidence.digest,
        }),
    )
    .await?;
    Ok(result)
}

async fn record_result(
    tx: &mut Transaction<'_, Postgres>,
    command: &FundingReconciliationCommand,
    result: &FundingReconciliationResult,
    authorization: serde_json::Value,
) -> Result<(), FundingError> {
    let authorization = auction_application::core::cli_audit_metadata(
        command.operator_identity.as_ref(),
        authorization,
    );
    // 历史 schema 保留 authorization 列名，引用时必须明确加引号。
    sqlx::query(
        r#"INSERT INTO public.settlement_funding_commands
               (command_id, uid, action, target_id, request_digest, result, "authorization")
           VALUES ($1, $2, 'reconcile', $1, $3, $4, $5)"#,
    )
    .bind(command.command_id)
    .bind(&command.expected_uid)
    .bind(command_digest(command)?.as_slice())
    .bind(serde_json::to_value(result).map_err(invalid)?)
    .bind(authorization)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(())
}

/// 与资金对账命令同事务追加不可变审计记录（不变量 3、8），写入失败时经审计健康计入故障并整笔回滚。
async fn append_audit(
    tx: &mut Transaction<'_, Postgres>,
    command: &FundingReconciliationCommand,
    action: &str,
    metadata: serde_json::Value,
) -> Result<(), FundingError> {
    let metadata =
        auction_application::core::cli_audit_metadata(command.operator_identity.as_ref(), metadata);
    insert_audit(
        tx,
        AuditRow {
            id: command.command_id,
            occurred_at: AuditTime::Clock,
            actor_type: "admin",
            actor_id: &command.actor,
            action,
            entity_type: "funding_account",
            entity_id: &command.expected_uid,
            result: "success",
            request_id: None,
            source: if command.operator_identity.is_some() { "cli" } else { "admin" },
            metadata,
        },
    )
    .await
    .map_err(storage)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use auction_application::settlement::{
        FundingBlocks, FundingCashFloor, FundingCollectionReserveItem, FundingError,
        FundingPreview, FundingReconciliationCommand,
    };
    use uuid::Uuid;

    use super::{Mode, plan};

    const ALLOCATED: i64 = 100;
    const ISOLATED: i64 = 20;
    const RESERVE: i64 = 86;
    const COLLECTION: &str = "lot:\"l1\":payment_collection_unclosed";
    const PROOF: &str = "delivery:\"d1\":outcome_unknown";
    const STRUCTURAL: &str = "funding_outcome_unknown";
    const OPENING: &str = "lot:\"l2\":legacy_seller_unsettled";

    fn command(proprietary: i64, compensation: i64) -> FundingReconciliationCommand {
        FundingReconciliationCommand {
            command_id: Uuid::nil(),
            actor: "tester".to_owned(),
            operator_identity: None,
            expected_uid: "7001".to_owned(),
            expected_version: 1,
            preview_digest: [0; 32],
            proprietary_credits: proprietary,
            compensation_credits: compensation,
            confirm: String::new(),
            dedicated_account_no_external_liabilities: true,
        }
    }

    /// 预览：`open` 是全集，另两个集合按类别表给出；预留只在存在在途收款时非零。在途拍卖 COD 的
    /// 类型化条目由各用例用 `in_flight_lot` 另行填入。
    fn preview(
        open: &[&str],
        add_funds: &[&str],
        reverify: &[&str],
        reserve: i64,
    ) -> FundingPreview {
        let owned = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect();
        FundingPreview {
            expected_uid: "7001".to_owned(),
            account_version: 1,
            account_status: "frozen".to_owned(),
            allocated_local: ALLOCATED,
            isolated_liabilities: ISOLATED,
            unfunded_compensation: 4,
            blockers: owned(open),
            blocks: FundingBlocks { add_funds: owned(add_funds), reverify: owned(reverify) },
            collection_reserve: reserve,
            collection_reserve_lots: Vec::new(),
            notices: Vec::new(),
            cash_floor: FundingCashFloor::default(),
            facts: serde_json::Value::Null,
            digest: [0; 32],
        }
    }

    fn in_flight_lot(face_amount: i64) -> FundingCollectionReserveItem {
        FundingCollectionReserveItem {
            lot_id: Uuid::from_u128(1),
            payment_obligation_id: Uuid::from_u128(2),
            delivery_id: Uuid::from_u128(3),
            face_amount,
        }
    }

    #[test]
    fn mode_follows_the_command_intent_not_the_isolation_delta() {
        assert_eq!(Mode::of(false, &command(0, 0)), Mode::Open);
        assert_eq!(Mode::of(false, &command(5, 0)), Mode::Open);
        assert_eq!(Mode::of(true, &command(0, 0)), Mode::Reverify);
        assert_eq!(Mode::of(true, &command(1, 0)), Mode::AddFunds);
        assert_eq!(Mode::of(true, &command(0, 1)), Mode::AddFunds);
    }

    /// 零额复核只被结构类挡住；在途收款与证明类被压下后退回纯状态复核，不写来源，未写的隔离
    /// 增量如数记下。
    #[test]
    fn reverify_ignores_non_structural_blockers_and_never_writes_under_them() {
        let blocked = preview(&[COLLECTION, PROOF], &[COLLECTION, PROOF], &[], RESERVE);
        let plan_ =
            plan(&command(0, 0), &blocked, true, ALLOCATED).expect("现金覆盖未支出占用即可");
        assert_eq!((plan_.mode, plan_.isolation, plan_.amount), (Mode::Reverify, 0, 0));
        assert_eq!(plan_.deferred_isolation, ISOLATED);
        assert_eq!(plan_.suppressed_blockers, [COLLECTION, PROOF]);
        // 现金再多也不在被压下的阻断之下写来源。
        let rich = plan(&command(0, 0), &blocked, true, 1_000_000).expect("纯复核");
        assert_eq!((rich.amount, rich.deferred_isolation), (0, ISOLATED));

        let unknown = preview(&[STRUCTURAL], &[STRUCTURAL], &[STRUCTURAL], 0);
        assert!(
            matches!(plan(&command(0, 0), &unknown, true, 1_000_000), Err(FundingError::Unproven)),
            "未知占用"
        );
    }

    /// 阻断全空的零额对账：容量足够时照旧写入隔离增量；不够（含预留）时退回纯复核而不是失败。
    #[test]
    fn clean_reverify_writes_isolation_only_when_capacity_covers_it() {
        let clean = preview(&[], &[], &[], 0);
        let written = plan(&command(0, 0), &clean, true, ALLOCATED + ISOLATED).expect("足额");
        assert_eq!(
            (written.isolation, written.amount, written.deferred_isolation),
            (ISOLATED, ISOLATED, 0)
        );
        assert_eq!(written.suppressed_blockers, Vec::<String>::new());
        let short = plan(&command(0, 0), &clean, true, ALLOCATED + ISOLATED - 1).expect("纯复核");
        assert_eq!((short.amount, short.deferred_isolation), (0, ISOLATED));
        // 已断链寄售成交的预留来自提示而不是阻断：容量多扣这笔预留。
        let reserved = preview(&[], &[], &[], RESERVE);
        let held = plan(&command(0, 0), &reserved, true, ALLOCATED + ISOLATED + RESERVE - 1)
            .expect("纯复核");
        assert_eq!((held.amount, held.deferred_isolation), (0, ISOLATED));
    }

    /// 追加额度：有效阻断全空时，现金须覆盖 占用 + 隔离 + 自有 + 补偿 + 预留。已外发未入账的拍卖
    /// COD 不在预览的追加额度集合里：它不挡追加，但面额计入预留，容量须覆盖；它与开户类一样被
    /// 压下并记入审计。
    #[test]
    fn add_funds_requires_clear_blockers_and_covers_the_reserve() {
        let reserved = preview(&[], &[], &[], RESERVE);
        let floor = ALLOCATED + ISOLATED + RESERVE;
        let funded = plan(&command(3, 4), &reserved, true, floor + 7).expect("恰好覆盖");
        assert_eq!(
            (funded.mode, funded.isolation, funded.amount),
            (Mode::AddFunds, ISOLATED, ISOLATED + 7)
        );
        assert_eq!((funded.deferred_isolation, funded.suppressed_blockers.len()), (0, 0));
        assert!(
            matches!(
                plan(&command(3, 4), &reserved, true, floor + 6),
                Err(FundingError::Unavailable)
            ),
            "差 1"
        );
        assert!(
            matches!(plan(&command(0, 5), &reserved, true, 1_000_000), Err(FundingError::Invalid)),
            "超过未注资补偿"
        );
        let mut in_flight = preview(&[COLLECTION], &[], &[], RESERVE);
        in_flight.collection_reserve_lots = vec![in_flight_lot(RESERVE)];
        let topped = plan(&command(0, 4), &in_flight, true, floor + 4)
            .expect("在途收款不在 add_funds 里，容量覆盖预留即可");
        assert_eq!((topped.mode, topped.amount), (Mode::AddFunds, ISOLATED + 4));
        assert_eq!(topped.suppressed_blockers, [COLLECTION]);
        assert!(
            matches!(
                plan(&command(0, 4), &in_flight, true, floor + 3),
                Err(FundingError::Unavailable)
            ),
            "容量须覆盖在途收款的预留"
        );
        let proof = preview(&[PROOF], &[PROOF], &[], RESERVE);
        assert!(
            matches!(plan(&command(0, 4), &proof, true, 1_000_000), Err(FundingError::Unproven)),
            "证明类照常阻断"
        );
        let opening = preview(&[OPENING], &[], &[], 0);
        let passed =
            plan(&command(0, 4), &opening, true, ALLOCATED + ISOLATED + 4).expect("不在集合里");
        assert_eq!(passed.suppressed_blockers, [OPENING]);
    }

    /// 预留条目与预留合计、对账模式不一致时失败关闭：条目合计大于预留是无效快照；只有追加额度
    /// 可以在条目之上写来源。
    #[test]
    fn reserve_items_must_fit_the_reserve_and_only_add_funds_writes_over_them() {
        let mut inflated = preview(&[COLLECTION], &[], &[], RESERVE);
        inflated.collection_reserve_lots = vec![in_flight_lot(RESERVE), in_flight_lot(1)];
        assert!(
            matches!(plan(&command(0, 4), &inflated, true, 1_000_000), Err(FundingError::Invalid)),
            "条目合计大于预留"
        );
        // 按阻断规则不会出现的组合：阻断全空却带着预留条目。
        let mut stray = preview(&[], &[], &[], RESERVE);
        stray.collection_reserve_lots = vec![in_flight_lot(RESERVE)];
        assert!(
            matches!(plan(&command(0, 0), &stray, true, 1_000_000), Err(FundingError::Unproven)),
            "零额复核带预留条目写来源"
        );
        assert!(
            matches!(plan(&command(0, 0), &stray, false, 1_000_000), Err(FundingError::Unproven)),
            "首次开户带预留条目写来源"
        );
        // 零额复核不写来源时不受影响。
        let kept = plan(&command(0, 0), &stray, true, ALLOCATED).expect("纯复核");
        assert_eq!((kept.amount, kept.deferred_isolation), (0, ISOLATED));
        assert!(plan(&command(0, 4), &stray, true, 1_000_000).is_ok(), "追加额度");
    }

    /// 首次开户看全集：任何一项都挡；全空时零额度也建立边界（由调用方写来源）。
    #[test]
    fn open_requires_every_blocker_to_be_clear() {
        let in_flight = preview(&[COLLECTION], &[COLLECTION], &[], RESERVE);
        assert!(
            matches!(
                plan(&command(0, 0), &in_flight, false, 1_000_000),
                Err(FundingError::Unproven)
            ),
            "在途收款挡开户"
        );
        let clean = preview(&[], &[], &[], 0);
        let opened = plan(&command(0, 0), &clean, false, ALLOCATED + ISOLATED).expect("开户");
        assert_eq!(
            (opened.mode, opened.amount, opened.deferred_isolation),
            (Mode::Open, ISOLATED, 0)
        );
        assert!(
            matches!(
                plan(&command(1, 0), &clean, false, ALLOCATED + ISOLATED),
                Err(FundingError::Unavailable)
            ),
            "现金不足"
        );
    }
}
