use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use super::web_stack_tests::Fixture;
use super::{CHECKSUMS, inspect, read_member};
use crate::support::digest::sha256_bytes;

#[test]
fn valid_release_package_passes() {
    let root = Fixture::legacy().build();
    let artifact = inspect(root.path()).expect("自洽发布包必须通过");
    assert_eq!(artifact.source_commit, "a".repeat(40));
    assert_ne!(artifact.public_payload_sha256, artifact.admin_payload_sha256);
    assert_eq!(artifact.cli_sha256(), sha256_bytes(b"auction-cli").as_str());
    assert!(artifact.binary("auction-worker").is_some());
}

#[test]
fn candidate_package_is_rejected() {
    let root = Fixture::legacy().build();
    let manifest_path = root.path().join("RELEASE-MANIFEST.v1");
    let manifest = fs::read_to_string(manifest_path).expect("读取发布清单");
    let candidate = manifest.replace(
        "package=auction-rust-0.1.0-aaaaaaaaaaaa\n",
        "package=auction-rust-0.1.0-aaaaaaaaaaaa-candidate\n",
    );
    assert_ne!(candidate, manifest);
    root.write("RELEASE-MANIFEST.v1", candidate.as_bytes(), 0o644);
    assert!(inspect(root.path()).is_err());
}

#[test]
fn mutated_binary_or_missing_file_is_rejected() {
    let root = Fixture::legacy().build();
    root.write("bin/auction-cli", b"tampered", 0o755);
    assert!(inspect(root.path()).is_err());

    let root = Fixture::legacy().build();
    fs::remove_file(root.path().join("docs/WEB-ADMIN-SHA256")).expect("删除标记");
    assert!(inspect(root.path()).is_err());

    let root = Fixture::legacy().build();
    root.write("docs/extra.md", b"extra", 0o644);
    assert!(inspect(root.path()).is_err());
}

#[test]
fn excessive_artifact_directory_depth_is_rejected() {
    let root = Fixture::legacy().build();
    let mut directory = root.path().to_path_buf();
    for _ in 0..=super::MAX_DIRECTORY_DEPTH {
        directory.push("nested");
        fs::create_dir(&directory).expect("建立嵌套制品目录");
    }
    assert!(inspect(root.path()).is_err());
}

#[test]
fn excessive_artifact_directory_count_is_rejected() {
    let root = Fixture::legacy().build();
    for index in 0..super::MAX_DIRECTORIES {
        let path = root.path().join(format!("nested-{index:04}"));
        fs::create_dir(path).expect("建立制品目录");
    }
    assert!(inspect(root.path()).is_err());
}

#[test]
fn manifest_and_payload_inconsistencies_are_rejected() {
    let root = Fixture::legacy().build();
    root.write("docs/WEB-PUBLIC-MANIFEST.v1", b"schema=auction-web-assets/1\nsurface=public\nprofile=wasm-release\npayload_sha256=0000000000000000000000000000000000000000000000000000000000000000\n", 0o644);
    assert!(inspect(root.path()).is_err());

    let root = Fixture::legacy().build();
    root.write(
        "docs/DEPENDENCIES.md",
        format!("- Source commit：`{}`\n- Source worktree：`dirty`\n", "a".repeat(40)).as_bytes(),
        0o644,
    );
    // DEPENDENCIES 变更会同时改变摘要；这里必须重算 SHA256SUMS 才能命中工作树判定。
    let mut sums = String::new();
    for (relative, bytes, _) in members(root.path()) {
        sums.push_str(&format!("{}  {relative}\n", sha256_bytes(&bytes)));
    }
    root.write(CHECKSUMS, sums.as_bytes(), 0o644);
    assert!(inspect(root.path()).is_err());
}

#[test]
fn checksum_self_entry_is_rejected() {
    let root = Fixture::legacy().build();
    let checksums = fs::read_to_string(root.path().join(CHECKSUMS)).expect("读取 SHA256SUMS");
    let updated = format!("{checksums}{}  {CHECKSUMS}\n", "0".repeat(64));
    root.write(CHECKSUMS, updated.as_bytes(), 0o644);
    assert!(inspect(root.path()).is_err());
}

fn members(root: &Path) -> Vec<(String, Vec<u8>, u32)> {
    let mut result = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).expect("读取目录").flatten() {
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).expect("读取元数据");
            if metadata.is_dir() {
                pending.push(path);
                continue;
            }
            let relative =
                path.strip_prefix(root).expect("相对路径").to_str().expect("UTF-8").to_owned();
            if relative == CHECKSUMS {
                continue;
            }
            result.push((
                relative,
                fs::read(&path).expect("读取文件"),
                metadata.permissions().mode() & 0o777,
            ));
        }
    }
    result
}

#[test]
fn package_name_and_modes_are_enforced() {
    let root = Fixture::legacy().build();
    let text = fs::read_to_string(root.path().join("RELEASE-MANIFEST.v1"))
        .expect("读取清单")
        .replace("auction-rust-0.1.0-", "auction-rust-0.1.0-single-");
    root.write("RELEASE-MANIFEST.v1", text.as_bytes(), 0o644);
    let mut sums = String::new();
    for (relative, bytes, _) in members(root.path()) {
        sums.push_str(&format!("{}  {relative}\n", sha256_bytes(&bytes)));
    }
    root.write(CHECKSUMS, sums.as_bytes(), 0o644);
    assert!(inspect(root.path()).is_err());
}

#[test]
fn symlinks_are_rejected() {
    let root = Fixture::legacy().build();
    std::os::unix::fs::symlink("/etc/hostname", root.path().join("docs/link"))
        .expect("建立符号链接");
    assert!(inspect(root.path()).is_err());
}

#[test]
fn read_member_rejects_a_symlink_at_open_time() {
    let root = Fixture::legacy().build();
    symlink("WEB-PUBLIC-SHA256", root.path().join("docs/link")).expect("建立符号链接");
    assert!(read_member(root.path(), "docs/link").is_err());
}
