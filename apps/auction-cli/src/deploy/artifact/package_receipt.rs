//! 来源验证回执 `auction-package-verification/2`：由 `ci/release/verify-deployment-package.sh`
//! 校验 GitHub 来源证明后写出；CLI 不调用 `gh`，只核对回执与外层摘要、解压目录内容的绑定。
//!
//! 版本 2 比版本 1 多记一项包内 `SHA256SUMS` 的摘要。版本 1 由旧 tag 的脚本写出，只供
//! `web materialize` 处理旧发布包；`deploy` 的新格式包必须用版本 2。
//! 回执是本机文件，只防部署人员误装，不防本机恶意。
//!
//! 回执的读取与核对只在本模块：`web materialize` 与 `deploy` 共用同一份实现；deploy 把被核对
//! 回执的身份写入部署回执的 deploy 段。

use std::path::Path;

use anyhow::Context;
use auction_time::{Duration, Timestamp};

use super::{Artifact, WebStackIdentity, web_stack};
use crate::receipt::SourceVerification;
use crate::support::digest::{is_lower_hex, sha256_bytes};
use crate::support::files;

const SCHEMA: &str = "auction-package-verification/2";
/// 旧 tag 脚本写出的版本：没有末尾的包内清单摘要。
const SCHEMA_V1: &str = "auction-package-verification/1";
/// 回执字段闭集，顺序固定；版本 1 只有前 8 项。
const FIELDS: [&str; 9] = [
    "schema",
    "archive_sha256",
    "package",
    "source_commit",
    "tag",
    "provenance",
    "web_stack_id",
    "verified_at",
    "package_checksums_sha256",
];
const FIELDS_V1: usize = 8;
/// 回执的最大年龄；超龄说明验证与部署之间包可能被替换过。
const MAX_AGE: Duration = Duration::hours(24);
/// 允许的时钟前移：回执时刻晚于当前时刻超过它即拒绝。
const MAX_FUTURE_SKEW: Duration = Duration::minutes(5);
const MAX_RECEIPT_BYTES: usize = 4096;

/// 来源证明的结果；`--offline` 只会写出 `Skipped`，不能作为部署依据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provenance {
    Verified,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackageVerification {
    pub(crate) archive_sha256: String,
    pub(crate) package: String,
    pub(crate) source_commit: String,
    pub(crate) tag: String,
    pub(crate) provenance: Provenance,
    pub(crate) web_stack_id: String,
    pub(crate) verified_at: Timestamp,
    /// 包内 `SHA256SUMS` 的摘要；版本 1 回执没有。
    pub(crate) package_checksums_sha256: Option<String>,
}

/// 解析回执：行数由版本决定（版本 2 九行、版本 1 八行）、字段按固定顺序、LF 结尾，值各自
/// 合乎形状；任何偏离都拒绝。
pub(crate) fn parse(bytes: &[u8]) -> anyhow::Result<PackageVerification> {
    if bytes.len() > MAX_RECEIPT_BYTES {
        anyhow::bail!("验证回执超过 {MAX_RECEIPT_BYTES} 字节");
    }
    let text = std::str::from_utf8(bytes).context("验证回执不是 UTF-8")?;
    let body = text.strip_suffix('\n').context("验证回执必须以 LF 结尾")?;
    let lines: Vec<&str> = body.split('\n').collect();
    let expected_lines = match lines.first().and_then(|line| line.strip_prefix("schema=")) {
        Some(SCHEMA) => FIELDS.len(),
        Some(SCHEMA_V1) => FIELDS_V1,
        _ => anyhow::bail!("验证回执的 schema 不受支持"),
    };
    if lines.len() != expected_lines {
        anyhow::bail!("验证回执必须恰为 {expected_lines} 行");
    }
    let mut values = Vec::with_capacity(expected_lines);
    for (index, (line, key)) in lines.iter().zip(FIELDS).enumerate() {
        let value = line
            .strip_prefix(key)
            .and_then(|rest| rest.strip_prefix('='))
            .with_context(|| format!("验证回执第 {} 行应为 {key}", index + 1))?;
        values.push(value);
    }
    let [_, archive, package, commit, tag, provenance, web_stack_id, verified_at, ref rest @ ..] =
        values[..]
    else {
        anyhow::bail!("验证回执字段数量不符");
    };
    let package_checksums_sha256 = rest.first().copied();
    if package_checksums_sha256.is_some_and(|digest| !is_lower_hex(digest, 64)) {
        anyhow::bail!("验证回执的包内清单摘要无效");
    }
    if !is_lower_hex(archive, 64) || !is_lower_hex(commit, 40) {
        anyhow::bail!("验证回执的摘要或提交无效");
    }
    let provenance = match provenance {
        "verified" => Provenance::Verified,
        "skipped" => Provenance::Skipped,
        _ => anyhow::bail!("验证回执的 provenance 无效"),
    };
    if !matches!(web_stack_id, "public-solid_admin-solid" | "none") {
        anyhow::bail!("验证回执的 web_stack_id 无效");
    }
    let verified_at = Timestamp::parse_from_rfc3339(verified_at)
        .map_err(|error| anyhow::anyhow!("验证回执的 verified_at 无效：{error}"))?;
    Ok(PackageVerification {
        archive_sha256: archive.to_owned(),
        package: package.to_owned(),
        source_commit: commit.to_owned(),
        tag: tag.to_owned(),
        provenance,
        web_stack_id: web_stack_id.to_owned(),
        verified_at,
        package_checksums_sha256: package_checksums_sha256.map(str::to_owned),
    })
}

/// 有界读取并解析回执文件；读取失败只带路径信息，不回显内容。
pub(crate) fn read(path: &Path) -> anyhow::Result<PackageVerification> {
    let bytes = files::read_bounded(path, MAX_RECEIPT_BYTES as u64)?;
    parse(&bytes)
}

/// 读取回执并对同一份字节计算摘要；解析与摘要不得分两次读取，否则被核对的与被记录的可能不是同一份。
fn read_with_digest(path: &Path) -> anyhow::Result<(PackageVerification, String)> {
    let bytes = files::read_bounded(path, MAX_RECEIPT_BYTES as u64)?;
    let receipt = parse(&bytes)?;
    Ok((receipt, sha256_bytes(&bytes)))
}

impl PackageVerification {
    /// 部署回执记录的身份；包名与提交已由 `check` 证明与解压目录清单相等，不重复记录。
    fn identity(&self, receipt_sha256: String) -> SourceVerification {
        SourceVerification {
            receipt_sha256,
            archive_sha256: self.archive_sha256.clone(),
            tag: self.tag.clone(),
            verified_at: self.verified_at,
        }
    }
}

/// deploy 的停机前门禁：新格式包必须同时给出外层摘要与回执并全部对上；旧格式包两者都缺时
/// 原样放行（0.1.9 之前的放行口径），给了回执就必须带摘要并全部对上。
///
/// 保护的不变量：回执证明的是外层压缩包，并记下该包内 `SHA256SUMS` 的摘要；解压目录的清单
/// 摘要与之相等，才说明正在部署的就是被验证过的那份内容，被替换的目录绕不过来源证明。失败关闭，
/// 不回显回执原文。核对通过且给了回执时返回该回执的身份（旧格式包无回执返回 None，不伪造），
/// 供成功的部署回执追溯。
pub(crate) fn require_source_binding(
    artifact: &Artifact,
    receipt_path: Option<&Path>,
    package_sha256: Option<&str>,
    now: Timestamp,
) -> anyhow::Result<Option<SourceVerification>> {
    if artifact.web_stack.is_some() && (receipt_path.is_none() || package_sha256.is_none()) {
        anyhow::bail!(
            "新格式发布包必须同时提供 --package-sha256（外层 tar.gz 的 SHA-256）与 \
             --verification-receipt（verify-deployment-package.sh --receipt 写出的验证回执）"
        );
    }
    let Some(receipt_path) = receipt_path else {
        return Ok(None);
    };
    let package_sha256 = package_sha256
        .context("提供 --verification-receipt 时必须同时提供外层 tar.gz 的 --package-sha256")?;
    if !is_lower_hex(package_sha256, 64) {
        anyhow::bail!("--package-sha256 必须是 64 位小写十六进制");
    }
    let (receipt, receipt_sha256) = read_with_digest(receipt_path)?;
    // 版本 1 回执绑定不了解压目录；制品内 CLI 与写版本 2 的脚本同一 tag，部署新格式包不接受它。
    if artifact.web_stack.is_some() && receipt.package_checksums_sha256.is_none() {
        anyhow::bail!(
            "验证回执缺少包内清单摘要（{SCHEMA_V1}）；请用待部署版本 tag 检出中的 \
             verify-deployment-package.sh 重新生成回执"
        );
    }
    check(artifact, Some(&receipt), package_sha256, now)?;
    Ok(Some(receipt.identity(receipt_sha256)))
}

/// 核对回执与已检查的制品、外层摘要的绑定。
///
/// 新格式包（带 `WEB-STACK.v1`）缺回执即拒；旧格式包回执可缺，给出则同样必须全部对上。
/// 外层摘要由调用方传入（`--package-sha256`），回执里的摘要必须与之相等，于是回执证明的
/// 就是正在部署的那个压缩包。回执带包内清单摘要时，解压目录必须与之一致。
pub(crate) fn check(
    artifact: &Artifact,
    receipt: Option<&PackageVerification>,
    package_sha256: &str,
    now: Timestamp,
) -> anyhow::Result<()> {
    let Some(receipt) = receipt else {
        if artifact.web_stack.is_some() {
            anyhow::bail!("新格式发布包必须提供来源验证回执");
        }
        return Ok(());
    };
    if receipt.archive_sha256 != package_sha256 {
        anyhow::bail!("验证回执的外层摘要与 --package-sha256 不一致");
    }
    if receipt.package != artifact.package || receipt.source_commit != artifact.source_commit {
        anyhow::bail!("验证回执的包名或提交与解压目录清单不一致");
    }
    if receipt
        .package_checksums_sha256
        .as_ref()
        .is_some_and(|digest| *digest != artifact.checksums_sha256)
    {
        anyhow::bail!("解压目录的 SHA256SUMS 与验证回执记录的不一致：目录不是从已验证的压缩包解出");
    }
    let version = web_stack::package_version(&artifact.package)?;
    if receipt.tag != format!("v{version}") {
        anyhow::bail!("验证回执的 tag 与包版本不一致");
    }
    if receipt.provenance != Provenance::Verified {
        anyhow::bail!("验证回执未经过来源证明（--offline 的回执不能作为部署依据）");
    }
    let expected_stack =
        artifact.web_stack.as_ref().map_or_else(|| "none".to_owned(), WebStackIdentity::id);
    if receipt.web_stack_id != expected_stack {
        anyhow::bail!("验证回执的 web_stack_id 与制品页面凭据不一致");
    }
    let age = now.signed_duration_since(receipt.verified_at);
    if age > MAX_AGE || age < Duration::zero() - MAX_FUTURE_SKEW {
        anyhow::bail!("验证回执已过期或时刻在未来，请重新验证");
    }
    Ok(())
}
