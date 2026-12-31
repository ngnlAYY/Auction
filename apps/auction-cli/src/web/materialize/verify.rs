//! 取回结果与磁盘 build 的核对：逐文件摘要、路径全集、数量与大小上限，以及源站身份。
//!
//! 任何不一致都失败：HTML fallback（缺失路径返回 200 入口页）、自动解压后的字节、同名异字节、
//! 漏一个 chunk 与清单外文件，都会在这里变成错误，调用方因此零安装、指针不变。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::Context;

use super::layout::{
    BuildManifest, FILES_DIR, INDEX_HTML, MANIFEST_FILE, MAX_FILE_BYTES, MAX_FILES,
    MAX_MANIFEST_BYTES, MAX_TOTAL_BYTES, Surface, validate_relative_path,
};
use crate::support::digest::sha256_bytes;
use crate::support::files;

pub(super) const MAX_DIRECTORY_DEPTH: usize = 64;

/// `--web-root` 必须是不含 `..`、带名称且从根目录起全部祖先可信（非符号链接、归 root 或
/// 当前账号、禁止 group/other 写入）的绝对路径。
pub(super) fn require_trusted_web_root(web_root: &Path) -> anyhow::Result<()> {
    if web_root.file_name().is_none() {
        anyhow::bail!("--web-root 必须是带名称的绝对路径：{}", web_root.display());
    }
    files::require_trusted_directory(web_root, "--web-root")?;
    Ok(())
}
/// 单个取回文件的字节必须等于清单摘要。
pub(super) fn verify_file(path: &str, expected_sha256: &str, bytes: &[u8]) -> anyhow::Result<()> {
    if sha256_bytes(bytes) != expected_sha256 {
        anyhow::bail!("取回的文件摘要与清单不符：{path}");
    }
    Ok(())
}

/// 旧 Dioxus 页面的 CSP，与 `auction-http` 的 `DIOXUS_CONTENT_SECURITY_POLICY` 逐字节相同。
/// 该常量是私有的，CLI 不为它依赖整个 HTTP crate；测试对照真实的安全头输出防止两处漂移。
pub(super) const DIOXUS_CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'self'; ",
    "script-src 'self' 'unsafe-eval' 'wasm-unsafe-eval'; ",
    "style-src 'self' 'unsafe-inline'; ",
    "object-src 'none'; ",
    "base-uri 'self'; ",
    "form-action 'self'; ",
    "frame-ancestors 'none'",
);

/// 入口页响应的 CSP 必须逐字节等于旧 Dioxus 的策略：不等说明源站不是旧 Dioxus 二进制
/// （例如 Solid 或被前置代理改写），网络上看到的值不作为信任来源，只用来拒绝。
pub(super) fn verify_index_policy(policy: Option<&str>) -> anyhow::Result<()> {
    match policy {
        Some(DIOXUS_CONTENT_SECURITY_POLICY) => Ok(()),
        Some(_) => {
            anyhow::bail!("入口页的 CSP 不等于旧 Dioxus 页面的策略：源站不是旧 Dioxus 二进制")
        }
        None => anyhow::bail!("入口页响应缺少 Content-Security-Policy"),
    }
}

/// 已核对的磁盘 build：清单与入口 HTML 摘要。
#[derive(Debug)]
pub(super) struct BuildFacts {
    pub(super) manifest: BuildManifest,
    pub(super) index_sha256: String,
}

/// 逐项核对 `<surface_root>/<build_id>`：清单头与目录一致、路径集合与磁盘完全相同、每个文件的
/// 摘要等于清单；符号链接与特殊文件一律拒绝。
pub(super) fn verify_build_dir(
    surface_root: &Path,
    surface: Surface,
    build_id: &str,
) -> anyhow::Result<BuildFacts> {
    let build_root = surface_root.join(build_id);
    require_real_directory(&build_root)?;
    let text = files::read_bounded(&build_root.join(MANIFEST_FILE), MAX_MANIFEST_BYTES)?;
    let text = String::from_utf8(text).context("清单不是 UTF-8")?;
    let manifest = BuildManifest::parse(&text)?;
    if manifest.surface != surface || manifest.build_id != build_id {
        anyhow::bail!("清单的 surface 或 build_id 与所在目录不符：{build_id}");
    }
    if manifest.files.len() > MAX_FILES {
        anyhow::bail!("清单文件数超过上限：{build_id}");
    }
    let listed: BTreeSet<&str> = manifest.files.iter().map(|file| file.path.as_str()).collect();
    if listed.len() != manifest.files.len() {
        anyhow::bail!("清单路径重复登记：{build_id}");
    }
    if !listed.contains(INDEX_HTML) {
        anyhow::bail!("清单缺少 {INDEX_HTML}：{build_id}");
    }

    let files_root = build_root.join(FILES_DIR);
    require_real_directory(&files_root)?;
    let mut on_disk = Vec::new();
    walk(&files_root, "", 0, &mut on_disk)?;
    if let Some(extra) = on_disk.iter().find(|path| !listed.contains(path.as_str())) {
        anyhow::bail!("build 目录存在清单外的文件：{extra}");
    }
    let mut total = 0_u64;
    for file in &manifest.files {
        validate_relative_path(&file.path)?;
        let bytes = files::read_bounded(&files_root.join(&file.path), MAX_FILE_BYTES)
            .with_context(|| format!("清单登记的文件缺失或不可读：{}", file.path))?;
        total += bytes.len() as u64;
        if total > MAX_TOTAL_BYTES {
            anyhow::bail!("build 总字节超过上限：{build_id}");
        }
        verify_file(&file.path, &file.sha256, &bytes)?;
    }
    let index_sha256 = manifest
        .files
        .iter()
        .find(|file| file.path == INDEX_HTML)
        .map(|file| file.sha256.clone())
        .context("清单缺少入口页")?;
    Ok(BuildFacts { manifest, index_sha256 })
}

/// 两个 build 在同一路径上字节必须相同（入口页按入口类别选择，不参与比较）。
pub(super) fn reject_conflicts(left: &BuildManifest, right: &BuildManifest) -> anyhow::Result<()> {
    let right_digests: BTreeMap<&str, &str> =
        right.files.iter().map(|file| (file.path.as_str(), file.sha256.as_str())).collect();
    for file in &left.files {
        // 与服务端挂载加载器一致：入口文档及其预压缩副本按入口类别各自取用，不走跨 build 路径回退。
        if file.path == INDEX_HTML || file.path == "index.html.br" {
            continue;
        }
        if right_digests.get(file.path.as_str()).is_some_and(|digest| *digest != file.sha256) {
            anyhow::bail!("两个 build 在同一路径上字节不同：{}", file.path);
        }
    }
    Ok(())
}

/// 目录必须是真实目录：符号链接可以把挂载根指到任意位置，一律拒绝。
pub(super) fn require_real_directory(path: &Path) -> anyhow::Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("读取目录元数据失败：{}", path.display()))?;
    if metadata.is_dir() {
        Ok(())
    } else {
        anyhow::bail!("必须是真实目录（不得是符号链接或文件）：{}", path.display())
    }
}

/// 递归列出 `files/` 下的普通文件；符号链接、特殊文件与过深目录直接失败。
fn walk(
    directory: &Path,
    prefix: &str,
    depth: usize,
    found: &mut Vec<String>,
) -> anyhow::Result<()> {
    if depth > MAX_DIRECTORY_DEPTH {
        anyhow::bail!("build 目录深度超过 {MAX_DIRECTORY_DEPTH} 上限：{prefix}");
    }
    let entries = fs::read_dir(directory)
        .with_context(|| format!("读取目录失败：{}", directory.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("读取目录项失败：{}", directory.display()))?;
        let name = entry.file_name();
        let name = name.to_str().context("目录项名称不是 UTF-8")?;
        let relative = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
        let file_type = entry.file_type().context("读取文件类型失败")?;
        if file_type.is_dir() {
            let child_depth = depth + 1;
            if child_depth > MAX_DIRECTORY_DEPTH {
                anyhow::bail!("build 目录深度超过 {MAX_DIRECTORY_DEPTH} 上限：{relative}");
            }
            walk(&entry.path(), &relative, child_depth, found)?;
        } else if file_type.is_file() {
            if found.len() >= MAX_FILES {
                anyhow::bail!("build 目录文件数超过上限");
            }
            found.push(relative);
        } else {
            anyhow::bail!("build 目录含符号链接或特殊文件：{relative}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use uuid::Uuid;

    use super::super::layout::{BuildManifest, ManifestFile, Stack, Surface};
    use super::{MAX_DIRECTORY_DEPTH, reject_conflicts, require_trusted_web_root, walk};

    fn manifest(marker: &str, asset: &str) -> BuildManifest {
        let files = [("index.html", marker), ("index.html.br", marker), ("assets/a.js", asset)]
            .into_iter()
            .map(|(path, digest)| ManifestFile {
                path: path.to_owned(),
                sha256: digest.to_owned(),
                brotli_entity: path.ends_with(".br"),
            })
            .collect();
        BuildManifest {
            surface: Surface::Public,
            build_id: marker.to_owned(),
            stack: Stack::Solid,
            payload_sha256: marker.to_owned(),
            files,
        }
    }

    #[test]
    fn conflicts_ignore_the_entry_document_and_its_precompressed_copy() {
        reject_conflicts(&manifest("old", "same"), &manifest("new", "same"))
            .expect("入口页及其预压缩副本允许不同");
        assert!(reject_conflicts(&manifest("old", "one"), &manifest("new", "two")).is_err());
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("auction-web-verify-{}", Uuid::new_v4()));
            fs::create_dir(&path).expect("建立测试目录");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .expect("设置测试目录权限");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn walk_enforces_maximum_directory_depth() {
        let root = TempDir::new();
        let mut cursor = root.0.clone();
        for depth in 1..=MAX_DIRECTORY_DEPTH {
            cursor.push(format!("d{depth}"));
            fs::create_dir(&cursor).expect("建立嵌套目录");
        }
        fs::write(cursor.join("index.html"), b"ok").expect("写入边界文件");

        let mut found = Vec::new();
        walk(&root.0, "", 0, &mut found).expect("恰达深度上限应通过");
        assert_eq!(found.len(), 1);

        let too_deep = cursor.join("too-deep");
        fs::create_dir(&too_deep).expect("建立超深目录");
        let mut rejected = Vec::new();
        let error = walk(&root.0, "", 0, &mut rejected).expect_err("超过深度上限必须拒绝");
        assert!(format!("{error:#}").contains("深度超过"), "{error:#}");
    }

    #[test]
    fn require_trusted_web_root_accepts_trusted_absolute_dir_and_rejects_unsafe_paths() {
        let root = TempDir::new();
        let trusted = root.0.join("mount");
        fs::create_dir(&trusted).expect("建立受信任目录");
        fs::set_permissions(&trusted, fs::Permissions::from_mode(0o755))
            .expect("设置受信任目录权限");
        require_trusted_web_root(&trusted).expect("受信任绝对路径应通过");

        assert!(require_trusted_web_root(Path::new("/")).is_err());
        assert!(require_trusted_web_root(Path::new("relative/web")).is_err());
        assert!(require_trusted_web_root(&trusted.join("..").join("mount")).is_err());

        let symlink = root.0.join("link-root");
        std::os::unix::fs::symlink(&trusted, &symlink).expect("建立符号链接");
        assert!(require_trusted_web_root(&symlink).is_err());

        let writable = root.0.join("writable-ancestor");
        fs::create_dir(&writable).expect("建立可写祖先");
        fs::set_permissions(&writable, fs::Permissions::from_mode(0o775)).expect("设置 0775");
        let child = writable.join("mount");
        fs::create_dir(&child).expect("建立子目录");
        assert!(require_trusted_web_root(&child).is_err());
    }
}
