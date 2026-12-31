//! 数据库之外的恢复范围：运行配置、加密邮件诊断证据与部署回执。
//!
//! 内容一律先打包成单一明文临时文件，再用 age 公钥加密为 `<archive>.scope.bundle.age`；
//! 明文在封存后立即删除。同目录的 `<archive>.scope.json` 只记录摘要、规模与相对路径，
//! 本身不含秘密，可随异机副本一起上传。

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::Context;
use auction_config::AppConfig;
use auction_time::Timestamp;
use serde::{Deserialize, Serialize};

use self::temporary::{
    PlaintextGuard, ScopePairTemps, discard_abandoned_plaintexts, remove_if_present,
};
use crate::support::digest::{sha256_bytes, sha256_file, sha256_reader};
use crate::support::files::{self, FileIdentity, is_not_found};

mod bundle;
mod collect;
mod crypto;
pub(crate) mod extract;
mod sidecar;
mod temporary;

pub(crate) use sidecar::{ScopeSidecar, bundle_file_name, sidecar_file_name};

/// 范围锁文件名固定为 `.<archive>.scope.lock`，由保留清理在 archive 淘汰后删除。
const SCOPE_LOCK_SUFFIX: &str = ".scope.lock";

/// 写入备份回执的范围投影；只含摘要与规模，可在后续异机阶段核对原文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopeSummary {
    pub(crate) sidecar_file_name: String,
    pub(crate) sidecar_sha256: String,
    pub(crate) sidecar_identity: FileIdentity,
    pub(crate) bundle_file_name: String,
    pub(crate) bundle_sha256: String,
    pub(crate) bundle_identity: FileIdentity,
    pub(crate) plaintext_sha256: String,
    pub(crate) plaintext_bytes: u64,
    pub(crate) files_count: u64,
}

pub(crate) struct VerifiedScope {
    pub(crate) sidecar: ScopeSidecar,
    pub(crate) sidecar_path: PathBuf,
    pub(crate) sidecar_sha256: String,
    pub(crate) bundle_path: PathBuf,
}

impl VerifiedScope {
    /// verify 输出的公开投影；不含来源绝对路径或文件内容。
    pub(crate) fn projection(&self) -> serde_json::Value {
        serde_json::json!({
            "sidecar": self.sidecar_path,
            "bundle_sha256": self.sidecar.bundle_sha256,
            "bundle_bytes": self.sidecar.bundle_bytes,
            "files_count": self.sidecar.files_count,
            "sources": sidecar::kinds(&self.sidecar.sources),
        })
    }
}

/// 按配置收集并加密范围证据；范围关闭或没有来源时返回 None。
pub(crate) async fn create(
    config: &AppConfig,
    archive: &Path,
) -> anyhow::Result<Option<ScopeSummary>> {
    let Some(plan) = collect::plan(config)? else {
        return Ok(None);
    };
    let archive_name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .context("备份范围要求 archive 使用 UTF-8 文件名")?
        .to_owned();
    let output_dir = archive.parent().context("备份 archive 缺少父目录")?.to_path_buf();
    let recipient = config.backup.offsite.age_recipient.clone();
    if recipient.is_empty() {
        anyhow::bail!("启用备份范围时必须配置 [backup.offsite].age_recipient");
    }
    let recipient_sha256 = sha256_bytes(recipient.as_bytes());
    let lock_path = output_dir.join(format!(".{archive_name}{SCOPE_LOCK_SUFFIX}"));
    let _scope_lock = files::lock_file(&lock_path, "同一备份范围正在生成或恢复")?;
    discard_abandoned_plaintexts(&output_dir, SCOPE_LOCK_SUFFIX);
    if let Some(summary) =
        recover_scope_pair(&output_dir, archive, &archive_name, &recipient_sha256).await?
    {
        return Ok(Some(summary));
    }
    crate::support::process::age_version().await?;
    let plaintext = output_dir.join(format!(".{archive_name}.scope.partial"));
    let plaintext_for_task = plaintext.clone();
    let (collected, digest, mut guard) = tokio::task::spawn_blocking(move || {
        let collected = collect::collect(&plan)?;
        let mut file = files::create_private(&plaintext_for_task)
            .with_context(|| format!("创建范围暂存文件失败：{}", plaintext_for_task.display()))?;
        // 只有本次成功创建后才武装清理，失败时不得删除他人预置的同名文件。
        let guard = PlaintextGuard::new(plaintext_for_task);
        let digest = {
            let mut writer = std::io::BufWriter::new(&mut file);
            let digest = bundle::write(&mut writer, &collected.artifacts)?;
            std::io::Write::flush(&mut writer).context("同步范围暂存文件失败")?;
            digest
        };
        file.sync_all().context("同步范围暂存文件失败")?;
        Ok::<_, anyhow::Error>((collected, digest, guard))
    })
    .await
    .context("后台收集并打包备份范围失败")??;
    let sidecar_path = output_dir.join(sidecar::sidecar_file_name(&archive_name));
    let pair_id = uuid::Uuid::new_v4();
    let bundle_temporary =
        output_dir.join(format!(".{archive_name}.scope.bundle.{pair_id}.partial"));
    let sidecar_temporary = output_dir.join(format!(".{archive_name}.scope.{pair_id}.partial"));
    let mut pair_guard = ScopePairTemps::new(bundle_temporary.clone(), sidecar_temporary.clone());

    crypto::seal_file(&plaintext, &bundle_temporary, &recipient).await?;
    guard.remove()?;
    let bundle_sha256 = sha256_file(&bundle_temporary).await?;
    let bundle_metadata = files::open_regular(&bundle_temporary)?.metadata()?;
    let bundle_name = sidecar::bundle_file_name(&archive_name);
    let bundle_path = output_dir.join(&bundle_name);
    let listed = digest.entries.len().min(sidecar::MAX_LISTED_FILES);
    let sidecar = sidecar::ScopeSidecar {
        format: sidecar::FORMAT.to_owned(),
        created_at: Timestamp::now(),
        age_recipient_sha256: sha256_bytes(recipient.as_bytes()),
        bundle_file_name: bundle_name,
        bundle_sha256: bundle_sha256.clone(),
        bundle_bytes: bundle_metadata.len(),
        plaintext_sha256: digest.sha256.clone(),
        plaintext_bytes: digest.bytes,
        files_count: digest.entries.len() as u64,
        sources: collected.summaries,
        files: digest.entries[..listed].to_vec(),
        files_truncated: listed < digest.entries.len(),
    };
    let sidecar_bytes = sidecar.to_bytes()?;
    files::write_private(&sidecar_temporary, &sidecar_bytes)?;
    let _staged_bundle = open_staged_pair(&bundle_temporary, &bundle_path, "密文")?;
    let _staged_sidecar = files::open_private_regular(&sidecar_temporary)?;

    // The staged sidecar is durable before publishing the bundle. A retry can finish this pair
    // if the process stops between either final hard-link publication.
    pair_guard.preserve();
    fs::hard_link(&bundle_temporary, &bundle_path)
        .with_context(|| format!("发布备份范围密文失败：{}", bundle_path.display()))?;
    files::sync_parent(&bundle_path)?;
    fs::hard_link(&sidecar_temporary, &sidecar_path)
        .with_context(|| format!("发布备份范围 sidecar 失败：{}", sidecar_path.display()))?;
    files::sync_parent(&sidecar_path)?;
    pair_guard.cleanup()?;
    let sidecar_metadata = files::open_regular(&sidecar_path)?.metadata()?;
    let bundle_metadata = files::open_regular(&bundle_path)?.metadata()?;
    Ok(Some(ScopeSummary {
        sidecar_file_name: sidecar::sidecar_file_name(&archive_name),
        sidecar_sha256: sha256_bytes(&sidecar_bytes),
        sidecar_identity: FileIdentity::of(&sidecar_metadata),
        bundle_file_name: sidecar.bundle_file_name,
        bundle_sha256,
        bundle_identity: FileIdentity::of(&bundle_metadata),
        plaintext_sha256: sidecar.plaintext_sha256,
        plaintext_bytes: sidecar.plaintext_bytes,
        files_count: sidecar.files_count,
    }))
}

fn path_exists(path: &Path) -> anyhow::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("检查范围路径失败：{}", path.display())),
    }
}

/// 打开发布前的暂存文件：须为单链接，或与已发布文件同一 inode 的第二个硬链接。`label`
/// 只用于错误文案，自带与中文之间所需的空格。
fn open_staged_pair(path: &Path, published: &Path, label: &str) -> anyhow::Result<std::fs::File> {
    let file = files::open_regular(path)?;
    let metadata = file.metadata().with_context(|| format!("读取备份范围暂存{label}元数据失败"))?;
    validate_scope_file_metadata(&metadata, path)?;
    match metadata.nlink() {
        1 => {}
        2 => {
            let published_file = files::open_regular(published)?;
            let published_metadata = published_file
                .metadata()
                .with_context(|| format!("读取已发布备份范围{label}元数据失败"))?;
            validate_scope_file_metadata(&published_metadata, published)?;
            if published_metadata.nlink() != 2
                || metadata.dev() != published_metadata.dev()
                || metadata.ino() != published_metadata.ino()
            {
                anyhow::bail!("备份范围暂存{label}的第二个硬链接不匹配：{}", path.display());
            }
        }
        _ => anyhow::bail!("备份范围暂存{label}必须是单链接或配对发布的硬链接：{}", path.display()),
    }
    Ok(file)
}

fn validate_scope_file_metadata(metadata: &std::fs::Metadata, path: &Path) -> anyhow::Result<()> {
    if !metadata.is_file()
        || metadata.uid() != files::effective_uid()
        || metadata.mode() & 0o7777 != 0o600
    {
        anyhow::bail!("备份范围文件必须归当前账号所有且权限为 0600：{}", path.display());
    }
    Ok(())
}

async fn recover_scope_pair(
    output_dir: &Path,
    archive: &Path,
    archive_name: &str,
    recipient_sha256: &str,
) -> anyhow::Result<Option<ScopeSummary>> {
    let existing = scope_summary(archive, archive_name, recipient_sha256).await;
    if let Ok(Some(summary)) = &existing {
        return Ok(Some(summary.clone()));
    }
    let output_dir = output_dir.to_path_buf();
    let blocking_archive_name = archive_name.to_owned();
    let blocking_recipient_sha256 = recipient_sha256.to_owned();
    let recovered = tokio::task::spawn_blocking(move || {
        recover_scope_pair_blocking(&output_dir, &blocking_archive_name, &blocking_recipient_sha256)
    })
    .await
    .context("后台恢复备份范围暂存文件失败")??;
    if !recovered {
        return match existing {
            Ok(_) => Ok(None),
            // 发布配对与清理暂存之间崩溃时已发布密文仍带第二个硬链接，普通核验会先失败；
            // 恢复可能只清掉了多余硬链接，因此无候选恢复时再核验一次，仍失败才返回原错误。
            Err(error) => match scope_summary(archive, archive_name, recipient_sha256).await {
                Ok(Some(summary)) => Ok(Some(summary)),
                Ok(None) => Err(error),
                Err(recovered_error) => Err(recovered_error),
            },
        };
    }
    let summary = scope_summary(archive, archive_name, recipient_sha256)
        .await?
        .context("备份范围暂存对已发布，但无法核验最终文件对")?;
    Ok(Some(summary))
}

fn recover_scope_pair_blocking(
    output_dir: &Path,
    archive_name: &str,
    recipient_sha256: &str,
) -> anyhow::Result<bool> {
    let sidecar_path = output_dir.join(sidecar::sidecar_file_name(archive_name));
    let bundle_path = output_dir.join(sidecar::bundle_file_name(archive_name));
    let prefix = format!(".{archive_name}.scope.");
    // 崩溃遗留的 `.scope.partial` 明文没有配对 sidecar，无法续用；按临时文件策略核验后删除，
    // 否则之后每次 create 都会因同名文件失败关闭，明文也会一直留在磁盘上。
    let stale_plaintext = output_dir.join(format!(".{archive_name}.scope.partial"));
    if path_exists(&stale_plaintext)? {
        let metadata = files::open_regular(&stale_plaintext)?
            .metadata()
            .context("读取备份范围明文暂存元数据失败")?;
        validate_scope_file_metadata(&metadata, &stale_plaintext)?;
        remove_if_present(&stale_plaintext)?;
        files::sync_parent(&stale_plaintext)?;
    }
    let mut candidates = Vec::new();
    let mut orphan_bundles = Vec::new();
    for entry in fs::read_dir(output_dir).context("枚举备份范围暂存文件失败")? {
        let entry = entry.context("读取备份范围暂存目录项失败")?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name
            .strip_prefix(&format!(".{archive_name}.scope.bundle."))
            .and_then(|name| name.strip_suffix(".partial"))
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
            .is_some()
        {
            orphan_bundles.push(output_dir.join(name));
            continue;
        }
        let Some(id) = name
            .strip_prefix(&prefix)
            .and_then(|name| name.strip_suffix(".partial"))
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
        else {
            continue;
        };
        candidates.push((id, output_dir.join(name)));
    }

    let mut valid_candidates = Vec::new();
    for (id, temporary_sidecar) in candidates {
        let temporary_bundle =
            output_dir.join(format!(".{archive_name}.scope.bundle.{id}.partial"));
        let candidate = (|| -> anyhow::Result<_> {
            let (record, _) = sidecar::read_staged(&temporary_sidecar, &sidecar_path)?;
            let expected_bundle = record.validate(&sidecar_path, archive_name)?;
            if record.age_recipient_sha256 != recipient_sha256 {
                anyhow::bail!("待恢复的备份范围 sidecar 与当前 age 收件人不一致");
            }
            match open_staged_pair(&temporary_bundle, &bundle_path, "密文") {
                Ok(_) => {}
                Err(error) if is_not_found(&error) => {}
                Err(error) => return Err(error),
            }
            Ok((temporary_sidecar.clone(), temporary_bundle, record, expected_bundle))
        })();
        match candidate {
            Ok(candidate) => valid_candidates.push(candidate),
            Err(error) if is_not_found(&error) => {
                match files::open_private_regular(&temporary_sidecar) {
                    Ok(_) => remove_if_present(&temporary_sidecar)?,
                    Err(error) if is_not_found(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    for (temporary_sidecar, temporary_bundle, record, expected_bundle) in valid_candidates {
        if !path_exists(&bundle_path)? {
            if !path_exists(&temporary_bundle)? {
                files::open_private_regular(&temporary_sidecar)?;
                remove_if_present(&temporary_sidecar)?;
                continue;
            }
            let _staged_bundle = open_staged_pair(&temporary_bundle, &bundle_path, "密文")?;
            fs::hard_link(&temporary_bundle, &bundle_path)
                .with_context(|| format!("恢复备份范围密文失败：{}", bundle_path.display()))?;
            files::sync_parent(&bundle_path)?;
        }
        let bundle_file = files::open_regular(&expected_bundle)?;
        let metadata = bundle_file.metadata()?;
        validate_scope_file_metadata(&metadata, &expected_bundle)?;
        if metadata.nlink() == 2 {
            let _staged_bundle = open_staged_pair(&temporary_bundle, &bundle_path, "密文")?;
        } else if metadata.nlink() != 1 {
            anyhow::bail!("待恢复的备份范围密文链接数无效：{}", expected_bundle.display());
        }
        let (sha256, bytes) = sha256_reader(bundle_file).with_context(|| {
            format!("读取待恢复的备份范围密文失败：{}", expected_bundle.display())
        })?;
        if metadata.len() != record.bundle_bytes
            || bytes != record.bundle_bytes
            || sha256 != record.bundle_sha256
        {
            anyhow::bail!("待恢复的备份范围密文与 sidecar 不一致：{}", expected_bundle.display());
        }
        let staged_sidecar = open_staged_pair(&temporary_sidecar, &sidecar_path, " sidecar ")?;
        // 目标已存在只有在它就是本暂存文件的第二个硬链接时才算发布过；否则失败关闭并保留暂存证据。
        let published = staged_sidecar.metadata()?.nlink() == 2;
        if let Err(error) = fs::hard_link(&temporary_sidecar, &sidecar_path)
            && !(published && error.kind() == std::io::ErrorKind::AlreadyExists)
        {
            return Err(error)
                .with_context(|| format!("恢复备份范围 sidecar 失败：{}", sidecar_path.display()));
        }
        files::sync_parent(&sidecar_path)?;
        remove_if_present(&temporary_sidecar)?;
        remove_if_present(&temporary_bundle)?;
        return Ok(true);
    }

    for orphan in orphan_bundles {
        match open_staged_pair(&orphan, &bundle_path, "密文") {
            Ok(_) => remove_if_present(&orphan)?,
            Err(error) if is_not_found(&error) => {}
            Err(error) => return Err(error),
        }
    }
    if path_exists(&bundle_path)? {
        // 不能先用 open_private_regular：它把 nlink != 1 直接报成“私有文件…”并提前失败，
        // 掩盖这里要区分的“孤立暂存密文仍是配对发布的硬链接”。显式核对属主/权限后再判断链接数。
        let metadata = files::open_regular(&bundle_path)?.metadata()?;
        validate_scope_file_metadata(&metadata, &bundle_path)?;
        if metadata.nlink() != 1 {
            anyhow::bail!("未配对的备份范围密文不是单链接临时文件：{}", bundle_path.display());
        }
        // sidecar 存在说明这不是孤立暂存，而是无法通过核验的已发布配对；删除密文会破坏
        // 最后的证据，交给调用方保留原核验错误并停止，不在这里删除。
        if path_exists(&sidecar_path)? {
            return Ok(false);
        }
        remove_if_present(&bundle_path)?;
        files::sync_parent(&bundle_path)?;
    }
    Ok(false)
}

async fn scope_summary(
    archive: &Path,
    archive_name: &str,
    recipient_sha256: &str,
) -> anyhow::Result<Option<ScopeSummary>> {
    let Some(verified) = verify(archive, archive_name).await? else {
        return Ok(None);
    };
    if verified.sidecar.age_recipient_sha256 != recipient_sha256 {
        anyhow::bail!("已有备份范围与当前 age 收件人不一致");
    }
    let sidecar_metadata = files::open_regular(&verified.sidecar_path)?.metadata()?;
    let bundle_metadata = files::open_regular(&verified.bundle_path)?.metadata()?;
    Ok(Some(ScopeSummary {
        sidecar_file_name: sidecar::sidecar_file_name(archive_name),
        sidecar_sha256: verified.sidecar_sha256,
        sidecar_identity: FileIdentity::of(&sidecar_metadata),
        bundle_file_name: verified.sidecar.bundle_file_name.clone(),
        bundle_sha256: verified.sidecar.bundle_sha256.clone(),
        bundle_identity: FileIdentity::of(&bundle_metadata),
        plaintext_sha256: verified.sidecar.plaintext_sha256.clone(),
        plaintext_bytes: verified.sidecar.plaintext_bytes,
        files_count: verified.sidecar.files_count,
    }))
}

/// 离线校验：sidecar 字段闭集、配对名称、密文字节数与 SHA-256；不解密，不读取内容。
pub(crate) async fn verify(
    archive: &Path,
    archive_file_name: &str,
) -> anyhow::Result<Option<VerifiedScope>> {
    let sidecar_path = archive.with_file_name(sidecar::sidecar_file_name(archive_file_name));
    let (sidecar, sidecar_sha256) = match sidecar::read(&sidecar_path) {
        Ok(pair) => pair,
        Err(error) if is_not_found(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let bundle_path = sidecar.validate(&sidecar_path, archive_file_name)?;
    // 大小与摘要在同一个已校验的描述符上取得：按路径重新打开会重新解析祖先，目录项在两次
    // 打开之间被替换时会用另一份字节的摘要通过校验。
    let bundle_file = crypto::open_plain(&bundle_path)?;
    let metadata = bundle_file.metadata().context("读取范围文件元数据失败")?;
    if metadata.len() != sidecar.bundle_bytes {
        anyhow::bail!("备份范围密文大小与 sidecar 不一致：{}", bundle_path.display());
    }
    let (actual_sha256, read_bytes) = sha256_reader(&bundle_file)
        .with_context(|| format!("读取备份范围密文失败：{}", bundle_path.display()))?;
    if read_bytes != sidecar.bundle_bytes || actual_sha256 != sidecar.bundle_sha256 {
        anyhow::bail!("备份范围密文 SHA-256 与 sidecar 不一致：{}", bundle_path.display());
    }
    Ok(Some(VerifiedScope { sidecar, sidecar_path, sidecar_sha256, bundle_path }))
}

/// 输出目录中的范围证据文件（sidecar、密文字节与常驻锁）不属于调度备份的目录项。
/// 保留清理必须按同一口径跳过它们，否则每次运行都会把自己的 sidecar/bundle/锁记成
/// `not_a_completed_scheduled_backup`，且 `skipped_count` 随历史运行无界增长。
pub(crate) fn is_scope_artifact_name(name: &str) -> bool {
    name.ends_with(sidecar::SIDECAR_SUFFIX)
        || name.ends_with(sidecar::BUNDLE_SUFFIX)
        || (name.starts_with('.') && name.ends_with(SCOPE_LOCK_SUFFIX))
}

/// 锁文件名对应的 archive 名；不是范围锁时返回 None。
pub(crate) fn scope_lock_archive(name: &str) -> Option<&str> {
    name.strip_prefix('.')?.strip_suffix(SCOPE_LOCK_SUFFIX).filter(|archive| !archive.is_empty())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        path::{Path, PathBuf},
    };

    use auction_time::Timestamp;

    use super::{
        collect::{self, Plan, SourceKind, SourceSpec},
        sidecar::{self, ScopeSidecar},
        verify,
    };
    use crate::support::digest::{sha256_bytes, sha256_file};
    use crate::support::files;
    use crate::support::temp_root::TempRoot;

    fn create_file(tree: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = tree.join(name);
        if let Some(parent) = path.parent() {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(parent).expect("子目录");
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .expect("文件");
        std::io::Write::write_all(&mut file, bytes).expect("写入");
        path
    }

    fn write_private_file(tree: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = tree.join(name);
        files::write_private(&path, bytes).expect("私有文件");
        path
    }

    fn summary(kind: SourceKind, files: u64, bytes: u64) -> collect::SourceSummary {
        collect::SourceSummary {
            kind,
            present: true,
            files,
            bytes,
            root_sha256: Some("e".repeat(64)),
        }
    }

    fn sidecar(bundle_path: &Path, bundle_bytes: u64) -> ScopeSidecar {
        let sha256 = file_sha256(bundle_path);
        ScopeSidecar {
            format: sidecar::FORMAT.to_owned(),
            created_at: Timestamp::now(),
            age_recipient_sha256: "a".repeat(64),
            bundle_file_name: sidecar::bundle_file_name("scheduled.dump"),
            bundle_sha256: sha256,
            bundle_bytes,
            plaintext_sha256: "b".repeat(64),
            plaintext_bytes: bundle_bytes - 1,
            files_count: 0,
            sources: vec![summary(SourceKind::RuntimeConfig, 0, 0)],
            files: Vec::new(),
            files_truncated: false,
        }
    }

    fn file_sha256(path: &Path) -> String {
        sha256_bytes(&fs::read(path).expect("读取"))
    }

    #[test]
    fn inclusion_covers_all_three_sources_without_absolute_paths() {
        let tree = TempRoot::new("scope-mod-include", 0o700);
        let role = create_file(&tree, "config/worker.toml", b"db = 1");
        let common = create_file(&tree, "config/common.toml", b"log = 2");
        create_file(&tree, "mail/a.json", b"header\nciphertext");
        create_file(&tree, "mail/nested/b.json", b"header\nciphertext");
        create_file(&tree, "receipts/deploy.json", b"{\"version\":1}");
        let plan = Plan {
            sources: vec![
                SourceSpec::Files { kind: SourceKind::RuntimeConfig, paths: vec![common, role] },
                SourceSpec::Directory {
                    kind: SourceKind::MailDiagnostics,
                    root: tree.0.join("mail"),
                    missing_ok: false,
                },
                SourceSpec::Directory {
                    kind: SourceKind::DeploymentReceipts,
                    root: tree.0.join("receipts"),
                    missing_ok: false,
                },
            ],
            max_files: 16,
            maximum_total_bytes: 1024 * 1024,
        };
        let collected = collect::collect(&plan).expect("收集");
        let paths: Vec<_> =
            collected.artifacts.iter().map(|artifact| artifact.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "runtime_config/common.toml",
                "runtime_config/worker.toml",
                "mail_diagnostics/a.json",
                "mail_diagnostics/nested/b.json",
                "deployment_receipts/deploy.json",
            ]
        );
        assert_eq!(collected.summaries.len(), 3);
        assert!(collected.summaries.iter().all(|source| source.present));
        assert!(
            collected
                .summaries
                .iter()
                .all(|source| source.root_sha256.is_none()
                    || source.kind != SourceKind::RuntimeConfig)
        );
        let bytes = serde_json::to_string(&collected.summaries).expect("序列化");
        assert!(!bytes.contains(&tree.0.to_string_lossy().to_string()));
        assert!(!bytes.contains("db = 1"));
    }

    fn tool_available(name: &str) -> bool {
        std::process::Command::new(name)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    #[tokio::test]
    async fn age_roundtrip_uses_private_output_and_rejects_wrong_identity() {
        if !tool_available("age") || !tool_available("age-keygen") {
            eprintln!("跳过：本机没有 age/age-keygen");
            return;
        }
        let tree = TempRoot::new("scope-mod-age", 0o700);
        let identity = tree.0.join("identity.txt");
        let generated = std::process::Command::new("age-keygen")
            .arg("--output")
            .arg(&identity)
            .output()
            .expect("age-keygen");
        assert!(generated.status.success(), "age-keygen 失败");
        std::fs::set_permissions(&identity, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .expect("权限");
        let public = String::from_utf8_lossy(&generated.stderr);
        let recipient = public
            .split_whitespace()
            .find(|token| token.starts_with("age1"))
            .expect("公钥")
            .to_owned();

        let plaintext = create_file(&tree, "bundle.plain", b"{\"secret\":\"do-not-leak\"}");
        let sealed = tree.0.join("bundle.age");
        super::crypto::seal_file(&plaintext, &sealed, &recipient).await.expect("加密");
        let ciphertext = fs::read(&sealed).expect("读取密文");
        assert!(!ciphertext.windows(10).any(|window| window == b"do-not-leak"));
        // 输出目录里不能留下明文暂存。
        assert!(!tree.0.join(".bundle.age.partial").exists());

        let decrypted = write_private_file(&tree, "bundle.decrypted", b"");
        let output = fs::OpenOptions::new().write(true).open(&decrypted).expect("打开私有输出");
        super::extract::decrypt_to_file(&identity, &sealed, &output).await.expect("解密");
        assert_eq!(fs::read(&decrypted).expect("读取"), b"{\"secret\":\"do-not-leak\"}");

        // 用另一把私钥不能解开，且不能留下部分输出。
        let other = tree.0.join("other.txt");
        std::process::Command::new("age-keygen")
            .arg("--output")
            .arg(&other)
            .output()
            .expect("age-keygen");
        std::fs::set_permissions(&other, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .expect("权限");
        let wrong = write_private_file(&tree, "wrong.decrypted", b"");
        let output = fs::OpenOptions::new().write(true).open(&wrong).expect("打开私有输出");
        assert!(super::extract::decrypt_to_file(&other, &sealed, &output).await.is_err());
        assert_eq!(output.metadata().expect("读取输出大小").len(), 0);
    }

    // 定时备份超时会在 age 运行中丢弃 future；半成品密文不能留在输出目录。
    #[tokio::test]
    async fn cancelled_seal_removes_partial_ciphertext() {
        if !tool_available("age") || !tool_available("age-keygen") {
            eprintln!("跳过：本机没有 age/age-keygen");
            return;
        }
        let tree = TempRoot::new("scope-mod-cancel", 0o700);
        let generated = std::process::Command::new("age-keygen")
            .arg("--output")
            .arg(tree.0.join("identity.txt"))
            .output()
            .expect("age-keygen");
        assert!(generated.status.success(), "age-keygen 失败");
        let public = String::from_utf8_lossy(&generated.stderr);
        let recipient =
            public.split_whitespace().find(|token| token.starts_with("age1")).expect("公钥");

        // 输入用写端不关闭的 FIFO，使 age 写出部分密文后停在读取上。
        let fifo = tree.0.join("input.fifo");
        let fifo_c =
            std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(fifo.as_os_str()))
                .expect("FIFO 路径");
        // SAFETY: 传入以 NUL 结尾的有效路径，调用不保留该指针。
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0, "创建 FIFO");
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let writer_path = fifo.clone();
        std::thread::spawn(move || {
            let mut writer = fs::OpenOptions::new().write(true).open(writer_path).expect("写端");
            // 读端随 age 被杀而关闭时写入报错属于预期；随后阻塞到用例结束，写端一直不关闭。
            if std::io::Write::write_all(&mut writer, &vec![0_u8; 200_000]).is_ok() {
                hold.recv().ok();
            }
        });

        let sealed = tree.0.join("bundle.age");
        let partial = tree.0.join(".bundle.age.partial");
        let appeared = async {
            while !partial.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            result = super::crypto::seal_file(&fifo, &sealed, recipient) => {
                panic!("写端未关闭时不应结束：{result:?}");
            }
            result = tokio::time::timeout(std::time::Duration::from_secs(10), appeared) => {
                result.expect("age 应已创建临时密文");
            }
        }
        assert!(!partial.exists(), "取消后不得留下半成品密文");
        assert!(!sealed.exists());
        drop(release);
    }

    #[tokio::test]
    async fn verify_accepts_matching_pair_and_rejects_tampering() {
        let tree = TempRoot::new("scope-mod-verify", 0o700);
        let archive = create_file(&tree, "scheduled.dump", b"dump");
        let bundle = create_file(&tree, "scheduled.dump.scope.bundle.age", b"age-ciphertext-bytes");
        let bundle_bytes = fs::metadata(&bundle).expect("元数据").len();
        let record = sidecar(&bundle, bundle_bytes);
        let sidecar_path = write_private_file(
            &tree,
            "scheduled.dump.scope.json",
            &record.to_bytes().expect("序列化"),
        );
        let verified = verify(&archive, "scheduled.dump").await.expect("校验").expect("存在");
        assert_eq!(verified.sidecar_sha256, sha256_file(&sidecar_path).await.expect("摘要"));
        assert_eq!(verified.bundle_path, bundle);

        // 篡改 sidecar 摘要后必须失败，不能只因为文件名配对就通过。
        let mut tampered = record.clone();
        tampered.bundle_sha256 = "f".repeat(64);
        fs::remove_file(&sidecar_path).expect("删除");
        write_private_file(
            &tree,
            "scheduled.dump.scope.json",
            &tampered.to_bytes().expect("序列化"),
        );
        assert!(verify(&archive, "scheduled.dump").await.is_err());

        // 恢复正确 sidecar、改写密文后同样必须失败。
        fs::remove_file(&sidecar_path).expect("删除");
        write_private_file(&tree, "scheduled.dump.scope.json", &record.to_bytes().expect("序列化"));
        let mut file =
            fs::OpenOptions::new().write(true).truncate(true).open(&bundle).expect("打开");
        std::io::Write::write_all(&mut file, b"age-ciphertext-bytez").expect("改写");
        assert!(verify(&archive, "scheduled.dump").await.is_err());

        // 没有 sidecar 的旧恢复点按无范围处理。
        fs::remove_file(&sidecar_path).expect("删除");
        assert!(verify(&archive, "scheduled.dump").await.expect("校验").is_none());
    }

    #[test]
    fn runtime_config_sources_accept_managed_0640_files() {
        let tree = TempRoot::new("scope-mod-modes", 0o700);
        let role = create_file(&tree, "config/worker.toml", b"db = 1");
        fs::set_permissions(&role, fs::Permissions::from_mode(0o640)).expect("权限");
        let plan = Plan {
            sources: vec![SourceSpec::Files {
                kind: SourceKind::RuntimeConfig,
                paths: vec![role.clone()],
            }],
            max_files: 4,
            maximum_total_bytes: 1024 * 1024,
        };
        let collected = collect::collect(&plan).expect("0640 是受管运行配置的标准权限");
        assert_eq!(collected.artifacts.len(), 1);
        // group 可写仍属不安全来源，不能因为放宽到 0640 而放过。
        fs::set_permissions(&role, fs::Permissions::from_mode(0o660)).expect("权限");
        assert!(collect::collect(&plan).is_err());
    }

    #[test]
    fn abandoned_plaintexts_of_other_archives_are_discarded() {
        let tree = TempRoot::new("scope-mod-abandoned", 0o700);
        let abandoned = write_private_file(&tree, ".old.dump.scope.partial", b"secret");
        let running = write_private_file(&tree, ".busy.dump.scope.partial", b"secret");
        let pair = write_private_file(
            &tree,
            ".old.dump.scope.11111111-1111-4111-8111-111111111111.partial",
            b"{}",
        );
        let _lock = files::lock_file(&tree.0.join(".busy.dump.scope.lock"), "占用").expect("持锁");
        super::temporary::discard_abandoned_plaintexts(&tree.0, super::SCOPE_LOCK_SUFFIX);
        assert!(!abandoned.exists());
        assert!(running.exists(), "生成方仍持锁时保留");
        assert!(pair.exists(), "配对暂存由同名恢复处理");
    }

    #[tokio::test]
    async fn recovery_keeps_staged_evidence_when_another_sidecar_is_published() {
        let tree = TempRoot::new("scope-mod-foreign-sidecar", 0o700);
        let archive = create_file(&tree, "scheduled.dump", b"dump");
        let bytes = b"age-ciphertext-bytes";
        let id = "11111111-1111-4111-8111-111111111111";
        let bundle_temporary =
            write_private_file(&tree, &format!(".scheduled.dump.scope.bundle.{id}.partial"), bytes);
        let record = sidecar(&bundle_temporary, bytes.len() as u64);
        let sidecar_temporary = write_private_file(
            &tree,
            &format!(".scheduled.dump.scope.{id}.partial"),
            &record.to_bytes().expect("序列化"),
        );
        write_private_file(&tree, &sidecar::sidecar_file_name("scheduled.dump"), b"{}");
        let recovered = super::recover_scope_pair(
            &tree.0,
            &archive,
            "scheduled.dump",
            &record.age_recipient_sha256,
        )
        .await;
        assert!(recovered.is_err());
        assert!(sidecar_temporary.exists(), "不得删除唯一有效的暂存 sidecar");
        assert!(bundle_temporary.exists(), "不得删除暂存密文");
    }

    #[tokio::test]
    async fn recovery_finishes_pair_published_before_cleanup() {
        let tree = TempRoot::new("scope-mod-publish-crash", 0o700);
        let archive = create_file(&tree, "scheduled.dump", b"dump");
        let bundle_bytes = b"age-ciphertext-bytes";
        let id = "11111111-1111-4111-8111-111111111111";
        let bundle_temporary = write_private_file(
            &tree,
            &format!(".scheduled.dump.scope.bundle.{id}.partial"),
            bundle_bytes,
        );
        let bundle_path = tree.0.join(sidecar::bundle_file_name("scheduled.dump"));
        fs::hard_link(&bundle_temporary, &bundle_path).expect("发布密文");
        let record = sidecar(&bundle_path, bundle_bytes.len() as u64);
        let sidecar_temporary = write_private_file(
            &tree,
            &format!(".scheduled.dump.scope.{id}.partial"),
            &record.to_bytes().expect("序列化"),
        );
        let sidecar_path = tree.0.join(sidecar::sidecar_file_name("scheduled.dump"));
        fs::hard_link(&sidecar_temporary, &sidecar_path).expect("发布 sidecar");

        // 崩溃现场：两个已发布文件都仍带着未清理的第二个硬链接。
        let summary = super::recover_scope_pair(
            &tree.0,
            &archive,
            "scheduled.dump",
            &record.age_recipient_sha256,
        )
        .await
        .expect("恢复")
        .expect("已发布配对");
        assert_eq!(summary.bundle_sha256, record.bundle_sha256);
        assert!(!bundle_temporary.exists(), "恢复后不得留下暂存密文");
        assert!(!sidecar_temporary.exists(), "恢复后不得留下暂存 sidecar");
    }
}
