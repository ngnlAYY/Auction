//! 应用连接租用与事务持有守卫；仅包装所有权，不改变 SQLx 提交、回滚或取消行为。

use std::ops::{Deref, DerefMut};

use auction_observability::{DatabaseConflictSite, DatabaseConnectionGuard};
use sqlx::{Database, Transaction, pool::PoolConnection};
use tokio::sync::OwnedSemaphorePermit;

/// 普通或长期所有权连接；close_on_drop 仍交给原始 PoolConnection 执行。
pub(crate) struct TrackedConnection<DB: Database> {
    inner: PoolConnection<DB>,
    guard: Option<DatabaseConnectionGuard>,
    /// 普通业务连接的进程内配额；长期 owner 与 readiness 预留连接不持有。
    permit: Option<OwnedSemaphorePermit>,
}

impl<DB: Database> TrackedConnection<DB> {
    pub(super) fn new(
        inner: PoolConnection<DB>,
        guard: Option<DatabaseConnectionGuard>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Self {
        Self { inner, guard, permit }
    }

    pub(crate) fn close_on_drop(&mut self) {
        self.inner.close_on_drop();
    }

    pub(super) fn into_parts(
        self,
    ) -> (PoolConnection<DB>, Option<DatabaseConnectionGuard>, Option<OwnedSemaphorePermit>) {
        (self.inner, self.guard, self.permit)
    }
}

impl<DB: Database> Deref for TrackedConnection<DB> {
    type Target = DB::Connection;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<DB: Database> DerefMut for TrackedConnection<DB> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

/// 只在事务确认提交后执行一次的进程内观测；不得承载业务写入或外部调用。
type CommitObservation = Box<dyn FnOnce() + Send + Sync>;

/// SQLx 原事务与持有计量一起移动；计量失败不会触碰事务结果。
pub struct TrackedTransaction<'connection, DB: Database> {
    inner: Transaction<'connection, DB>,
    guard: Option<DatabaseConnectionGuard>,
    /// 与来源连接一同移动的普通业务配额；commit/rollback 结束才释放。
    permit: Option<OwnedSemaphorePermit>,
    /// 提交成功后按登记顺序执行；回滚、提交失败、结果未知或丢弃时随事务一起丢掉。
    commit_observations: Vec<CommitObservation>,
}

impl<'connection, DB: Database> TrackedTransaction<'connection, DB> {
    pub(super) fn new(
        inner: Transaction<'connection, DB>,
        guard: Option<DatabaseConnectionGuard>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Self {
        Self { inner, guard, permit, commit_observations: Vec::new() }
    }

    /// 长期 owner 已持有连接时，不再重复增加普通循环计量。
    pub(crate) fn borrowed(inner: Transaction<'connection, DB>) -> Self {
        Self::new(inner, None, None)
    }

    /// 登记一项提交后的计量。可重试事务每次尝试都是新的守卫，因此重跑、回滚与提交失败都不计，
    /// 确认提交的那一次恰好计一次。不随保存点回滚撤销，不得在保存点内登记。
    pub(crate) fn observe_after_commit(
        &mut self,
        observation: impl FnOnce() + Send + Sync + 'static,
    ) {
        self.commit_observations.push(Box::new(observation));
    }

    /// 原样提交；守卫覆盖 await、取消和错误映射前的 SQLSTATE 投影。
    pub async fn commit(self) -> Result<(), sqlx::Error> {
        let Self { inner, guard, permit, commit_observations } = self;
        let result = inner.commit().await;
        if let Err(error) = &result {
            super::observe_sql_error(error, DatabaseConflictSite::Unknown);
        }
        drop(guard);
        drop(permit);
        if result.is_ok() {
            for observation in commit_observations {
                observation();
            }
        }
        result
    }

    /// 原样回滚；只有调用方收到成功才算已确认回滚。
    pub async fn rollback(self) -> Result<(), sqlx::Error> {
        let Self { inner, guard, permit, commit_observations } = self;
        drop(commit_observations);
        let result = inner.rollback().await;
        drop(guard);
        drop(permit);
        result
    }
}

impl<DB: Database> Deref for TrackedTransaction<'_, DB> {
    type Target = DB::Connection;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<DB: Database> DerefMut for TrackedTransaction<'_, DB> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}
