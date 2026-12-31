//! 暂存文件命名、路径与目录校验。

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Context;

use super::manifest::{BaseStaged, Retention, SourceIdentity};
use super::{
    BASE_CIPHER_SUFFIX, BASE_ID_PREFIX, BASE_MANIFEST_SUFFIX, BASE_RECEIPT_SUFFIX, BECH32,
    CIPHER_SUFFIX, MANIFEST_SUFFIX, WAL_UPLOAD_SUFFIX,
};
use crate::support::files;

/// PostgreSQL 的 `%f` 只可能是 WAL 段、时间线历史文件或基础备份标签。
pub(crate) fn valid_segment_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    match bytes.len() {
        24 => bytes.iter().all(|byte| is_uppercase_hex(*byte)),
        16 => name.ends_with(".history") && bytes[..8].iter().all(|byte| is_uppercase_hex(*byte)),
        40 => {
            name.ends_with(".backup")
                && bytes[24] == b'.'
                && bytes[25..33].iter().all(|byte| is_uppercase_hex(*byte))
                && bytes[..24].iter().all(|byte| is_uppercase_hex(*byte))
        }
        _ => false,
    }
}

/// PostgreSQL 的段名、偏移与时间线只用大写十六进制（`%X`）；小写名称不是本机归档产生的，
/// 放进暂存目录只会成为无法被 PostgreSQL 重放的伪造项。
fn is_uppercase_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'A'..=b'F')
}

/// age 收件人：62 字节、`age1` 前缀、bech32 字符集，并且校验和有效。配置校验只查形状；
/// 这里是进入 `age` 前的最后一道门：放行一个字符的笔误会让每次 `wal archive` 都失败，
/// pg_wal 持续增长直到磁盘耗尽。
pub(crate) fn valid_recipient(recipient: &str) -> bool {
    let bytes = recipient.as_bytes();
    bytes.len() == 62
        && recipient.starts_with("age1")
        && bytes[4..].iter().all(|byte| BECH32.contains(byte))
        && bech32_checksum_valid("age", &recipient[4..])
}

/// bech32 多项式校验（BIP-173）：`data` 含末尾 6 个校验字符；age 收件人使用标准 bech32。
fn bech32_checksum_valid(hrp: &str, data: &str) -> bool {
    let mut chk: u32 = 1;
    for byte in hrp.bytes() {
        chk = bech32_step(chk, byte >> 5);
    }
    chk = bech32_step(chk, 0);
    for byte in hrp.bytes() {
        chk = bech32_step(chk, byte & 0x1f);
    }
    for character in data.bytes() {
        let Some(index) = BECH32.iter().position(|candidate| *candidate == character) else {
            return false;
        };
        chk = bech32_step(chk, index as u8);
    }
    chk == 1
}

fn bech32_step(chk: u32, value: u8) -> u32 {
    const GENERATOR: [u32; 5] = [0x3b6a_57b2, 0x2650_8e6d, 0x1ea1_19fa, 0x3d42_33dd, 0x2a14_62b3];
    let top = chk >> 25;
    let mut chk = ((chk & 0x01ff_ffff) << 5) ^ u32::from(value);
    for (index, generator) in GENERATOR.iter().enumerate() {
        if (top >> index) & 1 == 1 {
            chk ^= generator;
        }
    }
    chk
}

pub(crate) fn cipher_path(directory: &Path, segment: &str) -> PathBuf {
    directory.join(format!("{segment}{CIPHER_SUFFIX}"))
}

pub(crate) fn manifest_path(directory: &Path, segment: &str) -> PathBuf {
    directory.join(format!("{segment}{MANIFEST_SUFFIX}"))
}

pub(crate) fn wal_upload_path(directory: &Path, segment: &str) -> PathBuf {
    directory.join(format!("{segment}{WAL_UPLOAD_SUFFIX}"))
}

/// 超过保留时长的旧 WAL 上传证据路径。上传成功后回执永久保留会让暂存目录随历史线性增长，
/// 而 `staged`/告警扫描每次都要枚举整目录；这里按 mtime 判定，不读取内容。PostgreSQL 不会
/// 重试这么久以前的段，删除其回执不会让已归档段重新加密。本地清理中断而留下 manifest 的段
/// 保留回执：先删回执会让这份 manifest 被当成密文丢失。
pub(crate) fn wal_upload_retention_plan(
    directory: &Path,
    retention_seconds: u64,
) -> anyhow::Result<Vec<PathBuf>> {
    let now = SystemTime::now();
    let retention = std::time::Duration::from_secs(retention_seconds);
    let mut stale = Vec::new();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("枚举暂存目录失败：{}", directory.display()))?
    {
        let entry =
            entry.with_context(|| format!("读取暂存目录项失败：{}", directory.display()))?;
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else { continue };
        let Some(segment) = file_name.strip_suffix(WAL_UPLOAD_SUFFIX) else { continue };
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("读取 WAL 上传证据属性失败：{}", path.display()));
            }
        };
        // 符号链接与特殊文件不进入清理计划，交给分类扫描报告。
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata
            .modified()
            .with_context(|| format!("读取 WAL 上传证据时间失败：{}", path.display()))?;
        if now.duration_since(modified).unwrap_or_default() >= retention
            && !entry_exists(&manifest_path(directory, segment))?
        {
            stale.push(path);
        }
    }
    Ok(stale)
}

/// 暂存目录项是否存在；只看目录项、不打开文件，因此不受并发删除影响。符号链接与特殊文件也算存在。
pub(super) fn entry_exists(path: &Path) -> anyhow::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("读取暂存项失败：{}", path.display())),
    }
}

/// 基础备份 ID 固定为 `base-YYYYMMDDTHHMMSSZ`；只从 UTC 时刻派生，不含路径分隔符。
pub(crate) fn valid_base_id(backup_id: &str) -> bool {
    let Some(stamp) = backup_id.strip_prefix(BASE_ID_PREFIX) else { return false };
    let bytes = stamp.as_bytes();
    bytes.len() == 16
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[8] == b'T'
        && bytes[9..15].iter().all(u8::is_ascii_digit)
        && bytes[15] == b'Z'
}

/// 由当前 UTC 时刻派生备份 ID；同一秒内的重复运行得到同一身份。
pub(crate) fn base_id(now: auction_time::Timestamp) -> String {
    format!("{BASE_ID_PREFIX}{}", now.strftime("%Y%m%dT%H%M%SZ"))
}

pub(crate) fn base_cipher_path(directory: &Path, backup_id: &str) -> PathBuf {
    directory.join(format!("{backup_id}{BASE_CIPHER_SUFFIX}"))
}

pub(crate) fn base_manifest_path(directory: &Path, backup_id: &str) -> PathBuf {
    directory.join(format!("{backup_id}{BASE_MANIFEST_SUFFIX}"))
}

pub(crate) fn base_receipt_path(directory: &Path, backup_id: &str) -> PathBuf {
    directory.join(format!("{backup_id}{BASE_RECEIPT_SUFFIX}"))
}

/// 文件名对应的基础备份身份；不是基础备份名时返回 None。
pub(crate) fn base_id_from_file_name(name: &str) -> Option<&str> {
    let backup_id = name
        .strip_suffix(BASE_CIPHER_SUFFIX)
        .or_else(|| name.strip_suffix(BASE_MANIFEST_SUFFIX))
        .or_else(|| name.strip_suffix(BASE_RECEIPT_SUFFIX))?;
    valid_base_id(backup_id).then_some(backup_id)
}

/// 只保留最新 `keep` 份完整基础备份；更旧的完整暂存项可由上传器删除。
///
/// 只考虑密文与 manifest 都通过长度校验的项，`extend_keep` 中的 ID（本次上传失败的项）
/// 也保留，避免上传中断后先删掉唯一的本地副本。
pub(crate) fn retention_plan(
    mut complete: Vec<BaseStaged>,
    keep: usize,
    extend_keep: &[String],
) -> Retention {
    complete.sort_by(|left, right| right.backup_id.cmp(&left.backup_id));
    let mut retained = Vec::new();
    let mut removable = Vec::new();
    for (index, set) in complete.into_iter().enumerate() {
        if index < keep || extend_keep.contains(&set.backup_id) {
            retained.push(set.backup_id);
        } else {
            removable.push(set);
        }
    }
    Retention { retained, removable }
}

/// 暂存目录必须已存在：归档/基础备份账号与上传账号都需要写入/删除权限，因此不创建也不改权限。
pub(crate) fn require_staging_dir(directory: &Path) -> anyhow::Result<()> {
    if !directory.is_absolute() {
        anyhow::bail!("暂存目录必须是绝对路径：{}", directory.display());
    }
    let metadata = fs::symlink_metadata(directory)
        .with_context(|| format!("读取暂存目录失败：{}", directory.display()))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        anyhow::bail!("暂存目录必须是非符号链接目录：{}", directory.display());
    }
    if metadata.mode() & 0o002 != 0 {
        anyhow::bail!("暂存目录禁止 other 写入：{}", directory.display());
    }
    Ok(())
}

/// 源文件必须是普通文件；只接受 PostgreSQL 传入的 WAL 文件本身。以 `open_regular` 的
/// O_NOFOLLOW/O_NONBLOCK 打开：FIFO 等特殊文件不会让归档命令永久阻塞在打开阶段，
/// 类型检查与摘要读取共用同一描述符。
pub(crate) fn source_identity(path: &Path) -> anyhow::Result<SourceIdentity> {
    let mut file = files::open_regular(path)
        .with_context(|| format!("打开 WAL 文件失败：{}", path.display()))?;
    let metadata = file.metadata().context("读取 WAL 文件元数据失败")?;
    let modified = metadata.modified().context("读取 WAL 文件时间失败")?;
    let elapsed =
        modified.duration_since(SystemTime::UNIX_EPOCH).context("WAL 文件时间早于 UNIX 纪元")?;
    let mtime_ns = u64::try_from(elapsed.as_nanos()).context("WAL 文件时间超出可记录范围")?;
    let (sha256, bytes) = crate::support::digest::sha256_reader(&mut file)
        .with_context(|| format!("读取 WAL 文件内容失败：{}", path.display()))?;
    let after = file.metadata().context("复核 WAL 文件元数据失败")?;
    if bytes != metadata.len()
        || after.len() != metadata.len()
        || after.modified().context("复核 WAL 文件时间失败")? != modified
    {
        anyhow::bail!("计算 WAL 源摘要期间文件发生变化：{}", path.display());
    }
    Ok(SourceIdentity { bytes, mtime_ns, sha256 })
}
