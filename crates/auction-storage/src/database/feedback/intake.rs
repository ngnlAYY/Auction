//! 反馈受理：命令锁 → 重放 → 提交范围锁 → 窗口额度 → 追加一条反馈事实。

use auction_application::feedback::{
    FeedbackError, FeedbackFuture, FeedbackIntakeStore, FeedbackQuota, FeedbackReceipt,
    FeedbackSubmitter, SubmitFeedbackCommand,
};
use auction_time::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use super::FeedbackSqlError;
use super::commit_fact;
use crate::database::DatabaseStore;
use crate::database::lock_command_id;

/// 单个账号窗口内已受理的条数，以及最早一条滑出窗口还要等多少秒。
const USER_QUOTA_SQL: &str = "SELECT COUNT(*) AS accepted,
        CEIL(EXTRACT(EPOCH FROM (
            MIN(created_at) + $2::bigint * interval '1 second' - statement_timestamp()
        )))::bigint AS retry_after_seconds
     FROM public.feedback_submissions
     WHERE user_id = $1
       AND created_at > statement_timestamp() - $2::bigint * interval '1 second'";

/// 全部未登录访客合计的同一口径；`$1` 只为与账号查询共用绑定顺序。
const ANONYMOUS_QUOTA_SQL: &str = "SELECT COUNT(*) AS accepted,
        CEIL(EXTRACT(EPOCH FROM (
            MIN(created_at) + $2::bigint * interval '1 second' - statement_timestamp()
        )))::bigint AS retry_after_seconds
     FROM public.feedback_submissions
     WHERE $1::uuid IS NULL
       AND submitter_kind = 'anonymous'
       AND created_at > statement_timestamp() - $2::bigint * interval '1 second'";

impl FeedbackIntakeStore for DatabaseStore {
    fn replay_feedback(
        &self,
        command: SubmitFeedbackCommand,
    ) -> FeedbackFuture<'_, Option<FeedbackReceipt>> {
        Box::pin(async move {
            command.validate()?;
            replay(self.pool(), &command).await.map_err(|error| error.public("读取反馈重放失败"))
        })
    }

    fn submit_feedback(
        &self,
        command: SubmitFeedbackCommand,
        quota: FeedbackQuota,
    ) -> FeedbackFuture<'_, FeedbackReceipt> {
        Box::pin(async move {
            command.validate()?;
            if quota.limit == 0 || quota.window_seconds == 0 {
                return Err(FeedbackError::Invalid);
            }
            submit(self, &command, quota).await.map_err(|error| error.public("受理反馈失败"))
        })
    }
}

/// 同命令 ID 重放（不变量 1）：摘要一致返回原回执，否则失败关闭为冲突。
async fn replay<'e, E>(
    executor: E,
    command: &SubmitFeedbackCommand,
) -> Result<Option<FeedbackReceipt>, FeedbackSqlError>
where
    E: sqlx::PgExecutor<'e>,
{
    let row = sqlx::query(
        "SELECT id, request_digest, created_at
         FROM public.feedback_submissions
         WHERE command_id = $1",
    )
    .bind(command.command_id)
    .fetch_optional(executor)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let stored_digest: Vec<u8> = row.try_get("request_digest")?;
    if stored_digest.as_slice() != command.request_hash.as_bytes() {
        return Err(FeedbackError::CommandConflict.into());
    }
    let receipt = FeedbackReceipt {
        feedback_id: row.try_get("id")?,
        created_at: row.try_get("created_at")?,
        replayed: true,
    };
    receipt.validate()?;
    Ok(Some(receipt))
}

async fn submit(
    store: &DatabaseStore,
    command: &SubmitFeedbackCommand,
    quota: FeedbackQuota,
) -> Result<FeedbackReceipt, FeedbackSqlError> {
    // 显式 Read Committed：取得命令锁与提交范围锁之后的语句读到最新已提交事实，重放判定与额度
    // 计数都不会落在锁等待之前的旧快照上。
    let mut transaction = store.pool().begin_with("BEGIN ISOLATION LEVEL READ COMMITTED").await?;
    lock_command_id(&mut transaction, command.command_id).await?;
    if let Some(receipt) = replay(&mut *transaction, command).await? {
        // 重放不追加事实，也不占额度。
        return Ok(receipt);
    }
    // 额度按提交范围串行：并发的新命令逐个计数、逐个追加，不会一起越过上限。锁顺序固定为
    // 命令 ID → 提交范围，持有范围锁的事务不再等待其它锁。
    let user_id = command.submitter.user_id();
    let scope = match &command.submitter {
        FeedbackSubmitter::User { user_id } => format!("feedback:user:{user_id}"),
        FeedbackSubmitter::Anonymous { .. } => "feedback:anonymous".to_owned(),
    };
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(scope)
        .execute(&mut *transaction)
        .await?;
    let window_seconds = i64::from(quota.window_seconds);
    let usage = sqlx::query(if user_id.is_some() { USER_QUOTA_SQL } else { ANONYMOUS_QUOTA_SQL })
        .bind(user_id)
        .bind(window_seconds)
        .fetch_one(&mut *transaction)
        .await?;
    let accepted: i64 = usage.try_get("accepted")?;
    if accepted >= i64::from(quota.limit) {
        let wait: Option<i64> = usage.try_get("retry_after_seconds")?;
        let wait = wait.unwrap_or(window_seconds).clamp(1, window_seconds);
        let retry_after_seconds = u32::try_from(wait).unwrap_or(quota.window_seconds);
        return Err(FeedbackError::RateLimited { retry_after_seconds }.into());
    }
    let feedback_id = Uuid::new_v4();
    // 受理时刻取语句时刻，与额度窗口同一时钟：列默认的事务时刻早于上面的锁等待，会让这条事实
    // 提前滑出窗口。列值再由表上的 CHECK 失败关闭（不变量 6）。
    let created_at: Timestamp = sqlx::query_scalar(
        "INSERT INTO public.feedback_submissions
            (id, command_id, request_digest, submitter_kind, user_id, guest_name, category, body,
             created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, statement_timestamp())
         RETURNING created_at",
    )
    .bind(feedback_id)
    .bind(command.command_id)
    .bind(command.request_hash.as_bytes().as_slice())
    .bind(command.submitter.kind().as_str())
    .bind(user_id)
    .bind(command.submitter.guest_name())
    .bind(command.category.as_str())
    .bind(command.body.as_str())
    .fetch_one(&mut *transaction)
    .await?;
    commit_fact(transaction, "反馈受理提交结果未知").await?;
    Ok(FeedbackReceipt { feedback_id, created_at, replayed: false })
}
