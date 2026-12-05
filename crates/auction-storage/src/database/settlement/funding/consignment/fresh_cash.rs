//! 严格现金的新鲜同 UID 现金复验（第 1 步）。
//!
//! 保护不变量 2、6：在 `mail_runtime_generation`、UID 账户与 `credential_keys` 锁内、以数据库时钟确认
//! 观察仍在有效窗口内且属于本 UID，并要求观察到的 Main 现金仍覆盖该 UID 全部未支出占用加本笔新发行额 U
//! （已含的 A 早在原 opening 里，不增现金）。现金已被花掉、观察过期、凭据失效或不属于本 UID，一律整笔
//! 失败关闭，不冻结账户、不降级放行。

use auction_application::settlement::{
    CertifyCod, FreshCashBinding, FundingError, INTERNAL_EVIDENCE_MAX_AGE_SECONDS,
};
use auction_domain::consignment::funding::FundingMode;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::account::LockedFundingAccount;
use crate::database::settlement::funding::storage;

/// 若观察携带运行时绑定，必须在首位锁定 `mail_runtime_generation` 后核对当前全局代次一致。
pub(super) async fn check_cash_runtime_generation(
    tx: &mut Transaction<'_, Postgres>,
    command: &CertifyCod,
) -> Result<(), FundingError> {
    if command.mode == FundingMode::RecordOnly {
        return Ok(());
    }
    let Some(binding) = command.cash.as_ref().and_then(|cash| cash.binding) else {
        return Ok(());
    };
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT generation FROM public.mail_runtime_generation WHERE scope = 'mail_cookie'",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(storage)?;
    if current != Some(binding.runtime_generation) {
        return Err(FundingError::Unavailable);
    }
    Ok(())
}

/// 在全球锁序 `settlement_funding_accounts -> ... -> credential_keys -> settlement_obligations`
/// 内锁定并校验 `strict_cash` 所依赖的 Main `mail_cookie` 凭据。
///
/// 若提供 `binding`，强制按 `binding.credential_id` 锁住该凭据并核对 `mail_cookie`、`main`/`shared`、
/// `active` 及精确版本；若库内存在 `consignment_mail_readiness`（`world_id = 'main'`）会话指针，
/// 同时要求对应的 `mail_evidence_sessions` 属于本 UID 且与当前凭据一致。
pub(super) async fn lock_cash_credentials(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
    mode: FundingMode,
    binding: Option<FreshCashBinding>,
) -> Result<(), FundingError> {
    if mode == FundingMode::RecordOnly {
        return Ok(());
    }
    if let Some(binding) = binding {
        let key = sqlx::query(
            r#"SELECT credential_kind, scope, status, state_version
               FROM public.credential_keys
               WHERE id = $1
               FOR UPDATE"#,
        )
        .bind(binding.credential_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage)?
        .ok_or(FundingError::Unavailable)?;
        let kind: String = key.try_get("credential_kind").map_err(storage)?;
        let scope: String = key.try_get("scope").map_err(storage)?;
        let status: String = key.try_get("status").map_err(storage)?;
        let state_version: i64 = key.try_get("state_version").map_err(storage)?;
        if kind != "mail_cookie"
            || !matches!(scope.as_str(), "main" | "shared")
            || status != "active"
            || state_version != binding.credential_version
        {
            return Err(FundingError::Unavailable);
        }
    }
    let readiness_session: Option<Uuid> = sqlx::query_scalar(
        "SELECT session_id FROM public.consignment_mail_readiness WHERE world_id = 'main'",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(storage)?;
    if let Some(session_id) = readiness_session {
        let row = sqlx::query(
            r#"SELECT s.bot_uid, s.credential_id, s.credential_version,
                      k.credential_kind, k.scope, k.status, k.state_version
               FROM public.mail_evidence_sessions AS s
               JOIN public.credential_keys AS k ON k.id = s.credential_id
               WHERE s.id = $1 AND s.world_id = 'main'
               FOR UPDATE OF k"#,
        )
        .bind(session_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage)?
        .ok_or(FundingError::Unavailable)?;
        let bot_uid: String = row.try_get("bot_uid").map_err(storage)?;
        let session_credential_id: Uuid = row.try_get("credential_id").map_err(storage)?;
        let session_version: i64 = row.try_get("credential_version").map_err(storage)?;
        let kind: String = row.try_get("credential_kind").map_err(storage)?;
        let scope: String = row.try_get("scope").map_err(storage)?;
        let status: String = row.try_get("status").map_err(storage)?;
        let key_version: i64 = row.try_get("state_version").map_err(storage)?;
        if bot_uid != uid
            || kind != "mail_cookie"
            || !matches!(scope.as_str(), "main" | "shared")
            || status != "active"
            || key_version != session_version
            || binding.is_some_and(|bound| {
                bound.credential_id != session_credential_id
                    || bound.credential_version != session_version
            })
        {
            return Err(FundingError::Unavailable);
        }
        return Ok(());
    }
    if binding.is_some() {
        return Ok(());
    }
    let statuses: Vec<String> = sqlx::query_scalar(
        r#"SELECT status
           FROM public.credential_keys
           WHERE credential_kind = 'mail_cookie' AND scope IN ('main', 'shared')
           ORDER BY id
           FOR UPDATE"#,
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(storage)?;
    if !statuses.is_empty() && !statuses.iter().any(|status| status == "active") {
        return Err(FundingError::Unavailable);
    }
    Ok(())
}

/// 仅复核新鲜现金窗口（不变量 2、6）：用于首轮复验以及写入完成提交前的二次复核，
/// 避免事务在持锁等待期间跨越证据有效期。
pub(super) async fn verify_fresh_cash_window(
    tx: &mut Transaction<'_, Postgres>,
    account: &LockedFundingAccount,
    command: &CertifyCod,
) -> Result<(), FundingError> {
    if command.mode == FundingMode::RecordOnly {
        return Ok(());
    }
    let cash = command.cash.as_ref().ok_or(FundingError::Invalid)?;
    if cash.uid != account.uid() || cash.credits < 0 {
        return Err(FundingError::Unproven);
    }
    let fresh: bool = sqlx::query_scalar(
        r#"WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
           SELECT (SELECT at FROM sql_clock) >= $1 AND (SELECT at FROM sql_clock) < $2
                  AND $2 - $1 <= $3::bigint * interval '1 second'"#,
    )
    .bind(cash.observed_at)
    .bind(cash.expires_at)
    .bind(INTERNAL_EVIDENCE_MAX_AGE_SECONDS)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    if !fresh {
        return Err(FundingError::Unproven);
    }
    Ok(())
}

/// `record_only` 不读个人余额，直接放行（端口已保证它不带观察）；严格现金逐项复验。
pub(super) async fn verify_fresh_cash(
    tx: &mut Transaction<'_, Postgres>,
    account: &LockedFundingAccount,
    command: &CertifyCod,
    new_issue: i64,
) -> Result<(), FundingError> {
    if command.mode == FundingMode::RecordOnly {
        return Ok(());
    }
    verify_fresh_cash_window(tx, account, command).await?;
    let cash = command.cash.as_ref().ok_or(FundingError::Invalid)?;
    let (occupied, unresolved): (i64, bool) = sqlx::query_as(
        r#"SELECT COALESCE(sum(amount) FILTER (WHERE state <> 'spent'), 0)::bigint,
                  COALESCE(bool_or(state IN ('unknown', 'in_flight')), false)
           FROM public.settlement_funding_allocations
           WHERE uid = $1"#,
    )
    .bind(account.uid())
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    let required = occupied.checked_add(new_issue).ok_or(FundingError::Invalid)?;
    // 未收口的外发占用使余额无法与账本比对，与拍卖资金门一致，暂不放行。
    if unresolved || cash.credits < required {
        return Err(FundingError::Unavailable);
    }
    Ok(())
}
