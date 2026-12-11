//! 状态锁内的待上传检查点和只追加完成事实；不修改任何已发布的运行终态回执。

use anyhow::Context;
use auction_config::BackupOffsiteConfig;
use uuid::Uuid;

use super::super::{journal::Journal, model::RunReceipt};
use super::model::{COMPLETED_FORMAT, CompletedRun, Pending};
use crate::support::digest::sha256_bytes;
use crate::support::files::{FileIdentity, PrivateDirectory};

pub(super) struct State {
    pub pending: PrivateDirectory,
    pub completed: PrivateDirectory,
    pub months: PrivateDirectory,
}

impl State {
    pub fn open(journal: &Journal) -> anyhow::Result<Self> {
        let root = journal.state.child("offsite")?;
        Ok(Self {
            pending: root.child("pending")?,
            completed: root.child("completed")?,
            months: root.child("months")?,
        })
    }

    pub fn save(&self, pending: &Pending) -> anyhow::Result<()> {
        self.pending.write(&name(pending.run_id), &serde_json::to_vec_pretty(pending)?, true)
    }

    pub fn finish(&self, completed: &CompletedRun) -> anyhow::Result<()> {
        let file = name(completed.run_id);
        let bytes = serde_json::to_vec_pretty(completed)?;
        match self.completed.read(&file) {
            Ok(existing) if existing == bytes => Ok(()),
            Ok(_) => anyhow::bail!("本地副本完成事实冲突"),
            Err(error) if missing(&error) => self.completed.write(&file, &bytes, false),
            Err(error) => Err(error),
        }
    }

    pub fn remove_pending(&self, run_id: Uuid) -> anyhow::Result<()> {
        let file = name(run_id);
        // 幂等：完成事实先于待上传项删除发布，进程在两步之间崩溃或状态目录被手工清理时，
        // 条目缺失就是已达到的目标状态，不能让整次运行因此永久失败。
        let file_handle = match self.pending.open(&file) {
            Ok(file) => file,
            Err(error) if missing(&error) => return Ok(()),
            Err(error) => return Err(error),
        };
        let identity = FileIdentity::of(&file_handle.metadata()?);
        match self.pending.remove(&file, identity) {
            Ok(()) => Ok(()),
            Err(error) if missing(&error) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

pub(super) fn destination(config: &BackupOffsiteConfig) -> anyhow::Result<String> {
    Ok(sha256_bytes(&serde_json::to_vec(&(
        config.endpoint.trim_end_matches('/'),
        &config.bucket,
        &config.prefix,
        &config.age_recipient,
    ))?))
}

pub(super) fn name(run_id: Uuid) -> String {
    format!("{run_id}.json")
}

pub(super) fn missing(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

pub(in crate::backup::scheduled) fn completed_for(
    journal: &Journal,
    receipt: &RunReceipt,
) -> anyhow::Result<bool> {
    // 只读判定：不要走 `PrivateDirectory::prepare`（会 mkdirat/fsync/校验祖先）。经已固定的
    // state 描述符取子目录，目录缺失等同于没有完成事实，避免每轮清理都付一次写路径开销。
    let Some(offsite) = journal.state.open_child("offsite", false)? else {
        return Ok(false);
    };
    let Some(directory) = offsite.open_child("completed", false)? else {
        return Ok(false);
    };
    let bytes = match directory.read(&name(receipt.run_id)) {
        Ok(bytes) => bytes,
        Err(error) if missing(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    let completed: CompletedRun = serde_json::from_slice(&bytes).context("本地副本完成事实无效")?;
    Ok(completed.format == COMPLETED_FORMAT
        && completed.run_id == receipt.run_id
        && completed.output_dir == receipt.output_dir
        && completed.database_name_sha256 == receipt.database_name_sha256
        && receipt.archive.as_ref().is_some_and(|archive| {
            archive.verified && archive.manifest_sha256 == completed.manifest_sha256
        })
        && completed.offsite.enabled
        && completed.offsite.daily.is_some())
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use anyhow::Context;
    use auction_config::BackupOffsiteConfig;
    use uuid::Uuid;

    use super::{State, destination, missing, name};
    use crate::backup::scheduled::offsite::model::{COMPLETED_FORMAT, CompletedRun, OffsiteRecord};
    use crate::support::files::PrivateDirectory;
    use crate::support::temp_root::TempRoot;

    fn state(root: &TempRoot) -> State {
        let base = PrivateDirectory::open_trusted(root.path(), false).expect("固定").expect("存在");
        State {
            pending: base.child("pending").expect("pending"),
            completed: base.child("completed").expect("completed"),
            months: base.child("months").expect("months"),
        }
    }

    fn completed(run_id: Uuid, manifest_sha256: &str) -> CompletedRun {
        CompletedRun {
            format: COMPLETED_FORMAT.to_owned(),
            run_id,
            output_dir: "/var/backups/auction/a".into(),
            database_name_sha256: "d".repeat(64),
            manifest_sha256: manifest_sha256.to_owned(),
            offsite: OffsiteRecord::default(),
        }
    }

    // 完成事实只追加：同字节重放幂等，同 run 不同内容冲突而不改写（不变量 8）。
    #[test]
    fn finish_is_idempotent_and_rejects_conflicting_facts() {
        let root = TempRoot::new("offsite-state", 0o700);
        let state = state(&root);
        let run_id = Uuid::new_v4();
        state.finish(&completed(run_id, &"a".repeat(64))).expect("首次写入");
        state.finish(&completed(run_id, &"a".repeat(64))).expect("同字节重放");
        let error = state.finish(&completed(run_id, &"b".repeat(64))).expect_err("冲突");
        assert!(error.to_string().contains("冲突"), "{error:#}");
        let kept = state.completed.read(&name(run_id)).expect("读取");
        assert!(String::from_utf8(kept).expect("utf8").contains(&"a".repeat(64)), "原事实不被改写");
    }

    // 待上传项删除幂等：缺失即目标状态，不能让整次运行永久失败。
    #[test]
    fn remove_pending_is_idempotent() {
        let root = TempRoot::new("offsite-state", 0o700);
        let state = state(&root);
        let run_id = Uuid::new_v4();
        state.remove_pending(run_id).expect("缺失视为已完成");
        state.pending.write(&name(run_id), b"{}", true).expect("写入");
        state.remove_pending(run_id).expect("删除");
        assert!(state.pending.read(&name(run_id)).is_err());
        state.remove_pending(run_id).expect("再次删除");
    }

    // 目的地摘要稳定，忽略 endpoint 尾斜杠，且任一目的地字段变化都改变摘要（防止串用旧目的地的检查点）。
    #[test]
    fn destination_digest_is_stable_and_binds_every_field() {
        let base = BackupOffsiteConfig {
            enabled: true,
            age_recipient: "age1x".to_owned(),
            endpoint: "https://r2.example/".to_owned(),
            bucket: "bucket".to_owned(),
            prefix: "p".to_owned(),
        };
        let digest = destination(&base).expect("摘要");
        assert_eq!(digest, destination(&base).expect("摘要"));
        let slashless =
            BackupOffsiteConfig { endpoint: "https://r2.example".to_owned(), ..base.clone() };
        assert_eq!(digest, destination(&slashless).expect("摘要"));
        let changed = [
            BackupOffsiteConfig { endpoint: "https://other.example".to_owned(), ..base.clone() },
            BackupOffsiteConfig { bucket: "b2".to_owned(), ..base.clone() },
            BackupOffsiteConfig { prefix: "q".to_owned(), ..base.clone() },
            BackupOffsiteConfig { age_recipient: "age1y".to_owned(), ..base },
        ];
        for (index, config) in changed.iter().enumerate() {
            assert_ne!(digest, destination(config).expect("摘要"), "第 {index} 个变体");
        }
    }

    #[test]
    fn missing_only_matches_not_found_in_the_error_chain() {
        let not_found = anyhow::Error::new(Error::from(ErrorKind::NotFound)).context("读取失败");
        assert!(missing(&not_found));
        let denied: anyhow::Result<()> =
            Err(Error::from(ErrorKind::PermissionDenied)).context("读取失败");
        assert!(!missing(&denied.expect_err("权限")));
    }
}
