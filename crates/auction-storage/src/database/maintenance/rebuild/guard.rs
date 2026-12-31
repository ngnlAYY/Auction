//! 持有集群级 advisory lock 的重建会话守卫。

use sqlx::{AssertSqlSafe, PgConnection};

use super::{
    catalog::{collect_state, configure_session, query_error, require_safe_preflight},
    model::{
        PostgresRebuildError, PostgresRebuildPreflight, PostgresRebuildResult,
        TargetDatabaseDefinition,
    },
    sql::{create_database_sql, validate_database_name},
};
use crate::database::quote_identifier;

pub(crate) const DATABASE_ADVISORY_LOCK_PREFIX: &str = "auction-postgres-database:";

/// 持有集群级 advisory lock 的破坏性重建会话。
/// guard 存活期间同一数据库的其他 Auction 重建命令不能越过预检；外部管理员仍须遵守同一维护窗口，
/// advisory lock 不能替代部署停机和权限隔离。
pub struct PostgresDatabaseRebuildGuard {
    /// 破坏性序列可能被移入独立任务；只有任务完成并交回连接后才恢复。
    connection: Option<PgConnection>,
    preflight: PostgresRebuildPreflight,
    definition: TargetDatabaseDefinition,
}

impl PostgresDatabaseRebuildGuard {
    /// 连接固定的 postgres 维护库、取得 advisory lock，并完成不修改目标库的严格预检。
    pub async fn connect(
        maintenance_database_url: &str,
        confirmed_database_name: &str,
        profile: crate::DatabaseConnectionProfile,
    ) -> Result<Self, PostgresRebuildError> {
        validate_database_name(confirmed_database_name)?;
        if matches!(confirmed_database_name, "postgres" | "template0" | "template1") {
            return Err(PostgresRebuildError::ProtectedDatabase);
        }

        let mut connection = profile
            .connect(maintenance_database_url)
            .await
            .map_err(PostgresRebuildError::Connect)?;
        configure_session(&mut connection).await?;
        let advisory_lock_acquired = sqlx::query_scalar::<_, bool>(
            "SELECT pg_try_advisory_lock(hashtextextended($1 || $2, 0))",
        )
        .bind(DATABASE_ADVISORY_LOCK_PREFIX)
        .bind(confirmed_database_name)
        .fetch_one(&mut connection)
        .await
        .map_err(|source| query_error("advisory_lock", source))?;
        if !advisory_lock_acquired {
            return Err(PostgresRebuildError::UnsafePreflight {
                reason: "another Auction rebuild command holds the database advisory lock",
            });
        }

        let collected =
            collect_state(&mut connection, confirmed_database_name, advisory_lock_acquired).await?;
        require_safe_preflight(&collected.preflight)?;
        Ok(Self {
            connection: Some(connection),
            preflight: collected.preflight,
            definition: collected.definition,
        })
    }

    /// 返回已持锁的只读预检证据。
    pub const fn preflight(&self) -> &PostgresRebuildPreflight {
        &self.preflight
    }

    /// 删除已确认目标并以相同 owner、编码、locale provider、tablespace 和连接上限创建空库。
    /// DROP/CREATE DATABASE 都不能放入事务；调用方必须检查错误中的 database_dropped/
    /// database_recreated，并保持全部应用角色停止直到完成后置验证。
    pub async fn recreate_empty(&mut self) -> Result<PostgresRebuildResult, PostgresRebuildError> {
        let Some(connection) = self.connection.as_mut() else {
            return Err(PostgresRebuildError::Interrupted {
                stage: "guard_connection",
                database_dropped: None,
                database_recreated: None,
            });
        };
        let current = collect_state(connection, &self.preflight.target_database_name, true).await?;
        require_safe_preflight(&current.preflight)?;
        if current.definition != self.definition
            || current.preflight.target_database_oid != self.preflight.target_database_oid
            || current.preflight.target_owner != self.preflight.target_owner
        {
            return Err(PostgresRebuildError::UnsafePreflight {
                reason: "target database identity changed after the initial rebuild preflight",
            });
        }

        let create_sql = create_database_sql(
            &self.preflight.target_database_name,
            &self.preflight.target_owner,
            &self.definition,
        )?;
        let database_identifier = quote_identifier(&self.preflight.target_database_name);
        let drop_sql = format!("DROP DATABASE {database_identifier} WITH (FORCE)");
        let disallow_sql =
            format!("ALTER DATABASE {database_identifier} WITH ALLOW_CONNECTIONS false");
        // 失败路径会尽力恢复 ALLOW_CONNECTIONS；进程在禁用准入与 DROP 之间被杀时，目标库
        // 保持数据完整但拒绝新连接，须由维护人员显式恢复后再重试重建。
        let allow_sql = format!("ALTER DATABASE {database_identifier} WITH ALLOW_CONNECTIONS true");
        let target_database_name = self.preflight.target_database_name.clone();
        // DROP/CREATE DATABASE 要等检查点落盘，慢盘上可能超过预检会话的语句超时；中途取消会
        // 留下结果未知甚至无效的库，因此进入破坏性序列前放宽本会话的上限，锁等待上限不变。
        sqlx::query("SET statement_timeout = '10min'")
            .execute(&mut *connection)
            .await
            .map_err(|source| query_error("destructive_statement_timeout", source))?;
        // DROP/CREATE 在独立任务内执行：调用方取消 recreate_empty 不会在 DROP 完成后、
        // CREATE 完成前停下并释放连接；任务继续完成破坏性序列后才交付结果。
        let Some(mut connection) = self.connection.take() else {
            return Err(PostgresRebuildError::Interrupted {
                stage: "guard_connection",
                database_dropped: None,
                database_recreated: None,
            });
        };
        let (connection, destructive) = tokio::task::spawn(async move {
            // 先关闭新连接准入，再核对既有会话；预检的 active_sessions==0 不是原子保证。
            if let Err(source) = sqlx::query(AssertSqlSafe(disallow_sql))
                .execute(&mut connection)
                .await
            {
                // ALTER 可能已提交而回包丢失：同样尽力恢复准入，恢复失败会记告警。
                restore_connections(&mut connection, allow_sql).await;
                return (
                    connection,
                    Err(PostgresRebuildError::Mutation {
                        stage: "disallow_target_connections",
                        database_dropped: Some(false),
                        database_recreated: Some(false),
                        source,
                    }),
                );
            }
            let connected: Result<i64, sqlx::Error> = sqlx::query_scalar(
                "SELECT count(*) FROM pg_catalog.pg_stat_activity
                 WHERE datname = $1 AND pid <> pg_backend_pid()",
            )
            .bind(&target_database_name)
            .fetch_one(&mut connection)
            .await;
            match connected {
                Ok(0) => {}
                Ok(_) => {
                    restore_connections(&mut connection, allow_sql).await;
                    return (
                        connection,
                        Err(PostgresRebuildError::UnsafePreflight {
                            reason: "target database accepted a session after the rebuild preflight",
                        }),
                    );
                }
                Err(source) => {
                    restore_connections(&mut connection, allow_sql).await;
                    return (
                        connection,
                        Err(PostgresRebuildError::Mutation {
                            stage: "verify_target_connections_closed",
                            database_dropped: Some(false),
                            database_recreated: Some(false),
                            source,
                        }),
                    );
                }
            }
            if let Err(source) = sqlx::query(AssertSqlSafe(drop_sql))
                .execute(&mut connection)
                .await
            {
                restore_connections(&mut connection, allow_sql).await;
                return (
                    connection,
                    Err(PostgresRebuildError::Mutation {
                        stage: "drop_database",
                        // 响应丢失时 DROP 可能已经提交；此处没有独立 catalog 证明，必须保留未知结果。
                        database_dropped: None,
                        database_recreated: Some(false),
                        source,
                    }),
                );
            }
            let created = sqlx::query(AssertSqlSafe(create_sql))
                .execute(&mut connection)
                .await
                .map_err(|source| PostgresRebuildError::Mutation {
                    stage: "create_database",
                    database_dropped: Some(true),
                    database_recreated: None,
                    source,
                });
            (connection, created.map(|_| ()))
        })
        .await
        .map_err(|error| {
            tracing::warn!(
                panicked = error.is_panic(),
                cancelled = error.is_cancelled(),
                "重建的删除或创建数据库任务中断，目标库状态未知"
            );
            PostgresRebuildError::Interrupted {
                stage: "drop_or_create_database",
                database_dropped: None,
                database_recreated: None,
            }
        })?;
        self.connection = Some(connection);
        destructive?;

        let Some(connection) = self.connection.as_mut() else {
            return Err(PostgresRebuildError::Interrupted {
                stage: "verify_recreated_database",
                database_dropped: Some(true),
                database_recreated: None,
            });
        };
        let recreated = collect_state(connection, &self.preflight.target_database_name, true)
            .await
            .map_err(|error| match error {
                PostgresRebuildError::Query { source, .. } => PostgresRebuildError::Mutation {
                    stage: "verify_recreated_database",
                    database_dropped: Some(true),
                    database_recreated: Some(true),
                    source,
                },
                _ => PostgresRebuildError::Postcondition { stage: "verify_recreated_database" },
            })?;
        if recreated.preflight.target_database_oid == self.preflight.target_database_oid
            || recreated.preflight.target_owner != self.preflight.target_owner
            || recreated.definition != self.definition
            || recreated.preflight.active_target_sessions != 0
        {
            return Err(PostgresRebuildError::Postcondition {
                stage: "verify_recreated_database_identity",
            });
        }

        Ok(PostgresRebuildResult {
            database_name: self.preflight.target_database_name.clone(),
            database_owner: self.preflight.target_owner.clone(),
            previous_database_oid: self.preflight.target_database_oid,
            new_database_oid: recreated.preflight.target_database_oid,
            encoding: recreated.preflight.target_encoding,
            locale_provider: recreated.preflight.target_locale_provider,
            tablespace: recreated.preflight.target_tablespace,
            connection_limit: recreated.preflight.target_connection_limit,
            template_database: "template0",
            forced_drop: true,
        })
    }
}

/// 失败路径尽力恢复目标库的连接准入；恢复失败时目标库仍拒绝新连接，只记安全投影供人工恢复。
async fn restore_connections(connection: &mut PgConnection, allow_sql: String) {
    if let Err(error) = sqlx::query(AssertSqlSafe(allow_sql)).execute(connection).await {
        crate::database::log_discarded_sql_error(
            &error,
            "rebuild_allow_connections",
            "重建失败后恢复目标库连接准入失败，目标库可能仍拒绝新连接",
        );
    }
}
