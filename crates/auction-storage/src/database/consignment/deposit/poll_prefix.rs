//! poll 游标与租约的同事务前缀 CAS。

use auction_application::consignment::ConsignmentError;
use auction_application::mail::advance_mail_poll_cursor;
use auction_time::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::backend::is_serialization_conflict;
use crate::database::consignment::commands::errors::WriteError;

/// 当前轮询租约与前缀的冻结身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PrefixClaim<'a> {
    pub(crate) mailbox_key: &'a str,
    pub(crate) claim_token: Uuid,
    pub(crate) claim_owner: &'a str,
    pub(crate) state_version: i64,
    /// 领取时的游标；必须与锁内现值相等。
    pub(crate) expected_cursor: Option<&'a str>,
    /// 本次要推进到的最后完成项。
    pub(crate) next_cursor: &'a str,
    pub(crate) polled_at: Timestamp,
    pub(crate) next_poll_at: Timestamp,
}

fn cas_decode(error: sqlx::Error) -> WriteError {
    if is_serialization_conflict(&error) {
        return WriteError::RetryConflict;
    }
    crate::database::log_discarded_sql_error(
        &error,
        "mail_poll_cas",
        "MoogleMail 前缀 CAS 读取失败",
    );
    ConsignmentError::Unavailable.into()
}

/// 在同一事务内推进 Inbox 前缀并释放本轮租约。
///
/// 不变量 3、5：只有租约、版本与锁内游标全部匹配时才写入；游标只前进。系统退件沿用原邮件的
/// MID，完成项的 MID 可能不大于游标：这时游标保持不变，其余字段照常写入并释放租约，否则游标
/// 之后已入站的邮件下一轮会重新进入窗口。
pub(crate) async fn advance_prefix_in_tx(
    connection: &mut PgConnection,
    claim: &PrefixClaim<'_>,
) -> Result<(), WriteError> {
    if claim.next_cursor.is_empty() || claim.next_cursor != claim.next_cursor.trim() {
        return Err(ConsignmentError::Unavailable.into());
    }
    let cursor = advance_mail_poll_cursor(claim.expected_cursor, Some(claim.next_cursor))
        .unwrap_or(claim.next_cursor);
    let updated = sqlx::query(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.mail_poll_state
         SET cursor_value = $5,
             last_poll_at = GREATEST(last_poll_at, $6),
             next_poll_at = GREATEST(GREATEST(last_poll_at, $6), $7),
             consecutive_failures = 0,
             claim_token = NULL,
             claim_owner = NULL,
             claim_expires_at = NULL,
             last_failure_code = NULL,
             last_failure_detail = NULL,
             last_failure_at = NULL,
             state_version = state_version + 1,
             updated_at = $6
         WHERE mailbox_key = $1
           AND claim_token = $2
           AND claim_owner = $3
           AND state_version = $4
           AND claim_expires_at > (SELECT at FROM sql_clock)
           AND cursor_value IS NOT DISTINCT FROM $8
           AND (
               $8 IS NULL
               OR $5 = $8
               OR (
                   $5 COLLATE \"C\" ~ '^[1-9][0-9]*$'
                   AND $8 COLLATE \"C\" ~ '^[1-9][0-9]*$'
                   AND $5::numeric > $8::numeric
               )
               OR (
                   NOT ($5 COLLATE \"C\" ~ '^[1-9][0-9]*$' AND $8 COLLATE \"C\" ~ '^[1-9][0-9]*$')
                   AND $5 COLLATE \"C\" > $8 COLLATE \"C\"
               )
           )
         RETURNING state_version",
    )
    .bind(claim.mailbox_key)
    .bind(claim.claim_token)
    .bind(claim.claim_owner)
    .bind(claim.state_version)
    .bind(cursor)
    .bind(claim.polled_at)
    .bind(claim.next_poll_at)
    .bind(claim.expected_cursor)
    .fetch_optional(&mut *connection)
    .await
    .map_err(cas_decode)?;
    if updated.is_some() {
        return Ok(());
    }
    let row = sqlx::query(
        "SELECT claim_token, claim_owner, state_version,
                COALESCE(claim_expires_at > clock_timestamp(), false) AS lease_active
         FROM public.mail_poll_state WHERE mailbox_key = $1",
    )
    .bind(claim.mailbox_key)
    .fetch_optional(&mut *connection)
    .await
    .map_err(cas_decode)?;
    let Some(row) = row else {
        return Err(ConsignmentError::LeaseLost.into());
    };
    let token: Option<Uuid> = sqlx::Row::try_get(&row, "claim_token").map_err(cas_decode)?;
    let owner: Option<String> = sqlx::Row::try_get(&row, "claim_owner").map_err(cas_decode)?;
    let version: i64 = sqlx::Row::try_get(&row, "state_version").map_err(cas_decode)?;
    let lease_active: bool = sqlx::Row::try_get(&row, "lease_active").map_err(cas_decode)?;
    if token != Some(claim.claim_token)
        || owner.as_deref() != Some(claim.claim_owner)
        || version != claim.state_version
        || !lease_active
    {
        return Err(ConsignmentError::LeaseLost.into());
    }
    Err(ConsignmentError::Unavailable.into())
}
