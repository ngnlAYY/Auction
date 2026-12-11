//! sqlx 查询的收尾扩展：把 `.fetch_one(执行器).await.expect("说明")` 三行样板收成 `.one(执行器, "说明").await`。
//!
//! 带绑定参数的单值读回另有 [`scalar`]。
//!
//! 失败时 panic 文本为“调用点位置：说明：sqlx 错误”；`#[track_caller]` 在同步外壳上取调用点位置，
//! 因此 async 返回的 future 出错时仍能定位到测试里的那一行。

use std::future::Future;
use std::panic::Location;

use sqlx::postgres::{PgQueryResult, PgRow};
use sqlx::query::{Query, QueryAs, QueryScalar};
use sqlx::{Encode, Executor, FromRow, Postgres, Type};

/// 执行写入语句（`execute`）并在失败时带说明 panic。
pub trait RunExt<'q> {
    /// 等价于 `.execute(executor).await.expect(msg)`，返回受影响行数等执行结果。
    #[track_caller]
    fn run<'e, 'c: 'e, E>(
        self,
        executor: E,
        msg: &'e str,
    ) -> impl Future<Output = PgQueryResult> + 'e
    where
        'q: 'e,
        E: 'e + Executor<'c, Database = Postgres>;
}

impl<'q, A> RunExt<'q> for Query<'q, Postgres, A>
where
    A: 'q + sqlx::IntoArguments<Postgres>,
{
    fn run<'e, 'c: 'e, E>(
        self,
        executor: E,
        msg: &'e str,
    ) -> impl Future<Output = PgQueryResult> + 'e
    where
        'q: 'e,
        E: 'e + Executor<'c, Database = Postgres>,
    {
        let location = Location::caller();
        async move { self.execute(executor).await.unwrap_or_else(|error| fail(location, msg, &error)) }
    }
}

/// 读取查询（`fetch_one`/`fetch_all`/`fetch_optional`）并在失败时带说明 panic。
pub trait FetchExt<'q, O> {
    /// 等价于 `.fetch_one(executor).await.expect(msg)`。
    #[track_caller]
    fn one<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = O> + 'e
    where
        'q: 'e,
        E: 'e + Executor<'c, Database = Postgres>;

    /// 等价于 `.fetch_all(executor).await.expect(msg)`。
    #[track_caller]
    fn all<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = Vec<O>> + 'e
    where
        'q: 'e,
        E: 'e + Executor<'c, Database = Postgres>;

    /// 等价于 `.fetch_optional(executor).await.expect(msg)`。
    #[track_caller]
    fn opt<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = Option<O>> + 'e
    where
        'q: 'e,
        E: 'e + Executor<'c, Database = Postgres>;
}

/// 为 `QueryAs` 与 `QueryScalar` 生成同形实现。
macro_rules! impl_fetch_ext {
    ($ty:ident, { $($pred:tt)+ }) => {
        impl<'q, O, A> FetchExt<'q, O> for $ty<'q, Postgres, O, A>
        where
            O: 'q,
            A: 'q + sqlx::IntoArguments<Postgres>,
            $($pred)+,
        {
            fn one<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = O> + 'e
            where
                'q: 'e,
                E: 'e + Executor<'c, Database = Postgres>,
            {
                let location = Location::caller();
                async move {
                    self.fetch_one(executor).await.unwrap_or_else(|e| fail(location, msg, &e))
                }
            }

            fn all<'e, 'c: 'e, E>(
                self,
                executor: E,
                msg: &'e str,
            ) -> impl Future<Output = Vec<O>> + 'e
            where
                'q: 'e,
                E: 'e + Executor<'c, Database = Postgres>,
            {
                let location = Location::caller();
                async move {
                    self.fetch_all(executor).await.unwrap_or_else(|e| fail(location, msg, &e))
                }
            }

            fn opt<'e, 'c: 'e, E>(
                self,
                executor: E,
                msg: &'e str,
            ) -> impl Future<Output = Option<O>> + 'e
            where
                'q: 'e,
                E: 'e + Executor<'c, Database = Postgres>,
            {
                let location = Location::caller();
                async move {
                    self.fetch_optional(executor).await.unwrap_or_else(|e| fail(location, msg, &e))
                }
            }
        }
    };
}

/// 无类型的 `sqlx::query` 读回原始行：`.one` 等价于 `fetch_one`。
impl<'q, A> FetchExt<'q, PgRow> for Query<'q, Postgres, A>
where
    A: 'q + sqlx::IntoArguments<Postgres>,
{
    fn one<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = PgRow> + 'e
    where
        'q: 'e,
        E: 'e + Executor<'c, Database = Postgres>,
    {
        let location = Location::caller();
        async move { self.fetch_one(executor).await.unwrap_or_else(|e| fail(location, msg, &e)) }
    }

    fn all<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = Vec<PgRow>> + 'e
    where
        'q: 'e,
        E: 'e + Executor<'c, Database = Postgres>,
    {
        let location = Location::caller();
        async move { self.fetch_all(executor).await.unwrap_or_else(|e| fail(location, msg, &e)) }
    }

    fn opt<'e, 'c: 'e, E>(
        self,
        executor: E,
        msg: &'e str,
    ) -> impl Future<Output = Option<PgRow>> + 'e
    where
        'q: 'e,
        E: 'e + Executor<'c, Database = Postgres>,
    {
        let location = Location::caller();
        async move { self.fetch_optional(executor).await.unwrap_or_else(|e| fail(location, msg, &e)) }
    }
}

impl_fetch_ext!(QueryAs, { O: Send + Unpin + for<'r> FromRow<'r, PgRow> });
impl_fetch_ext!(QueryScalar, { O: Send + Unpin, (O,): Send + Unpin + for<'r> FromRow<'r, PgRow> });

/// 带一个绑定参数的单值读回：`scalar(pool, "SELECT … WHERE x = $1", 值, "说明").await`，
/// 等价于 `sqlx::query_scalar(sql).bind(值).fetch_one(执行器).await.expect(说明)`。
pub async fn scalar<'a, T, B, E>(executor: E, sql: &'static str, bind: B, msg: &'a str) -> T
where
    T: Send + Unpin + 'a,
    (T,): for<'r> FromRow<'r, PgRow>,
    B: 'a + Encode<'a, Postgres> + Type<Postgres>,
    E: 'a + Executor<'a, Database = Postgres>,
{
    sqlx::query_scalar(sql).bind(bind).one(executor, msg).await
}

fn fail(location: &Location<'_>, msg: &str, error: &sqlx::Error) -> ! {
    panic!("{location}：{msg}：{error}")
}
