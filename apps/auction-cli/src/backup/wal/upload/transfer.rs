//! 目标存储、单段与基础备份上传、回执写入与本地清理。

use std::{
    fs,
    io::{Seek, SeekFrom},
    path::Path,
};

use anyhow::Context;
use auction_config::AppConfig;
use auction_integrations::{BackupObject, R2BackupStore};

use super::BASE_UPLOAD_FORMAT;
use super::report::{BaseObject, BaseReport, BaseUploadRecord, BaseUploaded, Failed, Report};
use crate::backup::wal::model::manifest::{
    BaseReceipt, BaseStaged, Retention, Staged, WalUploadReceipt,
};
use crate::backup::wal::model::{
    BASE_RECEIPT_FORMAT, BASE_RECEIPT_SUFFIX, base_receipt_path, wal_upload_path,
    wal_upload_retention_plan,
};
use crate::backup::wal::staging::{replace_staged_file, temp_path};
use crate::support::digest::sha256_reader;
use crate::support::files;

/// WAL 上传证据的权限：上传器以 auction 运行、PostgreSQL archive_command 以 postgres 运行，
/// 证据不含秘密，必须让 archive 账号可读，否则重试时 classify 会因权限失败而阻塞 pg_wal。
const WAL_UPLOAD_RECEIPT_MODE: u32 = 0o644;
/// 基础备份上传证据只供上传器复用，与暂存密文同为组可读。
const BASE_RECEIPT_MODE: u32 = 0o640;

/// 基础备份上传证据的目标身份；只含 endpoint、bucket 与前缀，不含任何凭据。
pub(super) fn base_destination(config: &AppConfig, base_prefix: &str) -> String {
    destination_identity(
        &config.backup.offsite.endpoint,
        &config.backup.offsite.bucket,
        base_prefix,
    )
}

pub(super) fn destination_identity(endpoint: &str, bucket: &str, base_prefix: &str) -> String {
    // 使用非控制字符分隔，避免证据校验把合法身份误判为损坏。
    format!("{}\u{241f}{bucket}\u{241f}{base_prefix}", endpoint.trim_end_matches('/'))
}

pub(super) fn store(config: &AppConfig) -> anyhow::Result<R2BackupStore> {
    let offsite = &config.backup.offsite;
    Ok(R2BackupStore::new(
        &offsite.endpoint,
        &offsite.bucket,
        config.backup_r2_access_key_id().context("缺少 R2 access key")?,
        config.backup_r2_secret_access_key().context("缺少 R2 secret")?,
    )?)
}

/// 同一描述符上校验长度和摘要，并将已复核的 inode rewind 后交给上传器。
async fn open_hashed(path: &Path) -> anyhow::Result<(fs::File, u64, String)> {
    let mut file = files::open_regular(path)?;
    let bytes = file.metadata().context("读取待上传文件元数据失败")?.len();
    let hashing_file = file.try_clone().context("复制待上传文件描述符失败")?;
    let (sha256, hashed_bytes) = tokio::task::spawn_blocking(move || sha256_reader(hashing_file))
        .await
        .context("等待待上传文件摘要任务失败")?
        .context("读取待上传文件摘要失败")?;
    if hashed_bytes != bytes {
        anyhow::bail!("待上传文件在摘要读取期间改变大小");
    }
    file.seek(SeekFrom::Start(0)).context("重置待上传文件位置失败")?;
    Ok((file, bytes, sha256))
}

/// 上传单个暂存段：本地长度与 manifest 一致、摘要由本机计算，远端只做长度与完整回读校验。
pub(super) async fn upload_one(
    store: &R2BackupStore,
    wal_prefix: &str,
    item: &Staged,
) -> anyhow::Result<BackupObject> {
    let (file, cipher_bytes, sha256) = open_hashed(&item.cipher).await?;
    if cipher_bytes != item.record.cipher_bytes {
        anyhow::bail!("WAL 密文长度与 manifest 不一致");
    }
    if item.record.cipher_sha256.as_deref() != Some(sha256.as_str()) {
        anyhow::bail!("WAL 密文 SHA-256 与 manifest 不一致，或旧 manifest 缺少摘要");
    }
    let key = format!("{wal_prefix}/{}", file_name(&item.cipher)?);
    let object = store.upload_verified(&key, file, cipher_bytes, &sha256).await?;
    Ok(object)
}

/// 上传一组基础备份：先密文、再 manifest，最后发布字节固定的完成记录。
pub(super) async fn upload_base(
    store: &R2BackupStore,
    base_prefix: &str,
    item: &BaseStaged,
) -> anyhow::Result<BaseUploaded> {
    let (cipher_file, cipher_bytes, sha256) = open_hashed(&item.cipher).await?;
    if cipher_bytes != item.record.cipher_bytes {
        anyhow::bail!("基础备份密文长度与 manifest 不一致");
    }
    if sha256 != item.record.cipher_sha256 {
        anyhow::bail!("基础备份密文 SHA-256 与 manifest 不一致");
    }
    let (manifest_file, manifest_bytes, manifest_sha256) = open_hashed(&item.manifest).await?;
    let directory = format!("{base_prefix}/{}", item.backup_id);
    let archive = store
        .upload_verified(
            &format!("{directory}/{}", file_name(&item.cipher)?),
            cipher_file,
            cipher_bytes,
            &sha256,
        )
        .await?;
    let manifest = store
        .upload_verified(
            &format!("{directory}/{}", file_name(&item.manifest)?),
            manifest_file,
            manifest_bytes,
            &manifest_sha256,
        )
        .await?;
    let record = BaseUploadRecord {
        format: BASE_UPLOAD_FORMAT.to_owned(),
        backup_id: item.backup_id.clone(),
        // 取基础备份完成时刻而不是上传时刻：响应丢失后重试必须生成完全相同的字节。
        created_unix_seconds: item.record.finished_unix_seconds,
        archive: BaseObject::of(&archive),
        manifest: BaseObject::of(&manifest),
    };
    let payload = serde_json::to_vec_pretty(&record).context("序列化基础备份上传记录失败")?;
    let completion = store.upload_record(&format!("{directory}/completed.json"), payload).await?;
    Ok(BaseUploaded { backup_id: item.backup_id.clone(), directory, archive, manifest, completion })
}

/// 写入 WAL 上传证据：密文/manifest 删除后仍保留；临时文件 fsync 后改名。
pub(super) fn write_wal_upload_receipt(
    directory: &Path,
    receipt: &WalUploadReceipt,
) -> anyhow::Result<()> {
    let path = wal_upload_path(directory, &receipt.segment_name);
    // 沿用既有临时名 `<段名>.wal-upload.tmp`：崩溃残留先被清理再新建，不在目录里累积。
    let temporary = temp_path(directory, &receipt.segment_name, ".wal-upload");
    let bytes = serde_json::to_vec_pretty(receipt).context("序列化 WAL 上传证据失败")?;
    replace_staged_file(&path, &temporary, &bytes, WAL_UPLOAD_RECEIPT_MODE)
        .context("写入 WAL 上传证据失败")
}

/// 写入本机上传证据：临时文件 fsync 后改名，重复写入只覆盖同一条小证据。
pub(super) fn write_receipt(
    directory: &Path,
    backup_id: &str,
    destination: &str,
    completion_sha256: &str,
) -> anyhow::Result<()> {
    let receipt = BaseReceipt {
        format: BASE_RECEIPT_FORMAT.to_owned(),
        backup_id: backup_id.to_owned(),
        destination: destination.to_owned(),
        uploaded_unix_seconds: u64::try_from(auction_time::Timestamp::now().timestamp())
            .context("系统时间早于 UNIX 纪元")?,
        completion_sha256: completion_sha256.to_owned(),
    };
    let bytes = serde_json::to_vec_pretty(&receipt).context("序列化基础备份上传证据失败")?;
    let path = base_receipt_path(directory, backup_id);
    let temporary = temp_path(directory, backup_id, BASE_RECEIPT_SUFFIX);
    replace_staged_file(&path, &temporary, &bytes, BASE_RECEIPT_MODE)
        .context("写入基础备份上传证据失败")
}

/// 按本地保留计划删除旧基础备份；先删上传证据，使中断后最多多一次远端回读。
pub(super) fn prune(directory: &Path, plan: Retention, report: &mut BaseReport) {
    report.retained = plan.retained;
    for set in plan.removable {
        let receipt = base_receipt_path(directory, &set.backup_id);
        let removed = remove_if_present(&receipt)
            .and_then(|()| remove_if_present(&set.manifest))
            .and_then(|()| remove_if_present(&set.cipher))
            .map_err(anyhow::Error::from)
            .and_then(|()| files::sync_directory(directory, "暂存目录"));
        match removed {
            Ok(()) => report.removed.push(set.backup_id),
            Err(error) => report.failed.push(Failed {
                name: set.backup_id,
                reason: format!("删除超出保留份数的基础备份失败：{error:#}"),
            }),
        }
    }
}

/// 清理超过保留时长的 WAL 上传证据；失败记入报告（非零退出），与基础备份保留一致。
pub(super) fn prune_wal_upload_receipts(
    directory: &Path,
    retention_seconds: u64,
    report: &mut Report,
) {
    let stale = match wal_upload_retention_plan(directory, retention_seconds) {
        Ok(stale) => stale,
        Err(error) => {
            report.failed.push(Failed {
                name: "-".to_owned(),
                reason: format!("枚举 WAL 上传证据失败：{error:#}"),
            });
            return;
        }
    };
    let mut removed = false;
    for path in stale {
        let name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .map_or_else(|| "<non_utf8>".to_owned(), str::to_owned);
        match remove_if_present(&path) {
            Ok(()) => removed = true,
            Err(error) => report
                .failed
                .push(Failed {
                    name, reason: format!("删除过期的 WAL 上传证据失败：{error}")
                }),
        }
    }
    if removed && let Err(error) = files::sync_directory(directory, "暂存目录") {
        report
            .failed
            .push(Failed {
                name: "-".to_owned(), reason: format!("同步暂存目录失败：{error:#}")
            });
    }
}

pub(super) fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) fn remove_local(item: &Staged) -> anyhow::Result<()> {
    // 两个文件都按“缺失即已完成”删除：上一次清理在两次删除之间中断后，重试不再失败。
    remove_if_present(&item.cipher)
        .with_context(|| format!("删除已上传的 WAL 密文失败：{}", item.cipher.display()))?;
    remove_if_present(&item.manifest)
        .with_context(|| format!("删除已上传的 WAL manifest 失败：{}", item.manifest.display()))?;
    let directory = item.cipher.parent().context("WAL 密文缺少父目录")?;
    files::sync_directory(directory, "WAL 暂存目录")
}

pub(super) fn file_name(path: &Path) -> anyhow::Result<&str> {
    path.file_name()
        .and_then(std::ffi::OsStr::to_str)
        .with_context(|| format!("WAL 密文文件名无效：{}", path.display()))
}
