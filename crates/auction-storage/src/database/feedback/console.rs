//! 反馈台：只读列表投影与只追加的处置事实；处置与 Admin 审计同事务提交。

use auction_application::feedback::{
    DisposeFeedbackCommand, FeedbackConsole, FeedbackConsoleEntry, FeedbackConsolePage,
    FeedbackConsoleQuery, FeedbackDispositionFact, FeedbackDispositionResult, FeedbackError,
    FeedbackFuture,
};
use auction_domain::{FeedbackCategory, FeedbackDisposition, FeedbackSubmitterKind};
use auction_time::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::FeedbackSqlError;
use super::commit_fact;
use crate::database::DatabaseStore;
use crate::database::RowField;
use crate::database::TrackedPool;
use crate::database::lock_command_id;
use crate::database::operations::audit_health::AuditWriteResult as _;

impl FeedbackConsole for DatabaseStore {
    fn list_feedback(
        &self,
        query: FeedbackConsoleQuery,
    ) -> FeedbackFuture<'_, FeedbackConsolePage> {
        Box::pin(async move {
            query.validate()?;
            let page =
                list(self.pool(), &query).await.map_err(|error| error.public("读取反馈台失败"))?;
            page.validate(&query)?;
            Ok(page)
        })
    }

    fn dispose_feedback(
        &self,
        command: DisposeFeedbackCommand,
    ) -> FeedbackFuture<'_, FeedbackDispositionResult> {
        Box::pin(async move {
            command.validate()?;
            dispose(self, &command).await.map_err(|error| error.public("写入反馈处置失败"))
        })
    }
}

async fn list(
    pool: &TrackedPool<sqlx::Postgres>,
    query: &FeedbackConsoleQuery,
) -> Result<FeedbackConsolePage, FeedbackSqlError> {
    let offset = query.offset()?;
    let handled_filter = query.status.handled();
    // 计数与页面共用同一个可重复读只读快照：READ COMMITTED 下两条语句各取快照，与受理或处置
    // 并发时页面和计数对不上，会被误判为存储结果损坏。
    let mut transaction = pool.begin_read_snapshot().await?;
    let counts = sqlx::query(
        "SELECT (SELECT COUNT(*) FROM public.feedback_submissions) AS submitted_total,
                (SELECT COUNT(*) FROM public.feedback_dispositions) AS handled_total",
    )
    .fetch_one(&mut *transaction)
    .await?;
    let submitted_total: i64 = counts.try_get("submitted_total")?;
    let handled_total: i64 = counts.try_get("handled_total")?;
    // 处置以反馈 ID 为主键并带外键，处置数不可能多于反馈数；对不上按损坏失败关闭。
    let open_total = submitted_total
        .checked_sub(handled_total)
        .filter(|open_total| *open_total >= 0)
        .ok_or(FeedbackError::Corrupt)?;
    let total = match handled_filter {
        Some(false) => open_total,
        Some(true) => handled_total,
        None => submitted_total,
    };
    let rows = sqlx::query(
        "SELECT submission.id, submission.category, submission.body, submission.submitter_kind,
                submission.user_id, account.username, submission.guest_name,
                submission.created_at, disposition.disposition, disposition.note,
                disposition.actor_id AS disposition_actor_id,
                disposition.created_at AS handled_at
         FROM public.feedback_submissions AS submission
         LEFT JOIN public.feedback_dispositions AS disposition
           ON disposition.feedback_id = submission.id
         LEFT JOIN public.users AS account ON account.id = submission.user_id
         WHERE ($1::bool IS NULL OR (disposition.feedback_id IS NOT NULL) = $1)
         ORDER BY submission.created_at DESC, submission.id DESC
         LIMIT $2 OFFSET $3",
    )
    .bind(handled_filter)
    .bind(query.page_size)
    .bind(offset)
    .fetch_all(&mut *transaction)
    .await?;
    transaction.commit().await?;
    let entries = rows.iter().map(entry_from_row).collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(FeedbackConsolePage {
        entries,
        page: query.page,
        page_size: query.page_size,
        total,
        open_total,
        handled_total,
    })
}

/// 闭集列值不在名称表内时按列解码错误失败关闭；条目形状由调用方的页面校验统一把关。
fn entry_from_row(row: &PgRow) -> Result<FeedbackConsoleEntry, sqlx::Error> {
    let disposition = row
        .try_named_optional("disposition", FeedbackDisposition::from_name)?
        .map(|disposition| {
            Ok::<_, sqlx::Error>(FeedbackDispositionFact {
                disposition,
                note: row.try_get("note")?,
                actor_id: row.try_get("disposition_actor_id")?,
                handled_at: row.try_get("handled_at")?,
            })
        })
        .transpose()?;
    Ok(FeedbackConsoleEntry {
        feedback_id: row.try_get("id")?,
        category: row.try_named("category", FeedbackCategory::from_name)?,
        body: row.try_get("body")?,
        submitter_kind: row.try_named("submitter_kind", FeedbackSubmitterKind::from_name)?,
        user_id: row.try_get("user_id")?,
        username: row.try_get("username")?,
        guest_name: row.try_get("guest_name")?,
        created_at: row.try_get("created_at")?,
        disposition,
    })
}

/// 先锁命令 ID 并重放已提交的处置（不变量 1）；新命令追加处置事实与 Admin 审计，两者同事务
/// 提交（不变量 3、8）。
async fn dispose(
    store: &DatabaseStore,
    command: &DisposeFeedbackCommand,
) -> Result<FeedbackDispositionResult, FeedbackSqlError> {
    // 显式 Read Committed：命令锁之后的语句读到最新已提交事实。
    let mut transaction = store.pool().begin_with("BEGIN ISOLATION LEVEL READ COMMITTED").await?;
    lock_command_id(&mut transaction, command.command_id).await?;
    let replayed = sqlx::query(
        "SELECT feedback_id, request_digest, disposition, created_at
         FROM public.feedback_dispositions
         WHERE command_id = $1",
    )
    .bind(command.command_id)
    .fetch_optional(&mut *transaction)
    .await?;
    if let Some(row) = replayed {
        let stored_feedback_id: Uuid = row.try_get("feedback_id")?;
        let stored_digest: Vec<u8> = row.try_get("request_digest")?;
        if stored_feedback_id != command.feedback_id
            || stored_digest.as_slice() != command.request_hash.as_bytes()
        {
            return Err(FeedbackError::CommandConflict.into());
        }
        // 重放返回已落库的事实，不追加第二份审计。
        let result = FeedbackDispositionResult {
            feedback_id: stored_feedback_id,
            disposition: row.try_named("disposition", FeedbackDisposition::from_name)?,
            handled_at: row.try_get("created_at")?,
            replayed: true,
        };
        result.validate()?;
        return Ok(result);
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.feedback_submissions WHERE id = $1)",
    )
    .bind(command.feedback_id)
    .fetch_one(&mut *transaction)
    .await?;
    if !exists {
        return Err(FeedbackError::NotFound.into());
    }
    // 运行账号对只追加表没有 UPDATE 权限，不能 SELECT … FOR UPDATE 排队；并发的两条处置由主键
    // 裁决：后到的插入等先到的事务结束，对方提交后按冲突跳过，这里得不到行即“已被处置”。
    let handled_at: Option<Timestamp> = sqlx::query_scalar(
        "INSERT INTO public.feedback_dispositions
            (feedback_id, command_id, request_digest, disposition, note, actor_id)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (feedback_id) DO NOTHING
         RETURNING created_at",
    )
    .bind(command.feedback_id)
    .bind(command.command_id)
    .bind(command.request_hash.as_bytes().as_slice())
    .bind(command.disposition.as_str())
    .bind(command.note.as_str())
    .bind(command.actor_id.as_str())
    .fetch_optional(&mut *transaction)
    .await?;
    let Some(handled_at) = handled_at else {
        return Err(FeedbackError::AlreadyHandled.into());
    };
    let action = match command.disposition {
        FeedbackDisposition::Resolved => "feedback.resolve",
        FeedbackDisposition::Declined => "feedback.decline",
    };
    // 审计只记身份与处置，不复制反馈正文与备注：两者在各自的事实表里。
    let metadata = serde_json::json!({
        "command_id": command.command_id,
        "feedback_id": command.feedback_id,
        "disposition": command.disposition.as_str(),
        "note_bytes": command.note.len(),
    });
    sqlx::query(
        "INSERT INTO public.audit_records
            (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id, result,
             request_id, source, metadata)
         VALUES ($1, $2, 'admin', $3, $4, 'feedback', $5, 'success', $6, 'admin', $7)",
    )
    .bind(Uuid::new_v4())
    .bind(handled_at)
    .bind(command.actor_id.as_str())
    .bind(action)
    .bind(command.feedback_id.to_string())
    .bind(command.request_id.as_deref())
    .bind(metadata)
    .execute(&mut *transaction)
    .await
    .record_audit_failure()?;
    commit_fact(transaction, "反馈处置提交结果未知").await?;
    Ok(FeedbackDispositionResult {
        feedback_id: command.feedback_id,
        disposition: command.disposition,
        handled_at,
        replayed: false,
    })
}
