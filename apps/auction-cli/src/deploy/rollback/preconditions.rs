//! rollback 特有的停机前门禁，dry-run 同样执行：
//!
//! - 回滚记录对应的部署回执必须带部署证据，成功与失败回执都接受；
//! - 安装目录中的三角色程序必须仍是该部署回执的版本，且不能就是回滚记录保留的程序；
//! - 被保留的 CLI 必须就是执行本命令的 CLI，且内嵌 schema 等于数据库版本，否则回退后的
//!   `service start/restart` 会先执行回退要避开的迁移，或无法管理超前的数据库；
//! - 目标角色程序的内嵌 schema 未知时，只允许数据库仍为观测版本的回退；
//! - 数据库超前于目标角色程序时，三角色有效配置必须显式为 `compatible`，且目标程序支持该判定；
//! - 任一角色配置开启寄售时一律拒绝：页面栈回执只登记一套程序，保留的 CLI 与换上的角色无法同时
//!   与它相符（这一项在 `service::prepare` 之前判定，不访问 systemctl）。
//!
//! 任一不满足都在停机前拒绝，不自动修改配置。

use std::path::Path;

use anyhow::Context;
use auction_application::operations::MigrationCompatibilityMode;
use auction_config::{CONSIGNMENT_COMPLETE, ConsignmentActivation, Role, consignment_activation};

use super::super::install::{ROLE_BINARIES, RetainedBinary, RollbackRecord, SchemaSource};
use super::super::role_binary;
use crate::config_dir::ConfigDir;
use crate::receipt::{DeploymentReceipt, Outcome};
use crate::service::ManagedRole;
use crate::support::digest::sha256_path;

/// 迁移 075 与 `[readiness] migration_compatibility_mode` 同批引入：内嵌 schema 低于它的程序
/// 既不认识该字段，也没有兼容后缀判定。
pub(super) const COMPATIBLE_READINESS_SINCE: i64 = 75;

/// 寄售开启时拒绝回退的固定文本：写明未做任何改动、原因与全部出路。措辞不说“换回旧角色”，
/// `--receipt-id` 指向反向记录的重新前进同样被拒。
const CONSIGNMENT_BLOCKS_ROLLBACK: &str = "已开启一口价挂单，本次 rollback 在停机前拒绝：没有停止任何服务，没有替换任何文件。\
     原因：页面栈回执（RECEIPT.v1）只能登记一套程序，而 rollback（含 --receipt-id 指向反向记录的\
     重新前进）保留当前 auction-cli、把三个角色换成回滚记录中的程序，两者无法同时与回执相符，换上的\
     角色会拒绝启动。可选做法：一、修复后继续向前（service start，或用发布包重新 deploy）；二、先按 \
     ops/README.md《寄售市场的停用与恢复》停用寄售再重跑 rollback——停用会使当前在售挂单立即失效，\
     重新开启后卖家须重新登记，已托管与在途的订单继续处理；重跑前还须按 ops/deploy/RECOVERY.md\
     《寄售开启时的回退》把页面入口指针切回回滚目标版本，否则换上的角色继续提供当前版本的页面；\
     三、按 ops/deploy/RECOVERY.md 恢复停机备份。";

/// 不变量 6（失败关闭）：三份角色配置中任何一份开启寄售、读不出或判定失败，都在停机前拒绝回退。
/// 页面栈回执只有一个 build ID 与一套程序摘要：登记当前 CLI 时换上的角色核对失败、拒绝启动；
/// 登记回滚目标时当前 CLI 的预检自己就被拒。这里只读配置文件，不读回执、不访问 systemctl 与
/// 数据库，`--dry-run` 同样执行；不放宽任何一方的回执核对。
pub(super) fn require_consignment_disabled(
    config_dir: &ConfigDir,
    preview: bool,
    debug: bool,
) -> anyhow::Result<()> {
    for role in [Role::Public, Role::Admin, Role::Worker] {
        let unconfirmed = || {
            format!(
                "无法确认 {} 配置是否开启一口价挂单，本次 rollback 在停机前拒绝：没有停止任何服务，\
                 没有替换任何文件；修复该角色配置后重试",
                role.name()
            )
        };
        let config = config_dir.load(role).with_context(unconfirmed)?;
        let blocked = consignment_blocks_rollback(config.consignment.enabled(), preview, debug)
            .with_context(unconfirmed)?;
        if blocked {
            anyhow::bail!(CONSIGNMENT_BLOCKS_ROLLBACK);
        }
    }
    Ok(())
}

/// 单个角色的寄售开关是否挡住回退。唯一例外是本地调试预览（`preview` 与 `debug` 同时为真且本
/// 程序是调试构建）：该构型开启寄售时根本不核对回执（口径同
/// `auction_config::process_consignment_activation`），不存在两套程序对一份回执的矛盾。制品门
/// 自身拒绝开启时返回错误，调用方同样按拒绝处理。
pub(super) fn consignment_blocks_rollback(
    enabled: bool,
    preview: bool,
    debug: bool,
) -> anyhow::Result<bool> {
    let activation = consignment_activation(enabled, CONSIGNMENT_COMPLETE, preview, debug)
        .context("判定一口价挂单启用状态失败")?;
    let receipt_exempt = preview && debug && cfg!(debug_assertions);
    Ok(activation == ConsignmentActivation::Enabled && !receipt_exempt)
}

/// 回滚记录对应的部署回执必须是 deploy/rollback 的最终结果并带部署证据。安装完成、启动失败时
/// 也以同一标识发布失败回执：新程序已装上但未就绪，仍必须能换回旧程序，因此失败回执同样接受。
/// 回退会不会改变程序只由 [`require_target_differs`] 按程序摘要判定，不按回执状态一刀切。
pub(super) fn require_rollbackable_receipt(deployed: &DeploymentReceipt) -> anyhow::Result<()> {
    if !matches!(deployed.outcome, Outcome::Succeeded | Outcome::Failed)
        || deployed.deploy.is_none()
    {
        anyhow::bail!("回滚记录对应的部署回执不是可回滚状态或缺少制品证据");
    }
    Ok(())
}

/// 安装目录中的三角色程序必须仍是部署回执记录的版本，否则回退目标不明确；返回它们的摘要，
/// 停机后保留反向记录时据此复核没有被替换。auction-cli 不参与比较：rollback 不替换它。
pub(super) fn require_installed_matches(
    deployed: &DeploymentReceipt,
    install_dir: &Path,
) -> anyhow::Result<Vec<RetainedBinary>> {
    let mut installed = Vec::with_capacity(ManagedRole::START_ORDER.len());
    for role in ManagedRole::START_ORDER {
        let name = role_binary(role);
        let recorded = deployed
            .artifacts
            .iter()
            .find(|artifact| artifact.role == role.name())
            .and_then(|artifact| artifact.sha256.as_deref())
            .with_context(|| format!("部署回执缺少 {} 的程序摘要", role.name()))?;
        let (sha256, bytes) = sha256_path(&install_dir.join(name))
            .with_context(|| format!("读取安装目录的 {name} 失败"))?;
        if sha256 != recorded {
            anyhow::bail!("安装目录的 {name} 不是该回滚记录对应的部署版本");
        }
        installed.push(RetainedBinary { name: name.to_owned(), sha256, bytes });
    }
    Ok(installed)
}

/// 回滚记录保留的三个角色程序与安装目录当前的程序逐个相同时，回退不会改变任何程序：常见于
/// 安装中途失败、已从回滚记录换回之后（失败回执记录的是实际程序摘要，安装目录核对因此通过），
/// 省略 `--receipt-id` 选中了这条带失败回执的记录。拒绝，不把原样重装同一组程序记成一次回退。
pub(super) fn require_target_differs(
    record: &RollbackRecord,
    installed: &[RetainedBinary],
) -> anyhow::Result<()> {
    let unchanged = ROLE_BINARIES.into_iter().all(|name| {
        let target = record.binary(name).map(|binary| (&binary.sha256, binary.bytes));
        let current = installed
            .iter()
            .find(|binary| binary.name == name)
            .map(|binary| (&binary.sha256, binary.bytes));
        target.is_some() && target == current
    });
    if unchanged {
        anyhow::bail!(
            "回滚记录 {} 保留的三个角色程序就是安装目录当前的程序，回退不会改变任何程序（安装中途\
             失败并已换回后，省略 --receipt-id 会选中这条带失败回执的记录）：恢复运行请用安装目录\
             中的 auction-cli service start；要重试原来的回退，用 --receipt-id 显式指定原回滚记录",
            record.record_id
        );
    }
    Ok(())
}

/// 被保留的 auction-cli 必须就是正在执行本命令的程序：它的内嵌版本由本进程确定，回退后由它
/// 继续执行备份、预检与 service 启停。返回安装目录 CLI 的摘要，停机后据此核对它没有变化。
pub(super) fn require_kept_cli(install_dir: &Path) -> anyhow::Result<String> {
    let installed = install_dir.join("auction-cli");
    let (installed_sha256, _) = sha256_path(&installed)
        .with_context(|| format!("读取安装目录的 auction-cli 失败：{}", installed.display()))?;
    let current = std::env::current_exe().context("读取当前 auction-cli 路径失败")?;
    let (current_sha256, _) = sha256_path(&current).context("计算当前 auction-cli 摘要失败")?;
    if installed_sha256 != current_sha256 {
        anyhow::bail!(
            "rollback 只换回三个运行角色并保留安装目录中的 auction-cli，必须由它执行：请改用 {}",
            installed.display()
        );
    }
    Ok(installed_sha256)
}

/// 保留的 CLI 内嵌版本必须等于数据库版本：较高时之后的 `service start` 会先执行回退要避开的
/// 迁移（例如部署在迁移前失败），较低时它无法预检、迁移或备份超前的数据库。
pub(super) fn require_cli_matches_database(
    cli_schema: i64,
    database_version: i64,
) -> anyhow::Result<()> {
    if cli_schema > database_version {
        anyhow::bail!(
            "保留的 auction-cli 期望 schema {cli_schema} 高于数据库 {database_version}（部署在迁移\
             完成前失败）：回退后任何 service start/restart（含开机的 auction-stack）都会先执行这些\
             迁移。修复原因后用安装目录的 CLI 执行 service start 完成升级，或按 \
             ops/deploy/RECOVERY.md 的“安装中途失败的手工换回”用回滚记录中的程序（含 CLI）整体换回"
        );
    }
    if cli_schema < database_version {
        anyhow::bail!(
            "保留的 auction-cli 期望 schema {cli_schema} 低于数据库 {database_version}，回退后无法\
             管理数据库；先用与数据库同版本的 auction-cli 重建安装目录"
        );
    }
    Ok(())
}

/// 目标角色程序的内嵌 schema 未知（v1 记录，或保留时找不到摘要一致的成功回执）时只允许数据库
/// 仍为假设版本的回退（`D = E`）。假设可能与旧程序的真实 schema 不同，而 readiness 只是最后一道
/// 门、不证明没有副作用：Worker 标记 serving 后立即开始投递轮次、PM 任务也独立启动，就绪判定
/// 失败之前可能已经领取或处理了任务。跨迁移回退因此只在 schema 已按摘要绑定时允许。
pub(super) fn require_known_schema_across_migrations(
    target_schema: i64,
    source: SchemaSource,
    database_version: i64,
) -> anyhow::Result<()> {
    if source == SchemaSource::AssumedObservedDatabaseVersion && database_version != target_schema {
        anyhow::bail!(
            "回退目标角色程序的内嵌 schema 未知（按创建记录时观测到的数据库版本 {target_schema} \
             假设），只允许数据库仍为该版本时回退，当前数据库为 {database_version}：旧 Worker \
             进入服务后会立即领取任务，就绪失败不能证明它没有执行业务，因此不跨迁移换回。请按 \
             ops/deploy/RECOVERY.md 恢复升级前备份"
        );
    }
    Ok(())
}

/// 数据库超前于目标角色程序时，旧程序只有在显式 `compatible` 模式下才会就绪（默认 shadow 与
/// strict 都要求迁移历史与内嵌集合完全一致）。逐角色核对有效配置，并要求目标程序已包含兼容
/// 判定；同版本回退不要求任何模式。返回写入报告的判定。
pub(super) fn require_compatible_readiness(
    modes: &[(Role, MigrationCompatibilityMode); 3],
    target_schema: i64,
    database_version: i64,
) -> anyhow::Result<serde_json::Value> {
    let projection = modes
        .iter()
        .map(|(role, mode)| (role.name().to_owned(), serde_json::json!(mode_name(*mode))))
        .collect::<serde_json::Map<_, _>>();
    if database_version <= target_schema {
        return Ok(serde_json::json!({ "compatible_required": false, "modes": projection }));
    }
    if target_schema < COMPATIBLE_READINESS_SINCE {
        anyhow::bail!(
            "数据库 {database_version} 高于目标角色程序的 schema {target_schema}，而该程序早于迁移 \
             {COMPATIBLE_READINESS_SINCE}，不支持兼容就绪判定：不能换回，请按 \
             ops/deploy/RECOVERY.md 恢复升级前备份"
        );
    }
    let lacking = modes
        .iter()
        .filter(|(_, mode)| *mode != MigrationCompatibilityMode::Compatible)
        .map(|(role, mode)| format!("{}={}", role.name(), mode_name(*mode)))
        .collect::<Vec<_>>();
    if !lacking.is_empty() {
        anyhow::bail!(
            "数据库 {database_version} 高于目标角色程序的 schema {target_schema}：旧程序只有在 \
             [readiness] migration_compatibility_mode = \"compatible\" 时才会就绪，当前有效配置为 \
             {}。请在三角色共用的 common 配置中显式设为 compatible 后重试（rollback 不修改配置），\
             回到同版程序后再恢复 shadow",
            lacking.join("、")
        );
    }
    Ok(serde_json::json!({ "compatible_required": true, "modes": projection }))
}

const fn mode_name(mode: MigrationCompatibilityMode) -> &'static str {
    match mode {
        MigrationCompatibilityMode::Strict => "strict",
        MigrationCompatibilityMode::Shadow => "shadow",
        MigrationCompatibilityMode::Compatible => "compatible",
    }
}
