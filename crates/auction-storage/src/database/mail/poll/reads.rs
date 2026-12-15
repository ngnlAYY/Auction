//! 详情读取恢复队列：短事务锁定邮箱租约，GET 前提交摘要；入站提交原子删除完成前缀。

use auction_application::core::ApplicationError;
use auction_application::core::lower_hex;
use auction_application::mail::{
    MAIL_POLL_SUBJECT_DIGEST_PREFIX, MailPollClaim, MailPollReadSummary,
};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row};

use crate::database::SqlContext;
use crate::database::TrackedPool;
use crate::database::TrackedTransaction as Transaction;
use crate::database::storage_error;
use crate::database::storage_error_from;

// Inbox 解析会折叠空白。用两个空格区分新摘要与历史原主题，同时保留旧 Worker 可读的单行形状。
const SUBJECT_DIGEST_PREFIX: &str = MAIL_POLL_SUBJECT_DIGEST_PREFIX;

pub(super) async fn pending(
    pool: &TrackedPool<Postgres>,
    claim: &MailPollClaim,
    world_id: &str,
    limit: u16,
) -> Result<Vec<MailPollReadSummary>, ApplicationError> {
    let mut transaction = pool.begin().await.sql_context("开启 MoogleMail 待读事务失败")?;
    lock_claim(&mut transaction, claim, world_id).await?;
    let rows = sqlx::query(
        "SELECT external_mail_id, world_id, sender, subject, received_at,
                list_world_marker, received_minute_raw
         FROM public.mail_poll_pending_reads
         WHERE mailbox_key = $1 AND world_id = $2
         ORDER BY read_sequence LIMIT $3",
    )
    .bind(&claim.mailbox_key)
    .bind(world_id)
    .bind(i64::from(limit))
    .fetch_all(&mut *transaction)
    .await
    .sql_context("读取 MoogleMail 待读队列失败")?;
    let summaries = rows
        .into_iter()
        .map(|row| {
            let summary = MailPollReadSummary {
                external_mail_id: row.try_get("external_mail_id")?,
                world_id: row.try_get("world_id")?,
                sender: row.try_get("sender")?,
                subject: row.try_get("subject")?,
                received_at: row.try_get("received_at")?,
                list_world_marker: row.try_get("list_world_marker")?,
                received_minute_raw: row.try_get("received_minute_raw")?,
            };
            Ok::<_, sqlx::Error>(summary)
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| storage_error_from(error, "解码 MoogleMail 待读身份失败"))?;
    if summaries.iter().any(|summary| !summary.validate()) {
        return Err(storage_error("MoogleMail 待读身份无效"));
    }
    check_live_claim(&mut transaction, claim).await?;
    transaction.commit().await.sql_context("提交 MoogleMail 待读事务失败")?;
    Ok(summaries)
}

pub(super) async fn stage(
    pool: &TrackedPool<Postgres>,
    claim: &MailPollClaim,
    world_id: &str,
    summaries: &[MailPollReadSummary],
) -> Result<(), ApplicationError> {
    if summaries.iter().any(|summary| summary.subject.starts_with(SUBJECT_DIGEST_PREFIX)) {
        return Err(storage_error("MoogleMail 待读主题包含保留前缀"));
    }
    // 入口已校验批次上限及 MID 唯一性；使用固定 SQL 批量登记。
    let external_mail_ids =
        summaries.iter().map(|summary| summary.external_mail_id.as_str()).collect::<Vec<_>>();
    let senders = summaries.iter().map(|summary| summary.sender.as_str()).collect::<Vec<_>>();
    // 恢复按 MID 取详情，重复登记仍须核对完整主题身份；只持久化摘要，避免明文凭据入库。
    let subjects = summaries
        .iter()
        .map(|summary| {
            let digest = Sha256::digest(summary.subject.as_bytes());
            format!("{SUBJECT_DIGEST_PREFIX}{}", lower_hex(&digest))
        })
        .collect::<Vec<_>>();
    let received_at = summaries.iter().map(|summary| summary.received_at).collect::<Vec<_>>();
    let list_world_markers =
        summaries.iter().map(|summary| summary.list_world_marker.as_deref()).collect::<Vec<_>>();
    let received_minute_raw =
        summaries.iter().map(|summary| summary.received_minute_raw.as_deref()).collect::<Vec<_>>();
    let mut transaction = pool.begin().await.sql_context("开启 MoogleMail 待读登记事务失败")?;
    lock_claim(&mut transaction, claim, world_id).await?;
    // 按原列表位置分配 read_sequence，恢复仍读取同一完成前缀；冲突只校验原身份，
    // 不覆盖第一次 GET 前已提交的依据。任一项不匹配即回滚整批，不能提交其余项。
    let verified = sqlx::query(
        "INSERT INTO public.mail_poll_pending_reads
            (mailbox_key, world_id, external_mail_id, sender, subject, received_at,
             list_world_marker, received_minute_raw)
         SELECT $1, $2, summary.external_mail_id, summary.sender, summary.subject,
                summary.received_at, summary.list_world_marker, summary.received_minute_raw
         FROM UNNEST($3::text[], $4::text[], $5::text[], $6::timestamptz[],
                     $7::text[], $8::text[])
             WITH ORDINALITY AS summary(external_mail_id, sender, subject, received_at,
                                        list_world_marker, received_minute_raw, position)
         ORDER BY summary.position
         ON CONFLICT (mailbox_key, external_mail_id) DO UPDATE
         SET external_mail_id = EXCLUDED.external_mail_id
         WHERE mail_poll_pending_reads.world_id = EXCLUDED.world_id
           AND mail_poll_pending_reads.sender = EXCLUDED.sender
           AND (CASE WHEN starts_with(mail_poll_pending_reads.subject, $9)
                     THEN mail_poll_pending_reads.subject
                     ELSE $9 || encode(sha256(convert_to(mail_poll_pending_reads.subject, 'UTF8')), 'hex')
                END) COLLATE \"C\" = EXCLUDED.subject
           AND mail_poll_pending_reads.received_at = EXCLUDED.received_at
           AND mail_poll_pending_reads.list_world_marker
               IS NOT DISTINCT FROM EXCLUDED.list_world_marker
           AND mail_poll_pending_reads.received_minute_raw
               IS NOT DISTINCT FROM EXCLUDED.received_minute_raw",
    )
    .bind(&claim.mailbox_key)
    .bind(world_id)
    .bind(&external_mail_ids)
    .bind(&senders)
    .bind(&subjects)
    .bind(&received_at)
    .bind(&list_world_markers)
    .bind(&received_minute_raw)
    .bind(SUBJECT_DIGEST_PREFIX)
    .execute(&mut *transaction)
    .await.sql_context("登记 MoogleMail 待读身份失败")?;
    if verified.rows_affected() != summaries.len() as u64 {
        return Err(storage_error("MoogleMail 待读身份冲突"));
    }
    check_live_claim(&mut transaction, claim).await?;
    transaction
        .commit()
        .await
        .map_err(|error| storage_error_from(error, "提交 MoogleMail 待读登记失败"))
}

/// 窗口内已登记人工跳过的 MID。随租约校验读取：租约失效即失败，查询失败也整体失败，
/// 调用方据此整页失败关闭，绝不把失败当成“没有跳过”而放行（不变量 6）。
pub(super) async fn skipped(
    pool: &TrackedPool<Postgres>,
    claim: &MailPollClaim,
    world_id: &str,
    external_mail_ids: &[String],
) -> Result<Vec<String>, ApplicationError> {
    let mut transaction = pool.begin().await.sql_context("开启 MoogleMail 人工跳过查询事务失败")?;
    check_live_claim(&mut transaction, claim).await?;
    let skipped: Vec<String> = sqlx::query_scalar(
        "SELECT external_mail_id FROM public.mail_poll_operator_skips
         WHERE mailbox_key = $1 AND world_id = $2 AND external_mail_id = ANY($3)",
    )
    .bind(&claim.mailbox_key)
    .bind(world_id)
    .bind(external_mail_ids)
    .fetch_all(&mut *transaction)
    .await
    .sql_context("读取 MoogleMail 人工跳过清单失败")?;
    transaction.commit().await.sql_context("提交 MoogleMail 人工跳过查询失败")?;
    Ok(skipped)
}

/// 给定 MID 中本邮箱已有入站事实的子集：旧信按入站事实的唯一键 `(mailbox_key, external_mail_id)`
/// 查 `inbound_mail`，寄售候选按同一世界的首次决定查 `mail_initial_decisions`（候选由寄售事务
/// 落定，不写 `inbound_mail`；邮箱键固定为 `mooglemail:<world>`）。随租约校验读取，查询失败整体
/// 失败，调用方整页失败关闭（不变量 6）。
pub(super) async fn recorded(
    pool: &TrackedPool<Postgres>,
    claim: &MailPollClaim,
    external_mail_ids: &[String],
) -> Result<Vec<String>, ApplicationError> {
    let mut transaction = pool.begin().await.sql_context("开启 MoogleMail 入站事实查询事务失败")?;
    check_live_claim(&mut transaction, claim).await?;
    let recorded: Vec<String> = sqlx::query_scalar(
        "SELECT external_mail_id FROM public.inbound_mail
         WHERE mailbox_key = $1 AND external_mail_id = ANY($2)
         UNION
         SELECT decision.external_mid FROM public.mail_initial_decisions AS decision
         WHERE 'mooglemail:' || decision.world_id = $1 AND decision.external_mid = ANY($2)",
    )
    .bind(&claim.mailbox_key)
    .bind(external_mail_ids)
    .fetch_all(&mut *transaction)
    .await
    .sql_context("读取 MoogleMail 已入站 MID 失败")?;
    transaction.commit().await.sql_context("提交 MoogleMail 入站事实查询失败")?;
    Ok(recorded)
}

async fn lock_claim(
    transaction: &mut Transaction<'_, Postgres>,
    claim: &MailPollClaim,
    world_id: &str,
) -> Result<(), ApplicationError> {
    let valid = sqlx::query(
        "SELECT mailbox_key FROM public.mail_poll_state
         WHERE mailbox_key = $1 AND claim_token = $2 AND claim_owner = $3
           AND state_version = $4 AND claim_expires_at > clock_timestamp()
         FOR UPDATE",
    )
    .bind(&claim.mailbox_key)
    .bind(claim.claim_token)
    .bind(&claim.worker_id)
    .bind(claim.state_version)
    .fetch_optional(&mut **transaction)
    .await
    .sql_context("读取 MoogleMail 待读租约失败")?;
    if valid.is_none() {
        return Err(storage_error("MoogleMail 待读租约已失效"));
    }
    // SELECT 的谓词可能在等待行锁之前求值；取得锁后重新核对数据库实时有效期。
    check_live_claim(transaction, claim).await?;
    let other_world: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.mail_poll_pending_reads
                        WHERE mailbox_key = $1 AND world_id <> $2)",
    )
    .bind(&claim.mailbox_key)
    .bind(world_id)
    .fetch_one(&mut **transaction)
    .await
    .sql_context("核验 MoogleMail 待读世界失败")?;
    if other_world {
        return Err(storage_error("MoogleMail 待读邮箱世界冲突"));
    }
    Ok(())
}

async fn check_live_claim(
    transaction: &mut Transaction<'_, Postgres>,
    claim: &MailPollClaim,
) -> Result<(), ApplicationError> {
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.mail_poll_state
                        WHERE mailbox_key = $1 AND claim_token = $2 AND claim_owner = $3
                          AND state_version = $4 AND claim_expires_at > clock_timestamp())",
    )
    .bind(&claim.mailbox_key)
    .bind(claim.claim_token)
    .bind(&claim.worker_id)
    .bind(claim.state_version)
    .fetch_one(&mut **transaction)
    .await
    .sql_context("核验 MoogleMail 待读租约失败")?;
    if !valid {
        return Err(storage_error("MoogleMail 待读租约已失效"));
    }
    Ok(())
}

pub(crate) async fn complete_prefix(
    transaction: &mut Transaction<'_, Postgres>,
    mailbox_key: &str,
    completed_cursor: Option<&str>,
) -> Result<(), sqlx::Error> {
    // 队列只按最早前缀读取；cursor 来自最后完成项，不能删除未完成后缀。
    sqlx::query(
        "DELETE FROM public.mail_poll_pending_reads
         WHERE mailbox_key = $1 AND read_sequence <= (
             SELECT read_sequence FROM public.mail_poll_pending_reads
             WHERE mailbox_key = $1 AND external_mail_id = $2)",
    )
    .bind(mailbox_key)
    .bind(completed_cursor)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}
