//! `auction-cli web verify | materialize-legacy | install | switch | status`：页面静态挂载的物化与切换。
//!
//! 旧 Dioxus 壳的字节从旧正式二进制的回环源站按旧包清单逐文件取回、全部核对通过后才安装成只读
//! build；入口指针只由 `switch` 与首次 `install` 原子写入，`RECEIPT.v1` 随之重写。命令不连接数据库、
//! 不停服务；服务启动时一次性读取挂载与回执，切换后须重启 Public/Admin。
//!
//! 旧页面文件按原相对路径存放在 build 的 `files/` 下，服务按 URL 精确查表，原指纹 URL 别名由存放
//! 路径本身给出。

mod export;
mod fetch;
mod install;
mod layout;
mod package;
mod payload;
mod pointer;
mod receipt;
#[cfg(test)]
mod tests;
mod verify;

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use auction_integrations::{WebFetchClient, WebFetchPolicy};
use auction_time::Timestamp;
use serde_json::json;

use self::install::{InstallFile, Installed, NewBuild, ensure_surface_root, install_build};
use self::layout::{Stack, validate_build_id};
use self::package::verify_package;
use self::payload::PayloadList;
use self::pointer::SwitchPlan;
use self::receipt::{BinaryRecord, PackageRecord, PendingPointers};
use crate::app::{print_json, progress};
use crate::cli::{InstallArgs, MaterializeLegacyArgs, SwitchArgs, VerifyArgs, WebCommand};
use crate::deploy::artifact::{self, WebStackIdentity};
use crate::support::files;

pub(crate) use self::layout::Surface;
pub(crate) use self::pointer::{SwitchSurface, SwitchTarget};

/// 页面摘要清单自身的读取上限。
const MAX_LIST_BYTES: u64 = 4 << 20;

pub(crate) async fn run(command: WebCommand) -> anyhow::Result<()> {
    match command {
        WebCommand::Verify(args) => verify(&args),
        WebCommand::MaterializeLegacy(args) => materialize_legacy(&args).await,
        WebCommand::Install(args) => install_new(&args),
        WebCommand::Switch(args) => switch(&args),
        WebCommand::Status(args) => print_json(&pointer::status(&args.web_root)?),
        WebCommand::DrillVerify(args) => {
            crate::web::drill::run(&args.receipt, &args.receipt_sha256, &args.web_root)
        }
    }
}

fn verify(args: &VerifyArgs) -> anyhow::Result<()> {
    let verified = verify_package(args, Timestamp::now())?;
    print_json(&json!({
        "package": verified.artifact.package,
        "source_commit": verified.artifact.source_commit,
        "tag": verified.tag,
        "archive_sha256": verified.archive_sha256,
        "web_stack": verified.artifact.web_stack.as_ref().map(WebStackIdentity::projection),
        "verified_at": verified.verified_at.to_rfc3339(),
    }))
}

/// 旧 Dioxus 壳物化：旧包验过 → 逐文件取回并核对 → 安装只读 build；不改入口指针。
async fn materialize_legacy(args: &MaterializeLegacyArgs) -> anyhow::Result<()> {
    let list = read_legacy_list(&args.old_package_dir, args.surface)?;
    progress(format!(
        "从 {} 取回旧 {} 页面 {} 个文件",
        args.origin_url,
        args.surface.as_str(),
        list.files.len()
    ));
    let outcome = materialize(
        &args.web_root,
        args.surface,
        &args.old_build_id,
        &args.origin_url,
        &list,
        WebFetchPolicy::default(),
    )
    .await?;
    print_json(&json!({
        "surface": args.surface.as_str(),
        "build_id": args.old_build_id,
        "stack": Stack::Dioxus.as_str(),
        "payload_sha256": list.payload_sha256,
        "files": list.files.len(),
        "installed": matches!(outcome, Installed::Created),
        "pointer_changed": false,
    }))
}

/// 全部取回并核对通过之后才写盘：任何一个文件不符都在安装之前失败，磁盘与指针保持原样。
async fn materialize(
    web_root: &Path,
    surface: Surface,
    old_build_id: &str,
    origin: &url::Url,
    list: &PayloadList,
    policy: WebFetchPolicy,
) -> anyhow::Result<Installed> {
    verify::require_trusted_web_root(web_root)?;
    let _lock = lock_web_root(web_root)?;
    validate_build_id(old_build_id)?;
    let client = WebFetchClient::new(origin, policy)?;
    let files: Vec<InstallFile> = fetch::fetch_all(&client, list).await?;
    let build = NewBuild {
        surface,
        build_id: old_build_id.to_owned(),
        stack: Stack::Dioxus,
        payload_sha256: list.payload_sha256.clone(),
        files,
    };
    install_build(web_root, &build)
}

/// 旧包必须先经制品校验（来源摘要、成员与权限），且是旧格式；摘要清单的摘要与包校验结果一致。
fn read_legacy_list(old_package_dir: &Path, surface: Surface) -> anyhow::Result<PayloadList> {
    let package = artifact::inspect(old_package_dir).context("旧正式包校验失败")?;
    if package.web_stack.is_some() {
        anyhow::bail!("旧壳必须来自旧格式（Rust 版）正式包，不是新格式的 Solid 包");
    }
    let list_path = old_package_dir.join(format!("docs/WEB-{}-SHA256", surface.upper()));
    let list = PayloadList::parse(&files::read_bounded(&list_path, MAX_LIST_BYTES)?)?;
    let declared = match surface {
        Surface::Public => &package.public_payload_sha256,
        Surface::Admin => &package.admin_payload_sha256,
    };
    if list.payload_sha256 != *declared {
        anyhow::bail!("旧包的页面摘要清单与包校验结果不一致：{}", surface.as_str());
    }
    Ok(list)
}

/// 把新版正式包的两端导出树装成只读 build；两端都读取并核对完才开始写入。首次安装时
/// 建立入口指针（默认与独立入口都是新 build），已有指针则保持不变，须用 `switch` 换入。
/// 旧壳已物化时同时写页面栈回执；否则不写回执（启用校验随后失败关闭）。
fn install_new(args: &InstallArgs) -> anyhow::Result<()> {
    if !args.install_dir.is_absolute() {
        anyhow::bail!("--install-dir 必须是绝对路径");
    }
    verify::require_trusted_web_root(&args.web_root)?;
    let _lock = lock_web_root(&args.web_root)?;
    let verified = verify_package(&args.package, Timestamp::now())?;
    let identity =
        verified.artifact.web_stack.as_ref().context("发布包没有页面凭据 docs/WEB-STACK.v1")?;
    let mut builds = Vec::new();
    for (surface, payload_sha256) in [
        (Surface::Public, &identity.public_payload_sha256),
        (Surface::Admin, &identity.admin_payload_sha256),
    ] {
        let list_path =
            args.package.artifact_dir.join(format!("docs/WEB-{}-SHA256", surface.upper()));
        let list = PayloadList::parse(&files::read_bounded(&list_path, MAX_LIST_BYTES)?)?;
        builds.push(export::read_export_tree(
            &args.package.artifact_dir,
            surface,
            &list,
            &identity.build_id,
            payload_sha256,
        )?);
    }
    let mut report = Vec::new();
    for build in &builds {
        let outcome = install_build(&args.web_root, build)?;
        let surface_root = ensure_surface_root(&args.web_root, build.surface)?;
        let pointer_created = pointer::init_pointer(&surface_root, build.surface, &build.build_id)?;
        report.push(json!({
            "surface": build.surface.as_str(),
            "build_id": build.build_id,
            "files": build.files.len(),
            "installed": matches!(outcome, Installed::Created),
            "pointer_created": pointer_created,
        }));
    }
    // 同一份实物重复 install 不刷新首次安装时刻；换了实物（或旧格式回执无法解析）才取当前时刻。
    let installed_at = match receipt::read_package(&args.web_root) {
        Ok(Some(previous)) if previous.archive_sha256 == verified.archive_sha256 => {
            previous.installed_at
        }
        _ => Timestamp::now(),
    };
    let package = PackageRecord {
        installed_at,
        package: verified.artifact.package.clone(),
        source_commit: verified.artifact.source_commit.clone(),
        tag: verified.tag.clone(),
        archive_sha256: verified.archive_sha256.clone(),
        binaries: binaries_of(&verified.artifact, &args.install_dir),
    };
    let receipt = match receipt::render(
        &package,
        &args.web_root,
        PendingPointers::default(),
        Timestamp::now(),
    ) {
        Ok(value) => {
            receipt::write(&args.web_root, &value)?;
            json!({ "written": true })
        }
        // 缺旧壳等：不写回执，启用校验会因缺回执失败关闭；安装本身已完成。
        Err(error) => json!({ "written": false, "reason": format!("{error:#}") }),
    };
    print_json(&json!({ "builds": report, "receipt": receipt }))
}

/// 回执登记的程序：分体包的四个程序按实际服务路径与已校验摘要；`auction-server` 登记为空。
fn binaries_of(
    package: &artifact::Artifact,
    install_dir: &Path,
) -> BTreeMap<String, Option<BinaryRecord>> {
    let mut binaries: BTreeMap<String, Option<BinaryRecord>> = package
        .binaries
        .iter()
        .map(|binary| {
            let record = BinaryRecord {
                path: install_dir.join(binary.name).display().to_string(),
                sha256: binary.sha256.clone(),
            };
            (binary.name.to_owned(), Some(record))
        })
        .collect();
    binaries.insert("auction-server".to_owned(), None);
    binaries
}

/// 切换入口指针并重写回执。支持单端或双端原子同切（`--surface all`，解决 Solid `B1 -> B2` 升级死锁）：
/// 写盘前先核对双端目标 `independent_build_id` 一致性，写盘顺序保证回执从不声称“Solid 入口”而指针实际在旧壳：
/// 回切旧壳先写回执（启用校验随即拒绝）再换指针，换入 Solid 先换指针再写回执；多端写入或回执落盘失败时回滚已换指针。
fn switch(args: &SwitchArgs) -> anyhow::Result<()> {
    verify::require_trusted_web_root(&args.web_root)?;
    let _lock = lock_web_root(&args.web_root)?;
    let targets = args.surface.surfaces();
    let mut planned = Vec::with_capacity(targets.len());
    for &surface in targets {
        let plan =
            pointer::plan_switch_with_previous(&args.web_root, surface, args.to, &args.build_id)?;
        planned.push((surface, plan));
    }
    if let [(_, first), (_, second)] = planned.as_slice()
        && first.next.independent_build_id != second.next.independent_build_id
    {
        anyhow::bail!("Public 与 Admin 的目标 Solid build 不是同一个 build_id，拒绝切换");
    }
    let mut pending = PendingPointers::default();
    for (surface, plan) in &planned {
        pending.set(*surface, &plan.next);
    }
    let previous_receipt = receipt::read_raw(&args.web_root)?;
    let receipt = match receipt::read_package(&args.web_root)? {
        Some(package) => {
            Some(receipt::render(&package, &args.web_root, pending, Timestamp::now())?)
        }
        None => None,
    };
    let write_receipt =
        || receipt.as_ref().map_or(Ok(()), |value| receipt::write(&args.web_root, value));

    match args.to {
        SwitchTarget::Old => {
            // 回执可能在改名之后的目录同步上失败，新内容已经可见，同样要回滚。
            if let Err(error) = write_receipt() {
                return Err(rollback_receipt(&args.web_root, previous_receipt.as_deref(), error));
            }
            if let Err(error) = write_planned_pointers(&args.web_root, &planned) {
                // 有一端的指针退不回去时保留新回执：不能让回执声称 Solid 而指针在旧壳。
                if !planned
                    .iter()
                    .all(|(surface, plan)| holds_previous(&args.web_root, *surface, plan))
                {
                    return Err(error.context("入口指针未全部退回，页面栈回执保持旧壳记录"));
                }
                return Err(rollback_receipt(&args.web_root, previous_receipt.as_deref(), error));
            }
        }
        SwitchTarget::New => {
            write_planned_pointers(&args.web_root, &planned)?;
            if let Err(error) = write_receipt() {
                // 先恢复回执再退指针：回执恢复不了时保持新指针，不能让回执声称 Solid 而指针在旧壳。
                return Err(match restore_receipt(&args.web_root, previous_receipt.as_deref()) {
                    Ok(()) => rollback_pointers(&args.web_root, &planned, error),
                    Err(restore) => error.context(format!(
                        "且回滚页面栈回执失败，入口指针保持新 build：{restore:#}"
                    )),
                });
            }
        }
    }
    progress("入口指针已原子替换；Public/Admin 须重启后生效");
    let (_, primary) = &planned[0];
    if planned.len() == 1 {
        print_json(&json!({
            "surface": args.surface.as_str(),
            "build_id": primary.next.build_id,
            "stack": primary.next.stack.as_str(),
            "independent_build_id": primary.next.independent_build_id,
            "receipt_rewritten": receipt.is_some(),
        }))
    } else {
        let surfaces: serde_json::Map<String, serde_json::Value> = planned
            .iter()
            .map(|(surface, plan)| {
                (
                    surface.as_str().to_owned(),
                    json!({
                        "build_id": plan.next.build_id,
                        "stack": plan.next.stack.as_str(),
                        "independent_build_id": plan.next.independent_build_id,
                    }),
                )
            })
            .collect();
        print_json(&json!({
            "surface": args.surface.as_str(),
            "build_id": primary.next.build_id,
            "stack": primary.next.stack.as_str(),
            "independent_build_id": primary.next.independent_build_id,
            "surfaces": surfaces,
            "receipt_rewritten": receipt.is_some(),
        }))
    }
}

fn write_planned_pointers(
    web_root: &Path,
    planned: &[(Surface, SwitchPlan)],
) -> anyhow::Result<()> {
    for (index, (surface, plan)) in planned.iter().enumerate() {
        let surface_root = web_root.join(surface.as_str());
        if let Err(error) = pointer::write_pointer(&surface_root, &plan.next) {
            // 含当前端：改名之后的目录同步失败时，它的指针已经换掉。
            return Err(rollback_pointers(web_root, &planned[..=index], error));
        }
    }
    Ok(())
}

fn rollback_pointers(
    web_root: &Path,
    written: &[(Surface, SwitchPlan)],
    cause: anyhow::Error,
) -> anyhow::Error {
    let mut error = cause;
    for (surface, plan) in written.iter().rev() {
        if holds_previous(web_root, *surface, plan) {
            continue;
        }
        let surface_root = web_root.join(surface.as_str());
        if let Err(rollback_error) = pointer::write_pointer(&surface_root, &plan.previous) {
            error = error
                .context(format!("且回滚 {} 入口指针失败：{rollback_error:#}", surface.as_str()));
        }
    }
    error
}

/// 该端磁盘上的指针是否就是切换前的那一份；读不出时按“不是”处理。
fn holds_previous(web_root: &Path, surface: Surface, plan: &SwitchPlan) -> bool {
    pointer::read_pointer(&web_root.join(surface.as_str()), surface)
        .is_ok_and(|current| current.as_ref() == Some(&plan.previous))
}

fn rollback_receipt(
    web_root: &Path,
    previous_receipt: Option<&[u8]>,
    cause: anyhow::Error,
) -> anyhow::Error {
    match restore_receipt(web_root, previous_receipt) {
        Ok(()) => cause,
        Err(rollback_error) => cause.context(format!("且回滚页面栈回执失败：{rollback_error:#}")),
    }
}

/// 把回执恢复成切换前的字节。没有旧回执时本次也不会写出回执（包事实只能从旧回执读回）。
fn restore_receipt(web_root: &Path, previous_receipt: Option<&[u8]>) -> anyhow::Result<()> {
    let Some(bytes) = previous_receipt else {
        return Ok(());
    };
    if receipt::read_raw(web_root)?.as_deref() == previous_receipt {
        return Ok(());
    }
    match receipt::write_bytes(web_root, bytes) {
        Err(error) if receipt::read_raw(web_root)?.as_deref() != previous_receipt => Err(error),
        // 内容已经恢复；仅目录同步失败时由原始错误提示操作者。
        _ => Ok(()),
    }
}

/// 写命令之间互斥：读指针与回执、规划、写盘与失败回滚必须看到同一份状态。
fn lock_web_root(web_root: &Path) -> anyhow::Result<files::FileLock> {
    files::lock_directory(web_root, "另一个 auction-cli web 操作正在进行")
}
