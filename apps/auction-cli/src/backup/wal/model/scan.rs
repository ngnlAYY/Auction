//! 暂存目录扫描与既有文件分类。

use std::fs::{File, Metadata};
use std::path::Path;
use std::{fs, io::Read};

use anyhow::Context;
use serde::de::DeserializeOwned;

use super::manifest::{
    ArchiveManifest, BaseManifest, BaseReceipt, BaseStaged, Duplicate, InvalidEntry,
    SourceIdentity, Staged, StagedScan, WalUploadReceipt,
};
use super::paths::{
    base_cipher_path, base_id_from_file_name, base_manifest_path, base_receipt_path, cipher_path,
    entry_exists, manifest_path, valid_segment_name, wal_upload_path,
};
use super::{CIPHER_SUFFIX, MANIFEST_SUFFIX, MAX_MANIFEST_BYTES};
use crate::support::{digest::sha256_reader, files};

/// 重复归档只认 manifest 与密文的完整证据；任何不一致都失败关闭，不覆盖。
pub(crate) fn classify(
    directory: &Path,
    segment: &str,
    source: &SourceIdentity,
) -> anyhow::Result<Duplicate> {
    let proof = wal_upload_path(directory, segment);
    if regular_or_none(&proof)?.is_some() {
        let receipt = read_wal_upload(&proof)?;
        receipt.validate(segment)?;
        if receipt.source_bytes != source.bytes
            || receipt.source_mtime_ns != source.mtime_ns
            || receipt.source_sha256.as_deref() != Some(source.sha256.as_str())
        {
            anyhow::bail!("同名 WAL 段已有不同源内容的上传证据：{}", proof.display());
        }
        return Ok(Duplicate::Uploaded(receipt));
    }
    let cipher = cipher_path(directory, segment);
    let manifest = manifest_path(directory, segment);
    let cipher_metadata = regular_or_none(&cipher)?;
    let manifest_metadata = regular_or_none(&manifest)?;
    match (cipher_metadata, manifest_metadata) {
        (None, None) => Ok(Duplicate::Absent),
        (Some(_), None) => Ok(Duplicate::UnconfirmedCipher(cipher)),
        (None, Some(_)) => {
            anyhow::bail!("WAL manifest 存在但密文缺失：{}", manifest.display())
        }
        (Some(cipher_metadata), Some(_)) => {
            let record = read_manifest(&manifest)?;
            record.validate(segment)?;
            if record.source_bytes != source.bytes
                || record.source_mtime_ns != source.mtime_ns
                || record.source_sha256.as_deref() != Some(source.sha256.as_str())
            {
                anyhow::bail!("同名 WAL 段已有不同源内容的归档：{}", cipher.display());
            }
            if cipher_metadata.len() != record.cipher_bytes {
                anyhow::bail!("WAL 密文长度与 manifest 不一致：{}", cipher.display());
            }
            let (cipher_sha256, cipher_bytes) =
                sha256_reader(files::open_regular(&cipher)?).context("读取 WAL 密文摘要失败")?;
            if cipher_bytes != record.cipher_bytes
                || record.cipher_sha256.as_deref() != Some(cipher_sha256.as_str())
            {
                anyhow::bail!("WAL 密文 SHA-256 与 manifest 不一致：{}", cipher.display());
            }
            Ok(Duplicate::Confirmed(record))
        }
    }
}

/// 枚举暂存目录中的 WAL 段名与基础备份标识，各自排序去重。
fn staged_names(directory: &Path) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let mut segments = Vec::new();
    let mut bases = Vec::new();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("枚举暂存目录失败：{}", directory.display()))?
    {
        let entry =
            entry.with_context(|| format!("读取暂存目录项失败：{}", directory.display()))?;
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else { continue };
        // 基础备份名与 WAL 段名互不重叠：先识别基础备份，再按 WAL 后缀归类。
        if let Some(backup_id) = base_id_from_file_name(file_name) {
            bases.push(backup_id.to_owned());
            continue;
        }
        // 密文与 manifest 都登记段名：只剩一半的暂存项也进入 incomplete，避免静默遗留。
        let segment = file_name
            .strip_suffix(CIPHER_SUFFIX)
            .or_else(|| file_name.strip_suffix(MANIFEST_SUFFIX));
        let Some(segment) = segment else { continue };
        if valid_segment_name(segment) {
            segments.push(segment.to_owned());
        }
    }
    segments.sort();
    segments.dedup();
    bases.sort();
    bases.dedup();
    Ok((segments, bases))
}

/// 枚举可上传的暂存对；格式错误逐项报告，不阻止其他项继续上传。
pub(crate) fn staged(directory: &Path) -> anyhow::Result<StagedScan> {
    let (segments, bases) = staged_names(directory)?;

    let mut scan = StagedScan {
        ready: Vec::new(),
        base: Vec::new(),
        incomplete: Vec::new(),
        invalid: Vec::new(),
    };
    for segment in segments {
        let cipher = cipher_path(directory, &segment);
        let manifest = manifest_path(directory, &segment);
        let (cipher_file, manifest_file) = match open_pair(&cipher, &manifest)? {
            Pair::Ready(cipher_file, manifest_file) => (cipher_file, manifest_file),
            Pair::Missing => {
                scan.incomplete.push(segment);
                continue;
            }
            Pair::Invalid(reason) => {
                scan.invalid.push(InvalidEntry { name: segment, reason });
                continue;
            }
        };
        let cipher_metadata = cipher_file.metadata().context("读取 WAL 密文元数据失败")?;
        let manifest_bytes = manifest_file.metadata().context("读取 WAL manifest 元数据失败")?;
        if manifest_bytes.len() > MAX_MANIFEST_BYTES {
            scan.invalid.push(InvalidEntry {
                name: segment,
                reason: "WAL manifest 超出大小上限".to_owned(),
            });
            continue;
        }
        let mut record_bytes = Vec::with_capacity(manifest_bytes.len() as usize);
        (&manifest_file)
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut record_bytes)
            .context("读取 WAL 归档 manifest 失败")?;
        // 元数据可能在读取前被并发增长；按实际读到的字节再次拒绝超限输入。
        if record_bytes.len() as u64 > MAX_MANIFEST_BYTES {
            scan.invalid.push(InvalidEntry {
                name: segment,
                reason: "WAL manifest 超出大小上限".to_owned(),
            });
            continue;
        }
        let record: ArchiveManifest = match serde_json::from_slice::<ArchiveManifest>(&record_bytes)
            .context("解析 WAL 归档 manifest 失败")
            .and_then(|record| {
                record.validate(&segment)?;
                Ok(record)
            }) {
            Ok(record) => record,
            Err(error) => {
                scan.invalid.push(InvalidEntry { name: segment, reason: format!("{error:#}") });
                continue;
            }
        };
        if cipher_metadata.len() != record.cipher_bytes {
            scan.invalid.push(InvalidEntry {
                name: segment,
                reason: "WAL 密文长度与 manifest 不一致".to_owned(),
            });
            continue;
        }
        let (cipher_sha256, cipher_bytes) =
            sha256_reader(cipher_file).context("读取 WAL 密文摘要失败")?;
        if cipher_bytes != record.cipher_bytes
            || record.cipher_sha256.as_deref() != Some(cipher_sha256.as_str())
        {
            scan.invalid.push(InvalidEntry {
                name: segment,
                reason: "WAL 密文 SHA-256 与 manifest 不一致".to_owned(),
            });
            continue;
        }
        scan.ready.push(Staged { segment_name: segment, cipher, manifest, record });
    }
    for backup_id in bases {
        let cipher = base_cipher_path(directory, &backup_id);
        let manifest = base_manifest_path(directory, &backup_id);
        // 基础备份创建器先发布密文、再发布 manifest；缺一半时不删除，只报告。
        let cipher_file = match open_pair(&cipher, &manifest)? {
            Pair::Ready(cipher_file, _) => cipher_file,
            Pair::Missing => {
                scan.incomplete.push(backup_id);
                continue;
            }
            Pair::Invalid(reason) => {
                scan.invalid.push(InvalidEntry { name: backup_id, reason });
                continue;
            }
        };
        let cipher_metadata = cipher_file.metadata().context("读取基础备份密文元数据失败")?;
        let record = match read_base_manifest(&manifest).and_then(|record| {
            record.validate(&backup_id)?;
            Ok(record)
        }) {
            Ok(record) => record,
            Err(error) => {
                scan.invalid.push(InvalidEntry { name: backup_id, reason: format!("{error:#}") });
                continue;
            }
        };
        if cipher_metadata.len() != record.cipher_bytes {
            scan.invalid.push(InvalidEntry {
                name: backup_id,
                reason: "基础备份密文长度与 manifest 不一致".to_owned(),
            });
            continue;
        }
        let receipt = read_base_receipt(directory, &backup_id)?;
        let receipt_destination = receipt.as_ref().map(|receipt| receipt.destination.clone());
        scan.base.push(BaseStaged {
            backup_id,
            cipher,
            manifest,
            record,
            uploaded: receipt.is_some(),
            receipt_destination,
        });
    }
    Ok(scan)
}

/// 元数据级扫描结果：告警证据只需要数量与最老归档时刻，不重算密文摘要。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StagedSummary {
    /// 已发布 manifest、等待上传且没有上传证据的段数量。
    pub(crate) ready: usize,
    /// 这些段中最老的归档时刻（UNIX 秒）；没有待上传段时为 None。
    pub(crate) oldest_archived_unix_seconds: Option<u64>,
    /// 无法解析、长度不一致或密文已丢失的暂存项数量。
    pub(crate) invalid: usize,
}

/// 与 `staged` 共用命名、配对与 manifest 校验规则，但只读 manifest 与文件元数据，不读取
/// 密文内容。上传器每 5 分钟一次、告警反复运行，积压最大时完整摘要最昂贵，因此证据路径
/// 使用这一轻量扫描；已有 `<段名>.wal-upload.json` 的段视为已上传，不计入积压。
pub(crate) fn staged_summary(directory: &Path) -> anyhow::Result<StagedSummary> {
    let (segments, _) = staged_names(directory)?;

    let mut summary = StagedSummary::default();
    for segment in segments {
        // 上传器先写回执再删本地文件；只删了一半时回执仍是权威的“已上传”证明。
        if regular_or_none(&wal_upload_path(directory, &segment))?.is_some() {
            continue;
        }
        let cipher = cipher_path(directory, &segment);
        let manifest = manifest_path(directory, &segment);
        let cipher_file = match open_pair(&cipher, &manifest)? {
            Pair::Ready(cipher_file, _) => cipher_file,
            Pair::Missing => {
                if cipher_lost(directory, &segment)? {
                    summary.invalid += 1;
                }
                continue;
            }
            Pair::Invalid(_) => {
                summary.invalid += 1;
                continue;
            }
        };
        let cipher_metadata = cipher_file.metadata().context("读取 WAL 密文元数据失败")?;
        let Ok(record) = read_manifest(&manifest).and_then(|record| {
            record.validate(&segment)?;
            Ok(record)
        }) else {
            summary.invalid += 1;
            continue;
        };
        if cipher_metadata.len() != record.cipher_bytes {
            summary.invalid += 1;
            continue;
        }
        summary.ready += 1;
        // 水位取全体暂存段里最早的归档时刻：它是“最老积压”的年龄起点。
        summary.oldest_archived_unix_seconds = Some(
            summary.oldest_archived_unix_seconds.map_or(record.archived_unix_seconds, |oldest| {
                oldest.min(record.archived_unix_seconds)
            }),
        );
    }
    Ok(summary)
}

/// 密文先于 manifest 发布，上传器先写回执才删本地文件：manifest 在、密文缺且没有回执表示密文
/// 已丢失。按 manifest、密文、回执的顺序查看，与归档、上传并发时不误判。
fn cipher_lost(directory: &Path, segment: &str) -> anyhow::Result<bool> {
    Ok(entry_exists(&manifest_path(directory, segment))?
        && !entry_exists(&cipher_path(directory, segment))?
        && !entry_exists(&wal_upload_path(directory, segment))?)
}

/// 有界读取一份 JSON 证据；拒绝符号链接、特殊文件与超出上限的输入。
fn read_json<T: DeserializeOwned>(path: &Path, what: &'static str) -> anyhow::Result<T> {
    let bytes = files::read_bounded(path, MAX_MANIFEST_BYTES)?;
    serde_json::from_slice(&bytes).context(what)
}

/// 有界读取基础备份 manifest。
pub(in crate::backup::wal) fn read_base_manifest(path: &Path) -> anyhow::Result<BaseManifest> {
    read_json(path, "解析基础备份 manifest 失败")
}

/// 本机上传证据无效或缺失时视为尚未上传：宁可多一次完整回读，也不能跳过真正未上传的备份。
pub(super) fn read_base_receipt(
    directory: &Path,
    backup_id: &str,
) -> anyhow::Result<Option<BaseReceipt>> {
    let path = base_receipt_path(directory, backup_id);
    // 符号链接与特殊文件同样按无效回执处理，不让单个坏回执中止整次上传：重传后由改名覆盖，
    // 目录占位无法覆盖时由写回执失败单独上报。元数据与读取的 I/O 错误仍失败关闭。
    let StagedOpen::File(file) = open_staged(&path)? else { return Ok(None) };
    if file.metadata().context("读取基础备份上传回执元数据失败")?.len() > MAX_MANIFEST_BYTES
    {
        return Ok(None);
    }
    let bytes = files::read_bounded(&path, MAX_MANIFEST_BYTES)?;
    let Ok(receipt) = serde_json::from_slice::<BaseReceipt>(&bytes) else { return Ok(None) };
    Ok(receipt.validate(backup_id).ok().map(|()| receipt))
}

pub(super) fn read_wal_upload(path: &Path) -> anyhow::Result<WalUploadReceipt> {
    read_json(path, "解析 WAL 上传证据失败")
}

/// 有界读取 WAL 归档 manifest。
pub(super) fn read_manifest(path: &Path) -> anyhow::Result<ArchiveManifest> {
    read_json(path, "解析 WAL 归档 manifest 失败")
}

/// 只接受普通文件；缺失返回 None，符号链接与特殊文件直接失败。
pub(in crate::backup::wal) fn regular_or_none(path: &Path) -> anyhow::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            anyhow::bail!("暂存项必须是普通文件：{}", path.display())
        }
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("读取暂存项失败：{}", path.display())),
    }
}

/// 暂存项的打开结果；类型错误只拒绝该项，I/O 错误仍中止整次扫描。
enum StagedOpen {
    File(File),
    Missing,
    Invalid(String),
}

fn open_staged(path: &Path) -> anyhow::Result<StagedOpen> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Ok(StagedOpen::Invalid("暂存项不能是符号链接".to_owned()))
        }
        Ok(metadata) if !metadata.is_file() => {
            Ok(StagedOpen::Invalid("暂存项必须是普通文件".to_owned()))
        }
        Ok(_) => files::open_regular(path).map(StagedOpen::File),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(StagedOpen::Missing),
        Err(error) => Err(error).with_context(|| format!("读取暂存项失败：{}", path.display())),
    }
}

/// 密文与 manifest 配对的打开结果。
enum Pair {
    Ready(File, File),
    Missing,
    Invalid(String),
}

/// 先打开密文、再打开 manifest；前者缺失或类型错误时不再访问后者。
fn open_pair(cipher: &Path, manifest: &Path) -> anyhow::Result<Pair> {
    let cipher = match open_staged(cipher)? {
        StagedOpen::File(file) => file,
        StagedOpen::Missing => return Ok(Pair::Missing),
        StagedOpen::Invalid(reason) => return Ok(Pair::Invalid(reason)),
    };
    Ok(match open_staged(manifest)? {
        StagedOpen::File(manifest) => Pair::Ready(cipher, manifest),
        StagedOpen::Missing => Pair::Missing,
        StagedOpen::Invalid(reason) => Pair::Invalid(reason),
    })
}
