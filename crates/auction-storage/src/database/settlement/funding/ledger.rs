//! 来源唯一、稳定命令与用途转移；所有数量改变均追加分录。

use auction_application::settlement::{FundingError, FundingMutation};
use serde_json::Value;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::account::LockedFundingAccount;
use crate::database::settlement::funding::storage;

/// 命令账本里参与重放比对的列。
#[derive(Debug, sqlx::FromRow)]
pub(super) struct CommandRow {
    pub(super) uid: String,
    pub(super) action: String,
    pub(super) target_id: Uuid,
    pub(super) request_digest: Vec<u8>,
    pub(super) result: Value,
}

/// 按命令 ID 读出账本行；`None` 为首次出现。
pub(super) async fn find_command(
    tx: &mut Transaction<'_, Postgres>,
    command_id: Uuid,
) -> Result<Option<CommandRow>, FundingError> {
    sqlx::query_as::<_, CommandRow>(
        r#"SELECT uid, action, target_id, request_digest, result
           FROM public.settlement_funding_commands
           WHERE command_id=$1"#,
    )
    .bind(command_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(storage)
}

/// 不带回执正文与授权快照的账本行；SQL 错误原样返回，由调用方分类。
pub(super) async fn insert_command(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    command: &FundingMutation,
    action: &str,
    target: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO public.settlement_funding_commands
               (command_id, uid, action, target_id, request_digest, result)
           VALUES ($1, $2, $3, $4, $5, '{}')"#,
    )
    .bind(command.command_id)
    .bind(uid)
    .bind(action)
    .bind(target)
    .bind(command.request_digest.as_slice())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// 只登记命令账本，不改账户版本与任何分配：状态迁移已在目标状态（无变化）时使用。
pub(super) async fn record_command(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    command: &FundingMutation,
    action: &str,
    target: Uuid,
) -> Result<(), FundingError> {
    insert_command(tx, uid, command, action, target).await.map_err(storage)
}

/// 命令已提交且请求一致返回 `true`；同 ID 但账户、动作、目标或摘要不同为冲突（不变量 1）。
/// 与 [`replay`] 不同，这里不要求账户 ready：冻结账户仍须能记录已发生的外发结果。
pub(super) async fn replay_command(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    command: &FundingMutation,
    action: &str,
    target: Uuid,
) -> Result<bool, FundingError> {
    if command.command_id.is_nil() || command.request_digest == [0; 32] {
        return Err(FundingError::Invalid);
    }
    let Some(row) = find_command(tx, command.command_id).await? else { return Ok(false) };
    if row.uid != uid
        || row.action != action
        || row.target_id != target
        || row.request_digest != command.request_digest
    {
        return Err(FundingError::Conflict);
    }
    Ok(true)
}

pub(super) async fn replay(
    tx: &mut Transaction<'_, Postgres>,
    account: &LockedFundingAccount,
    command: &FundingMutation,
    action: &str,
    target: Uuid,
) -> Result<bool, FundingError> {
    super::account::verify_locked(tx, account, false).await?;
    if replay_command(tx, account.uid(), command, action, target).await? {
        return Ok(true);
    }
    let ready: bool = sqlx::query_scalar(
        "SELECT status='ready' FROM public.settlement_funding_accounts WHERE uid=$1",
    )
    .bind(account.uid())
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    if !ready && action != "return" {
        return Err(FundingError::Unavailable);
    }
    Ok(false)
}

pub(super) async fn complete(
    tx: &mut Transaction<'_, Postgres>,
    account: &LockedFundingAccount,
    command: &FundingMutation,
    action: &str,
    target: Uuid,
) -> Result<(), FundingError> {
    record_command(tx, account.uid(), command, action, target).await?;
    bump_account_version(tx, account.uid()).await
}

/// 资金事实变化时推进账户版本，使持旧版本的预览与 CAS 作废。调用方已持账户锁。
pub(super) async fn bump_account_version(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
) -> Result<(), FundingError> {
    sqlx::query(
        r#"UPDATE public.settlement_funding_accounts
           SET state_version=state_version+1,
               updated_at=clock_timestamp()
           WHERE uid=$1"#,
    )
    .bind(uid)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(())
}

/// 只改状态不移动金额的分录：借贷同一分配。
pub(super) async fn state_entry(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    command: &FundingMutation,
    allocation_id: Uuid,
    amount: i64,
    kind: &str,
) -> Result<(), FundingError> {
    entry(
        tx,
        uid,
        command,
        FundingEntry {
            debit: Some(allocation_id),
            credit: Some(allocation_id),
            source: None,
            amount,
            kind,
        },
    )
    .await
}

/// 退件返还：原投递的已支出分配恢复为可用；金额、状态或投递指针任一不符即冲突（不变量 6）。
pub(super) async fn restore_spent_allocation(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    allocation_id: Uuid,
    amount: i64,
    delivery_id: Uuid,
) -> Result<(), FundingError> {
    let restored = sqlx::query(
        r#"UPDATE public.settlement_funding_allocations
           SET state='available',
               delivery_id=NULL,
               state_version=state_version+1
           WHERE id=$1 AND uid=$2 AND state='spent' AND amount=$3 AND delivery_id=$4"#,
    )
    .bind(allocation_id)
    .bind(uid)
    .bind(amount)
    .bind(delivery_id)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    if restored.rows_affected() != 1 {
        return Err(FundingError::Conflict);
    }
    Ok(())
}

pub(super) async fn allocation(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    purpose: &str,
    lot: Option<Uuid>,
    obligation: Option<Uuid>,
) -> Result<Uuid, FundingError> {
    let id = Uuid::new_v4();
    sqlx::query(
        r#"INSERT INTO public.settlement_funding_allocations
               (id, uid, purpose, lot_id, obligation_id, amount)
           VALUES ($1, $2, $3, $4, $5, 0)
           ON CONFLICT (uid,purpose,lot_id,consignment_contract_id) DO NOTHING"#,
    )
    .bind(id)
    .bind(uid)
    .bind(purpose)
    .bind(lot)
    .bind(obligation)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    let row = sqlx::query(
        r#"SELECT id,
                  obligation_id
           FROM public.settlement_funding_allocations
           WHERE uid=$1
             AND purpose=$2
             AND lot_id IS NOT DISTINCT FROM $3
             AND consignment_contract_id IS NULL
           FOR UPDATE"#,
    )
    .bind(uid)
    .bind(purpose)
    .bind(lot)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    if row.try_get::<Option<Uuid>, _>("obligation_id").map_err(storage)? != obligation {
        return Err(FundingError::Conflict);
    }
    row.try_get("id").map_err(storage)
}

pub(super) async fn source(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    kind: &str,
    key: Uuid,
    amount: i64,
    digest: &[u8; 32],
) -> Result<Uuid, FundingError> {
    if amount < 0 || *digest == [0; 32] {
        return Err(FundingError::Invalid);
    }
    let id = Uuid::new_v4();
    sqlx::query(
        r#"INSERT INTO public.settlement_funding_sources
               (id, uid, kind, source_key, amount, proof_digest)
           VALUES ($1, $2, $3, $4, $5, $6)"#,
    )
    .bind(id)
    .bind(uid)
    .bind(kind)
    .bind(key)
    .bind(amount)
    .bind(digest.as_slice())
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(id)
}

pub(super) struct FundingEntry<'a> {
    pub debit: Option<Uuid>,
    pub credit: Option<Uuid>,
    pub source: Option<Uuid>,
    pub amount: i64,
    pub kind: &'a str,
}

pub(super) async fn entry(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    command: &FundingMutation,
    movement: FundingEntry<'_>,
) -> Result<(), FundingError> {
    let FundingEntry { debit, credit, source, amount, kind } = movement;
    if amount == 0 {
        return Ok(());
    }
    if amount < 0 {
        return Err(FundingError::Invalid);
    }
    sqlx::query(
        r#"INSERT INTO public.settlement_funding_entries
               (id, command_id, uid, debit_id, credit_id, source_id, amount, kind, proof_digest)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"#,
    )
    .bind(Uuid::new_v4())
    .bind(command.command_id)
    .bind(uid)
    .bind(debit)
    .bind(credit)
    .bind(source)
    .bind(amount)
    .bind(kind)
    .bind(command.request_digest.as_slice())
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(())
}

pub(super) async fn issue(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    command: &FundingMutation,
    source: Uuid,
    credit: Uuid,
    amount: i64,
) -> Result<(), FundingError> {
    if amount == 0 {
        return Ok(());
    }
    // 运行账号只读取来源；分录触发器锁定来源并原子检查、更新累计发行额。
    let row = sqlx::query(
        r#"SELECT amount, proof_digest, issued_amount
           FROM public.settlement_funding_sources
           WHERE id=$1
             AND uid=$2"#,
    )
    .bind(source)
    .bind(uid)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    let limit: i64 = row.try_get("amount").map_err(storage)?;
    let used: i64 = row.try_get("issued_amount").map_err(storage)?;
    let proof_digest: Vec<u8> = row.try_get("proof_digest").map_err(storage)?;
    let proof_digest: [u8; 32] = proof_digest.try_into().map_err(|_| FundingError::Storage)?;
    if amount < 0 || used.checked_add(amount).filter(|sum| *sum <= limit).is_none() {
        return Err(FundingError::Conflict);
    }
    let source_command =
        FundingMutation { command_id: command.command_id, request_digest: proof_digest };
    let changed = sqlx::query(
        r#"UPDATE public.settlement_funding_allocations
           SET amount=amount+$1,
               state_version=state_version+1
           WHERE id=$2
             AND uid=$3
             AND state='available'"#,
    )
    .bind(amount)
    .bind(credit)
    .bind(uid)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    if changed.rows_affected() != 1 {
        return Err(FundingError::Conflict);
    }
    entry(
        tx,
        uid,
        &source_command,
        FundingEntry {
            debit: None,
            credit: Some(credit),
            source: Some(source),
            amount,
            kind: "issue",
        },
    )
    .await
}

pub(super) async fn transfer(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    command: &FundingMutation,
    debit: Uuid,
    credit: Uuid,
    amount: i64,
) -> Result<(), FundingError> {
    if amount < 0 || debit == credit {
        return Err(FundingError::Invalid);
    }
    if amount == 0 {
        return Ok(());
    }
    let changed = sqlx::query(
        r#"UPDATE public.settlement_funding_allocations
           SET amount=amount-$1,
               state_version=state_version+1
           WHERE id=$2
             AND uid=$3
             AND amount >= $1
             AND state='available'"#,
    )
    .bind(amount)
    .bind(debit)
    .bind(uid)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    if changed.rows_affected() != 1 {
        return Err(FundingError::Unavailable);
    }
    let changed = sqlx::query(
        r#"UPDATE public.settlement_funding_allocations
           SET amount=amount+$1,
               state_version=state_version+1
           WHERE id=$2
             AND uid=$3
             AND state='available'"#,
    )
    .bind(amount)
    .bind(credit)
    .bind(uid)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    if changed.rows_affected() != 1 {
        return Err(FundingError::Conflict);
    }
    entry(
        tx,
        uid,
        command,
        FundingEntry {
            debit: Some(debit),
            credit: Some(credit),
            source: None,
            amount,
            kind: "transfer",
        },
    )
    .await
}
