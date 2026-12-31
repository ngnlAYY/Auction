//! 来源验证回执核对的核心测试：回执必须绑定外层摘要与解压目录清单，新格式包缺回执即拒。

use std::path::Path;

use auction_time::{Duration, Timestamp};

use super::package_receipt::{
    PackageVerification, Provenance, check, parse, require_source_binding,
};
use super::web_stack_tests::Fixture;
use super::{Artifact, WebStackIdentity, inspect_at};
use crate::support::digest::sha256_bytes;

type Mutation = Box<dyn Fn(&mut PackageVerification)>;

const OUTER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const NOW: &str = "2026-11-24T12:00:00Z";

fn now() -> Timestamp {
    Timestamp::parse_from_rfc3339(NOW).expect("固定时刻")
}

fn artifact(fixture: &Fixture) -> (Artifact, super::web_stack_tests::TempRoot) {
    let root = fixture.build();
    (inspect_at(root.path(), "0.1.9").expect("自洽发布包"), root)
}

fn receipt(artifact: &Artifact, version: &str) -> PackageVerification {
    PackageVerification {
        archive_sha256: OUTER.to_owned(),
        package: artifact.package.clone(),
        source_commit: artifact.source_commit.clone(),
        tag: format!("v{version}"),
        provenance: Provenance::Verified,
        web_stack_id: artifact
            .web_stack
            .as_ref()
            .map_or_else(|| "none".to_owned(), WebStackIdentity::id),
        verified_at: now() - Duration::hours(1),
        package_checksums_sha256: Some(artifact.checksums_sha256.clone()),
    }
}

#[test]
fn matching_receipt_passes_and_new_format_requires_one() {
    let fixture = Fixture::solid();
    let (artifact, _root) = artifact(&fixture);
    let good = receipt(&artifact, fixture.version);
    check(&artifact, Some(&good), OUTER, now()).expect("绑定一致的回执必须通过");
    assert!(check(&artifact, None, OUTER, now()).is_err(), "新格式包缺回执必须拒绝");
}

#[test]
fn old_format_package_may_omit_the_receipt_but_a_given_one_is_still_bound() {
    // 旧版本 Rust 包：无页面凭据。
    let legacy = Fixture::legacy();
    let (artifact, _root) = artifact(&legacy);
    check(&artifact, None, OUTER, now()).expect("旧格式包可无回执");
    let mut stale = receipt(&artifact, legacy.version);
    stale.archive_sha256 = "2".repeat(64);
    assert!(check(&artifact, Some(&stale), OUTER, now()).is_err());
}

#[test]
fn receipt_bindings_are_enforced() {
    let fixture = Fixture::solid();
    let (artifact, _root) = artifact(&fixture);
    let good = receipt(&artifact, fixture.version);
    let cases: [(&str, Mutation); 9] = [
        ("外层摘要不符", Box::new(|r| r.archive_sha256 = "2".repeat(64))),
        ("包名不符", Box::new(|r| r.package.push_str("-x"))),
        ("提交不符", Box::new(|r| r.source_commit = "c".repeat(40))),
        ("解压目录清单不符", Box::new(|r| r.package_checksums_sha256 = Some("3".repeat(64)))),
        ("tag 不符", Box::new(|r| r.tag = "v9.9.9".to_owned())),
        ("来源证明被跳过", Box::new(|r| r.provenance = Provenance::Skipped)),
        ("页面栈标识不符", Box::new(|r| r.web_stack_id = "none".to_owned())),
        ("回执过期", Box::new(|r| r.verified_at = now() - Duration::hours(25))),
        ("回执时刻在未来", Box::new(|r| r.verified_at = now() + Duration::hours(1))),
    ];
    for (name, mutate) in cases {
        let mut bad = good.clone();
        mutate(&mut bad);
        assert!(check(&artifact, Some(&bad), OUTER, now()).is_err(), "{name}必须拒绝");
    }
}

#[test]
fn receipt_text_is_strictly_parsed() {
    let text = format!(
        "schema=auction-package-verification/2\narchive_sha256={OUTER}\npackage=auction-rust-0.2.0-aaaaaaaaaaaa\nsource_commit={}\ntag=v0.2.0\nprovenance=verified\nweb_stack_id=public-solid_admin-solid\nverified_at={NOW}\npackage_checksums_sha256={OUTER}\n",
        "a".repeat(40)
    );
    let parsed = parse(text.as_bytes()).expect("脚本写出的回执必须能解析");
    assert_eq!(parsed.provenance, Provenance::Verified);
    assert_eq!(parsed.verified_at, now());
    assert_eq!(parsed.package_checksums_sha256.as_deref(), Some(OUTER));
    // 旧 tag 脚本写出的版本 1 仍能读取，只是没有包内清单摘要。
    let tail = format!("package_checksums_sha256={OUTER}\n");
    let old = text.replace("verification/2", "verification/1").replace(&tail, "");
    assert!(parse(old.as_bytes()).expect("版本 1 回执").package_checksums_sha256.is_none());
    for bad in [
        text.replace(&tail, ""),
        text.replace("verification/2", "verification/1"),
        text.replace("provenance=verified", "provenance=maybe"),
        text.replace("tag=v0.2.0\nprovenance=verified\n", "provenance=verified\ntag=v0.2.0\n"),
        text.replace(
            "web_stack_id=public-solid_admin-solid",
            "web_stack_id=public-solid_admin-dioxus",
        ),
        text.replace(NOW, "not-a-time"),
        format!("{text}extra=1\n"),
        text.trim_end().to_owned(),
    ] {
        assert!(parse(bad.as_bytes()).is_err());
    }
}

/// 把回执按 `verify-deployment-package.sh --receipt` 的格式写到制品根目录旁的测试文件。
fn write_receipt(dir: &Path, receipt: &PackageVerification) -> std::path::PathBuf {
    let text = format!(
        "schema=auction-package-verification/2\narchive_sha256={}\npackage={}\nsource_commit={}\n\
         tag={}\nprovenance=verified\nweb_stack_id={}\nverified_at=2026-11-24T11:00:00Z\n\
         package_checksums_sha256={}\n",
        receipt.archive_sha256,
        receipt.package,
        receipt.source_commit,
        receipt.tag,
        receipt.web_stack_id,
        receipt.package_checksums_sha256.as_deref().expect("版本 2 回执带清单摘要")
    );
    let path = dir.join("verification-receipt.test");
    std::fs::write(&path, text).expect("写入回执");
    path
}

#[test]
fn deploy_gate_requires_receipt_and_digest_for_new_format_package() {
    let fixture = Fixture::solid();
    let (artifact, root) = artifact(&fixture);
    let path = write_receipt(root.path(), &receipt(&artifact, fixture.version));
    let identity = require_source_binding(&artifact, Some(&path), Some(OUTER), now())
        .expect("齐全且匹配应通过")
        .expect("给了回执就返回其身份");
    // 记录的摘要必须是被核对的那份回执字节的摘要，而不是外层包摘要。
    let bytes = std::fs::read(&path).expect("读回回执");
    assert_eq!(identity.receipt_sha256, sha256_bytes(&bytes));
    assert_ne!(identity.receipt_sha256, identity.archive_sha256);
    assert_eq!(identity.archive_sha256, OUTER);
    assert_eq!(identity.tag, format!("v{}", fixture.version));
    assert!(require_source_binding(&artifact, None, Some(OUTER), now()).is_err(), "缺回执");
    assert!(require_source_binding(&artifact, Some(&path), None, now()).is_err(), "缺摘要");
    let other = "2".repeat(64);
    assert!(require_source_binding(&artifact, Some(&path), Some(&other), now()).is_err());
    let later = now() + Duration::hours(25);
    assert!(require_source_binding(&artifact, Some(&path), Some(OUTER), later).is_err(), "过期");
    // 版本 1 回执绑定不了解压目录，部署新格式包不接受。
    let text = std::fs::read_to_string(&path).expect("读回回执文本");
    let old = text
        .replace("verification/2", "verification/1")
        .replace(&format!("package_checksums_sha256={}\n", artifact.checksums_sha256), "");
    std::fs::write(&path, old).expect("改写为版本 1");
    assert!(require_source_binding(&artifact, Some(&path), Some(OUTER), now()).is_err(), "版本 1");
}

#[test]
fn deploy_gate_keeps_old_format_package_without_receipt_allowed() {
    let legacy = Fixture::legacy();
    let (artifact, root) = artifact(&legacy);
    let none = require_source_binding(&artifact, None, None, now()).expect("旧格式包两者皆缺放行");
    assert!(none.is_none(), "无回执不得伪造来源验证身份");
    let path = write_receipt(root.path(), &receipt(&artifact, legacy.version));
    assert!(require_source_binding(&artifact, Some(&path), None, now()).is_err(), "给回执缺摘要");
    let given =
        require_source_binding(&artifact, Some(&path), Some(OUTER), now()).expect("给了且对上");
    assert!(given.is_some());
}
