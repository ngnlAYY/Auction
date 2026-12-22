//! 事务端口 runner 共用的尝试循环：竞价、结算、规则与 Admin 邮件各自只提供事务对象与错误映射。
//!
//! 保护不变量 2：只在明确的序列化冲突下整事务有界重跑，每次尝试开启新事务并重新取锁读取；
//! 重试只改变时序，不重建命令身份，也不把结果未知的提交当作可重试。

use auction_application::core::{TransactionFuture, TransactionPolicy};
use sqlx::Postgres;

use crate::database::auction::competition::begin_statement;
use crate::database::{
    TrackedPool, TrackedTransaction, observe_retry_exhaustion, serializable_retry_backoff,
};

/// 按 `policy` 执行尝试序列（调用方先经 `TransactionPolicy::new` 校验）；提交成功后返回回调结果
/// 与 `split` 在提交前取出的提交后工作。`begin` 失败不重试；回调失败时事务对象保留到本轮循环结束
/// （含退避）才随作用域回滚。
///
/// `operation` 按值持有，返回的 future 只借事务对象，因此只要求 `F: Send`。
pub(crate) async fn run_policy_attempts<Tx, C, T, E, F>(
    pool: &TrackedPool<Postgres>,
    policy: TransactionPolicy,
    open: impl Fn(TrackedTransaction<'static, Postgres>) -> Tx + Send,
    split: fn(Tx) -> (TrackedTransaction<'static, Postgres>, C),
    sql_error: fn(sqlx::Error) -> E,
    conflict: fn(&E) -> bool,
    operation: F,
) -> Result<(T, C), E>
where
    Tx: Send,
    C: Send,
    T: Send,
    E: Send,
    F: for<'a> Fn(&'a mut Tx) -> TransactionFuture<'a, T, E> + Send,
{
    let mut attempt = 1_u8;
    loop {
        let raw = pool.begin_with(begin_statement(policy.isolation)).await.map_err(sql_error)?;
        let mut transaction = open(raw);
        let error = match operation(&mut transaction).await {
            Ok(value) => {
                let (raw, committed) = split(transaction);
                match raw.commit().await {
                    Ok(()) => return Ok((value, committed)),
                    Err(error) => sql_error(error),
                }
            }
            Err(error) => error,
        };
        if attempt < policy.max_attempts && conflict(&error) {
            serializable_retry_backoff(usize::from(attempt)).await;
            attempt += 1;
            continue;
        }
        observe_retry_exhaustion(
            usize::from(attempt),
            usize::from(policy.max_attempts),
            conflict(&error),
        );
        return Err(error);
    }
}
