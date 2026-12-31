//! 部署回执：分体部署每次 `service start/restart` 与 `deploy`/`rollback` 的结果写入状态目录
//! `<state-dir>/receipts/`，由 `auction-cli service receipt list/show` 查询，并作为
//! `[backup.scope].deployment_receipts_dir` 的来源随备份归档。回执只追加，不参与启停决策，也
//! 没有独立状态机。读写都经调用方以描述符固定的部署状态目录（持锁时取得，查询时只读打开），
//! 状态目录与祖先的信任口径见 `service::DeploymentState`。

use std::{os::fd::AsRawFd, path::Path};

use anyhow::Context;
use auction_time::Timestamp;

use crate::cli::{ReceiptArgs, ReceiptCommand};
use crate::support::files::PrivateDirectory;
use crate::support::{digest, files, text};

mod deploy;
mod model;
mod store;

#[cfg(test)]
pub(crate) use deploy::LegacyDeployRecord;
pub(crate) use deploy::{
    CliIdentity, DeployRecord, DeploySection, RoleIdentity, SourceVerification,
};
#[cfg(test)]
pub(crate) use model::LEGACY_FORMAT;
pub(crate) use model::{
    Action, Artifact, DeploymentReceipt, MAX_FAILURE_CHARS, MigrationRecord, Outcome,
    validate_actor, validate_backup_id,
};
pub(crate) use store::{append, list, list_matching, read, receipts_dir};

/// 一次部署调用的回执上下文；显式参数优先于进程环境。
pub(crate) struct ReceiptContext {
    actor: String,
    actor_uid: u32,
    backup_id: Option<String>,
}

impl ReceiptContext {
    pub(crate) fn resolve(backup_id: Option<&str>, actor: Option<&str>) -> anyhow::Result<Self> {
        let actor = match actor {
            Some(value) => {
                validate_actor(value)?;
                value.to_owned()
            }
            None => environment_actor(),
        };
        let backup_id = match backup_id {
            Some(value) => {
                validate_backup_id(value)?;
                Some(value.to_owned())
            }
            None => None,
        };
        Ok(Self { actor, actor_uid: files::effective_uid(), backup_id })
    }

    /// deploy 在停机备份发布后才能确定恢复点标识；回执仍只写一次。
    pub(crate) fn set_backup_id(&mut self, backup_id: Option<&str>) -> anyhow::Result<()> {
        if let Some(backup_id) = backup_id {
            validate_backup_id(backup_id)?;
        }
        self.backup_id = backup_id.map(str::to_owned);
        Ok(())
    }
}

/// 依次尝试 `SUDO_USER`、`USER`、`LOGNAME`；都无法解析时退化为有效 UID。
fn environment_actor() -> String {
    for key in ["SUDO_USER", "USER", "LOGNAME"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if validate_actor(value).is_ok() {
                return value.to_owned();
            }
        }
    }
    format!("uid:{}", files::effective_uid())
}

/// 生成并追加一条回执；返回已发布的事实供调用方在 stdout 中回显标识。
#[expect(
    clippy::too_many_arguments,
    reason = "回执字段逐项来自调用方，结构体包装只会复制同一组字段"
)]
pub(crate) fn record(
    state: &PrivateDirectory,
    action: Action,
    outcome: Outcome,
    started_at: Timestamp,
    context: &ReceiptContext,
    migration: Option<MigrationRecord>,
    artifacts: Vec<Artifact>,
    failure: Option<String>,
) -> anyhow::Result<DeploymentReceipt> {
    let receipt = DeploymentReceipt {
        format: model::FORMAT.to_owned(),
        receipt_id: uuid::Uuid::new_v4(),
        action,
        outcome,
        started_at,
        // 系统时钟可能在操作期间回拨；回执不能因此写不出来。
        finished_at: Timestamp::now().max(started_at),
        actor: context.actor.clone(),
        actor_uid: context.actor_uid,
        backup_id: context.backup_id.clone(),
        migration,
        artifacts,
        failure,
        deploy: None,
    };
    append(state, &receipt)?;
    Ok(receipt)
}

/// `deploy`/`rollback` 回执：追加同一格式，额外以 v2 deploy 段分开记录角色制品身份、安装目录
/// CLI 身份、观测数据库版本与演练、备份、回滚证据。
///
/// `receipt_id` 由调用方在保留旧程序前分配，并与 `RollbackRecord::deploy_receipt_id`
/// 保持同一标识；`rollback` 依赖该字段按原标识读回部署回执。
#[expect(
    clippy::too_many_arguments,
    reason = "回执字段逐项来自调用方，结构体包装只会复制同一组字段"
)]
pub(crate) fn record_deploy(
    state: &PrivateDirectory,
    receipt_id: uuid::Uuid,
    action: Action,
    outcome: Outcome,
    started_at: Timestamp,
    context: &ReceiptContext,
    migration: Option<MigrationRecord>,
    artifacts: Vec<Artifact>,
    deploy: DeployRecord,
    failure: Option<String>,
) -> anyhow::Result<DeploymentReceipt> {
    if receipt_id.is_nil() {
        anyhow::bail!("部署回执标识不能是 nil UUID");
    }
    let receipt = DeploymentReceipt {
        format: model::FORMAT.to_owned(),
        receipt_id,
        action,
        outcome,
        started_at,
        // 系统时钟可能在操作期间回拨；回执不能因此写不出来。
        finished_at: Timestamp::now().max(started_at),
        actor: context.actor.clone(),
        actor_uid: context.actor_uid,
        backup_id: context.backup_id.clone(),
        migration,
        artifacts,
        failure,
        deploy: Some(DeploySection::Current(deploy)),
    };
    append(state, &receipt)?;
    Ok(receipt)
}

/// 失败摘要只保留单行有限文本，不持久化完整错误链。
pub(crate) fn failure_text(error: &anyhow::Error) -> String {
    text::error_summary(error, MAX_FAILURE_CHARS).unwrap_or_else(|| "部署操作失败".to_owned())
}

/// 以运行中进程的 `/proc/<pid>/exe` 描述符计算程序摘要；路径不可读时仍记录角色，
/// 但摘要与字节数为 null，不能把未核实的程序身份写成已验证。摘要计算在阻塞线程池执行，
/// CLI 的单线程运行时不会被大程序的读取阻塞。
pub(crate) async fn artifact_from_process(role: &str, pid: u32) -> Artifact {
    let mut artifact = Artifact::role(role).unwrap_or_else(|_| Artifact {
        role: role.to_owned(),
        path: None,
        sha256: None,
        bytes: None,
    });
    if pid == 0 {
        return artifact;
    }
    let executable = format!("/proc/{pid}/exe");
    let Ok(file) = std::fs::File::open(&executable) else {
        return artifact;
    };
    let descriptor = format!("/proc/self/fd/{}", file.as_raw_fd());
    let Ok(path) = std::fs::read_link(&descriptor) else {
        return artifact;
    };
    let Some(path) = path.to_str().map(|path| path.trim_end_matches(" (deleted)").to_owned())
    else {
        return artifact;
    };
    let Ok(digested) = tokio::task::spawn_blocking(move || digest::sha256_reader(file)).await
    else {
        return artifact;
    };
    let Ok((sha256, bytes)) = digested else {
        return artifact;
    };
    artifact.path = Some(path);
    artifact.sha256 = Some(sha256);
    artifact.bytes = Some(bytes);
    artifact
}

/// 只读查询：不取部署锁、不连接数据库、不创建或修改任何目录；状态目录与祖先按持锁时同一口径
/// 核对，不可信时失败关闭，目录不存在表示还没有回执。
pub(crate) fn query(state_dir: &Path, args: ReceiptArgs) -> anyhow::Result<()> {
    let state = PrivateDirectory::open_trusted(state_dir, false).context("部署状态目录不可信")?;
    match args.command {
        ReceiptCommand::List { limit } => {
            let receipts = match &state {
                Some(state) => list(state, usize::try_from(limit)?)?,
                None => Vec::new(),
            };
            crate::app::print_json(&serde_json::json!({
                "directory": receipts_dir(state_dir),
                "count": receipts.len(),
                "receipts": receipts,
            }))
        }
        ReceiptCommand::Show { receipt_id } => {
            let receipt_id =
                uuid::Uuid::parse_str(&receipt_id).context("receipt_id 必须是 UUID 文本")?;
            let state =
                state.with_context(|| format!("没有部署状态目录：{}", state_dir.display()))?;
            crate::app::print_json(&read(&state, receipt_id)?)
        }
    }
}

#[cfg(test)]
mod tests {

    use auction_time::Timestamp;

    use super::{
        Action, Outcome, ReceiptContext, failure_text,
        model::{Artifact, MigrationRecord},
        query, record,
    };
    use crate::cli::{ReceiptArgs, ReceiptCommand};
    use crate::support::files::PrivateDirectory;
    use crate::support::temp_root::TempRoot;

    struct Fixture {
        root: TempRoot,
    }

    impl Fixture {
        fn new() -> Self {
            let root = TempRoot::new("deployment-receipt-context", 0o700);
            Self { root }
        }
    }

    #[test]
    fn record_then_query_round_trips() {
        let fixture = Fixture::new();
        // 还没有状态目录时，查询只读、返回空列表，不创建目录。
        let missing = fixture.root.join("missing");
        query(&missing, ReceiptArgs { command: ReceiptCommand::List { limit: 10 } })
            .expect("没有状态目录时列表为空");
        assert!(!missing.exists());

        let state = PrivateDirectory::open_trusted(&fixture.root, false)
            .expect("固定状态目录")
            .expect("状态目录存在");
        let context = ReceiptContext::resolve(Some("backup-1"), Some("operator")).expect("上下文");
        let receipt = record(
            &state,
            Action::Restart,
            Outcome::Succeeded,
            Timestamp::now(),
            &context,
            Some(MigrationRecord {
                before_version: 95,
                after_version: 96,
                expected_version: 96,
                applied: 1,
            }),
            vec![Artifact {
                role: "public".to_owned(),
                path: Some("/opt/auction/bin/auction-public-api".to_owned()),
                sha256: Some("b".repeat(64)),
                bytes: Some(2048),
            }],
            None,
        )
        .expect("写入回执");
        assert_eq!(receipt.actor, "operator");
        assert_eq!(receipt.actor_uid, crate::support::files::effective_uid());
        assert_eq!(receipt.backup_id.as_deref(), Some("backup-1"));

        query(&fixture.root, ReceiptArgs { command: ReceiptCommand::List { limit: 10 } })
            .expect("列出回执");
        query(
            &fixture.root,
            ReceiptArgs {
                command: ReceiptCommand::Show { receipt_id: receipt.receipt_id.to_string() },
            },
        )
        .expect("显示回执");
    }

    /// 操作期间时钟回拨时回执仍能写出，完成时刻不早于开始时刻。
    #[test]
    fn record_survives_a_clock_step_backwards() {
        let fixture = Fixture::new();
        let state = PrivateDirectory::open_trusted(&fixture.root, false)
            .expect("固定状态目录")
            .expect("状态目录存在");
        let context = ReceiptContext::resolve(None, Some("operator")).expect("上下文");
        let started_at = Timestamp::now() + auction_time::TimeDelta::hours(1);
        let receipt = record(
            &state,
            Action::Start,
            Outcome::Succeeded,
            started_at,
            &context,
            None,
            Vec::new(),
            None,
        )
        .expect("写入回执");
        assert_eq!(receipt.finished_at, started_at);
    }

    #[test]
    fn context_rejects_invalid_explicit_values() {
        assert!(ReceiptContext::resolve(Some(""), None).is_err());
        assert!(ReceiptContext::resolve(None, Some("bad\nactor")).is_err());
    }

    #[test]
    fn failure_text_is_single_line_and_bounded() {
        let error = anyhow::anyhow!("first line\nsecond\u{0} line");
        let text = failure_text(&error);
        assert!(!text.contains('\n'));
        assert!(!text.contains('\u{0}'));
        assert!(text.len() <= super::MAX_FAILURE_CHARS);
        assert_eq!(failure_text(&anyhow::anyhow!("")), "部署操作失败");
    }
}
