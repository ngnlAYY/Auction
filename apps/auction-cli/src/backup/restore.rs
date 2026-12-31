//! 单事务恢复：只恢复到 manifest 对应的同名空库（零其他连接、可写主节点、无用户对象）。
//! 空库与零连接检查只是时点预检，不阻止普通客户端重连；操作者须将客户端阻断保持到 pg_restore 完成。
//! 不建库、不删库、不终止他人连接。

use std::path::Path;

use anyhow::Context;
use auction_process::TerminationShield;
use auction_storage::PostgresRecoveryPreflight;
use auction_time::Timestamp;

use super::{libpq::Libpq, verify_pair};
use crate::app::{print_json, progress};
use crate::cli::MaintenanceArgs;
use crate::config_dir::ConfigDir;
use crate::support::files;

const RECEIPT_FORMAT: &str = "auction-postgres-restore.v1";

pub(super) struct Options<'a> {
    pub(super) config_dir: &'a ConfigDir,
    pub(super) owner_secrets: &'a Path,
    pub(super) manifest: &'a Path,
    pub(super) database: &'a str,
    pub(super) dry_run: bool,
    pub(super) receipt: Option<&'a Path>,
    pub(super) maintenance: &'a MaintenanceArgs,
}

pub(super) async fn run(options: Options<'_>) -> anyhow::Result<()> {
    if let Some(receipt) = options.receipt {
        files::require_private_target(receipt)?;
    }
    let verified = verify_pair(options.manifest, options.database).await?;
    verified.require_supported_schema()?;
    let guard =
        crate::service::acquire_maintenance(options.config_dir, options.maintenance).await?;
    let config = options.config_dir.load_worker()?;
    // pg_restore 需要 DDL 与对象所有权；恢复必须用迁移 owner，服务账号没有这些权限。
    let owner = crate::database::load_owner_secrets(options.owner_secrets)?;
    let owner_target = crate::database::require_owner_target(&config, &owner)?;
    if owner_target.database != options.database {
        anyhow::bail!("--database 与迁移 owner 凭据中的数据库名不一致");
    }
    let environment = Libpq::from_url(
        owner.database_url(),
        options.database,
        config.database_profiles.mode,
        auction_storage::DatabaseConnectionPurpose::CliRestore,
    )?;

    let store = crate::database::connect_url(
        &config,
        owner.database_url(),
        auction_storage::DatabaseConnectionPurpose::CliRestore,
    )
    .await?;
    let result = crate::database::preflight(&store, options.database).await;
    // 自身连接必须先关闭，否则 pg_restore 阶段会多出一个非外部客户端的会话。
    store.postgres_pool().close().await;
    require_empty_target(&result?)?;

    if options.dry_run {
        return print_json(&serde_json::json!({
            "outcome": "dry_run", "guard": guard.mode, "database": options.database,
            "archive": verified.archive, "schema_version": verified.manifest.schema_version,
            "scope_evidence_present": verified.scope.is_some(),
        }));
    }
    let receipt = options.receipt.context("实际恢复必须提供 --receipt")?;
    // 首次校验的匿名快照已不再使用：先释放，二次校验期间临时目录只需容纳一份 archive。
    drop(verified.archive_file);
    // 空库检查与恢复之间重新校验恢复点，拒绝被替换或改写的 archive/manifest。
    let current = verify_pair(options.manifest, options.database).await?;
    if current.manifest_sha256 != verified.manifest_sha256 {
        anyhow::bail!("备份 manifest 在预检期间发生变化，已停止恢复");
    }
    // 破坏性操作必须有回执：从发出 pg_restore 到回执写出为止屏蔽终止信号。终端 Ctrl-C 仍会送达
    // 同进程组的 pg_restore，单事务恢复由此回滚。
    let _shield = TerminationShield::engage(|signal| {
        progress(format_args!("收到 {signal}：恢复已开始，将继续执行到写出回执"));
    })
    .context("无法在恢复前屏蔽终止信号，未开始恢复")?;
    progress(format_args!("pg_restore → {}", options.database));
    environment
        .restore(options.database, &current.archive_file)
        .await
        .context("恢复失败；单事务恢复应已整体回滚，请用 db preflight 复核目标仍为空库")?;

    // pg_restore 一经提交，目标库即被不可逆覆盖；此后任何校验失败都必须留下失败回执，
    // 让运维持有持久记录知道目标库被留在什么状态（破坏性操作必须有回执）。
    let mut stage = "reconnect";
    let verification = async {
        let store = crate::database::connect_url(
            &config,
            owner.database_url(),
            auction_storage::DatabaseConnectionPurpose::CliRestore,
        )
        .await
        .context("恢复已提交，但重新连接校验失败")?;
        stage = "preflight";
        let restored = crate::database::preflight(&store, options.database).await;
        let restored = restored.context("恢复已提交，但读取恢复后的 schema 失败；保持停机")?;
        stage = "schema_identity";
        let migration = restored
            .migration
            .as_ref()
            .filter(|migration| {
                restored.schema_identity_present
                    && migration.latest_version == current.manifest.schema_version
            })
            .context("恢复已提交，但 schema 身份或迁移历史与备份不一致；保持停机并人工核对")?;
        let (latest_version, migration_current) = (migration.latest_version, migration.current);
        // 恢复使用 --no-owner --no-privileges，对象 ACL 与默认权限都不在 dump 中。运行账号
        // 授权函数本身是备份对象：备份若包含最小权限迁移，它就在 dump 里。以函数是否存在
        // 为准重放，而不是硬编码迁移号（迁移号归 auction-storage 所有，重编号或拆分后不能
        // 静默跳过重放，否则恢复“成功”但三角色全部无权限）。
        stage = "runtime_privileges";
        let present = auction_storage::runtime_privileges_present(store.postgres_pool())
            .await
            .context("恢复已提交，但无法确认运行账号授权函数；保持停机并人工核对")?;
        let runtime_privileges_applied = if present {
            auction_storage::apply_runtime_privileges(store.postgres_pool())
                .await
                .context("恢复已提交，但重放运行账号最小权限失败；保持停机并人工核对")?;
            true
        } else {
            false
        };
        store.postgres_pool().close().await;
        Ok::<_, anyhow::Error>((latest_version, migration_current, runtime_privileges_applied))
    }
    .await;
    let (latest_version, migration_current, runtime_privileges_applied) = match verification {
        Ok(verified) => verified,
        Err(error) => {
            let payload = serde_json::json!({
                "format": RECEIPT_FORMAT,
                "outcome": "failed",
                "failed_at": Timestamp::now(),
                "database": options.database,
                "archive_file_name": current.manifest.archive_file_name,
                "archive_sha256": current.manifest.archive_sha256,
                "manifest_sha256": current.manifest_sha256,
                "stage": stage,
                "error": format!("{error:#}"),
            });
            match serde_json::to_vec_pretty(&payload) {
                Ok(bytes) => {
                    if let Err(write_error) = files::write_private(receipt, &bytes) {
                        progress(format_args!("恢复失败后写失败回执也失败：{write_error:#}"));
                    }
                }
                Err(write_error) => {
                    progress(format_args!("恢复失败后序列化失败回执也失败：{write_error:#}"));
                }
            }
            return Err(error);
        }
    };
    let payload = serde_json::json!({
        "format": RECEIPT_FORMAT,
        "restored_at": Timestamp::now(),
        "database": options.database,
        "archive_file_name": current.manifest.archive_file_name,
        "archive_sha256": current.manifest.archive_sha256,
        "manifest_sha256": current.manifest_sha256,
        "schema_version": latest_version,
        "single_transaction": true,
        "ownership_restored": false,
        "privileges_restored": runtime_privileges_applied,
        "runtime_privileges_applied": runtime_privileges_applied,
        // 数据库恢复不落盘配置/诊断/回执；范围证据另用 backup scope-extract 核对。
        "scope_evidence_present": verified.scope.is_some(),
    });
    files::write_private(receipt, &serde_json::to_vec_pretty(&payload)?)
        .context("恢复已完成，但回执写入失败")?;
    print_json(&serde_json::json!({
        "outcome": "restored", "guard": guard.mode, "database": options.database,
        "schema_version": latest_version, "receipt": receipt,
        "runtime_privileges_applied": runtime_privileges_applied,
        "next_step": if migration_current {
            "auction-cli service start --owner-secrets <file>"
        } else {
            "auction-cli db migrate --owner-secrets <file>"
        },
    }))
}

fn require_empty_target(preflight: &PostgresRecoveryPreflight) -> anyhow::Result<()> {
    if !preflight.restore_write_possible {
        anyhow::bail!("恢复目标是只读节点或处于 recovery");
    }
    if preflight.active_other_sessions != 0 {
        anyhow::bail!(
            "恢复目标仍有 {} 个其他连接；先停止全部角色与客户端",
            preflight.active_other_sessions
        );
    }
    if !preflight.restore_preflight_passed {
        anyhow::bail!(
            "恢复目标不是空库（用户对象 {}，schema 身份 {}，迁移历史 {}）；可用 db rebuild --mode empty-for-restore 准备空库",
            preflight.user_object_count,
            preflight.schema_identity_present,
            preflight.migration_history_present
        );
    }
    Ok(())
}
