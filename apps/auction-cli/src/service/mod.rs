//! 分体 systemd 部署的顺序编排：严格预检 → 迁移 → Worker/Admin/Public 逐个启动并等待
//! readiness；任一步失败只回滚本次启动的 unit，不回退已提交的迁移。停止顺序相反。

use std::time::Duration;

use auction_process::probe_ready;
use auction_time::Timestamp;
use serde::Serialize;

use crate::app::{print_json, progress};
use crate::cli::{
    OwnerSecretsArg, ReceiptContextArgs, ServiceAction, ServiceArgs, ShutdownArgs, UnitArgs,
};
use crate::config_dir::ConfigDir;
use crate::deploy::unit_states;
use crate::receipt::{self, Action, Outcome, ReceiptContext};

mod guard;
mod lifecycle;
mod migration;
mod receipts;
mod session;
mod shutdown;
mod state;
mod systemd;
use self::lifecycle::{endpoint, observe};
use self::session::Session;
pub(crate) use lifecycle::{launch, prepare, stop_all};
pub(crate) use receipts::{receipt_summary, record_failure};

pub(crate) use guard::acquire as acquire_maintenance;
pub(crate) use guard::deployment_lock;
pub(crate) use migration::run_uid;
pub(crate) use shutdown::check as shutdown_gate;
pub(crate) use systemd::{ManagedRole, Systemctl, UnitState};

const POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Serialize)]
struct RoleStatus {
    role: &'static str,
    unit: String,
    #[serde(flatten)]
    state: Option<UnitState>,
    ready: Option<bool>,
    error: Option<String>,
}

pub(crate) async fn run(config_dir: &ConfigDir, args: ServiceArgs) -> anyhow::Result<()> {
    let ServiceArgs { units, action } = args;
    // 回执查询是纯只读文件操作：不需要 systemctl，也不取部署锁。
    if let ServiceAction::Receipt(receipt) = action {
        return receipt::query(&units.state_dir, receipt);
    }
    let systemctl = Systemctl::new(&units)?;
    match action {
        ServiceAction::Status => status(config_dir, &systemctl).await,
        ServiceAction::Receipt(_) => unreachable!("已在上方处理"),
        ServiceAction::Stop { shutdown } => {
            let state = guard::deployment_lock(&units)?;
            let gate = shutdown::check(config_dir, None, "stop", &shutdown).await?;
            state.verify_unchanged()?;
            stop_all(&systemctl).await?;
            print_json(&serde_json::json!({
                "action": "stop", "stopped": true, "shutdown_gate": gate,
            }))
        }
        ServiceAction::Start { startup_timeout_seconds, owner, receipt } => {
            let timeout = Duration::from_secs(startup_timeout_seconds);
            start(config_dir, &units, &systemctl, timeout, &owner, &receipt).await
        }
        ServiceAction::Restart { startup_timeout_seconds, owner, shutdown, receipt } => {
            let timeout = Duration::from_secs(startup_timeout_seconds);
            restart(config_dir, &units, &systemctl, timeout, &owner, &shutdown, &receipt).await
        }
    }
}

/// 三角色全部运行时只复核 readiness；全部停止时迁移并顺序启动；其余状态拒绝。
async fn start(
    config_dir: &ConfigDir,
    units: &UnitArgs,
    systemctl: &Systemctl,
    timeout: Duration,
    owner: &OwnerSecretsArg,
    receipt: &ReceiptContextArgs,
) -> anyhow::Result<()> {
    let context = ReceiptContext::resolve(receipt.backup_id.as_deref(), receipt.actor.as_deref())?;
    let owner = crate::database::load_owner_secrets(&owner.owner_secrets)?;
    let started_at = Timestamp::now();
    let state = guard::deployment_lock(units)?;
    let session = Session {
        directory: state.directory(),
        systemctl,
        action: Action::Start,
        started_at,
        context: &context,
    };
    let deployment = prepare(config_dir, systemctl).await?;
    let mut states = Vec::with_capacity(3);
    for role in ManagedRole::START_ORDER {
        states.push(systemctl.show(role).await?);
    }
    if states.iter().all(UnitState::running) {
        progress("三个角色均已运行，只复核 readiness");
        let roles = match observe(systemctl, &deployment, timeout).await {
            Ok(roles) => roles,
            Err(error) => return Err(session.fail(error).await),
        };
        // 回执写到持锁时固定的目录，但 `service receipt` 按路径读取；路径被替换时失败关闭。
        state.verify_unchanged()?;
        let published = session.publish(Outcome::AlreadyRunning, None).await?;
        return print_json(&serde_json::json!({
            "action": "start", "outcome": "already_running", "roles": roles,
            "deployment_receipt": receipt_summary(units, &published),
        }));
    }
    if !states.iter().all(UnitState::stopped) {
        let error =
            anyhow::anyhow!("部分角色正在运行或处于转换状态；请先执行 auction-cli service stop");
        if let Err(verify_error) = state.verify_unchanged() {
            return Err(verify_error.context(format!("{error:#}；未记录失败回执")));
        }
        return Err(session.fail(error).await);
    }
    // 迁移不可撤销：执行前确认锁与回执仍属于同一个状态目录。
    state.verify_unchanged()?;
    match launch(systemctl, &deployment, Some(&owner), timeout, None).await {
        Ok(report) => {
            session
                .finish(
                    units,
                    report,
                    "服务启动已成功，但部署回执发布失败；请先执行 auction-cli service status 核实状态，不要重试启动",
                )
                .await
        }
        Err(error) => Err(session.fail(error).await),
    }
}

/// 预检与停机门禁通过后反序停止，再迁移并顺序启动。
async fn restart(
    config_dir: &ConfigDir,
    units: &UnitArgs,
    systemctl: &Systemctl,
    timeout: Duration,
    owner: &OwnerSecretsArg,
    shutdown: &ShutdownArgs,
    receipt: &ReceiptContextArgs,
) -> anyhow::Result<()> {
    let context = ReceiptContext::resolve(receipt.backup_id.as_deref(), receipt.actor.as_deref())?;
    let owner = crate::database::load_owner_secrets(&owner.owner_secrets)?;
    let started_at = Timestamp::now();
    let state = guard::deployment_lock(units)?;
    let session = Session {
        directory: state.directory(),
        systemctl,
        action: Action::Restart,
        started_at,
        context: &context,
    };
    // 先证明新配置与 unit 绑定可用，再停止当前服务。
    let deployment = prepare(config_dir, systemctl).await?;
    let gate =
        match shutdown::check(config_dir, Some(&deployment.worker), "restart", shutdown).await {
            Ok(gate) => gate,
            Err(error) => return Err(session.fail(error).await),
        };
    // 先序列化门禁再停机：停机成功后序列化失败会留下没有回执的停止状态。
    let gate = serde_json::to_value(&gate)
        .map_err(|error| anyhow::anyhow!("序列化停机门禁失败；服务尚未停止：{error}"))?;
    if let Err(error) = state.verify_unchanged() {
        return Err(session.fail(error).await);
    }
    if let Err(error) = stop_all(systemctl).await {
        let observed = match unit_states(systemctl).await {
            Ok(states) => serde_json::to_value(states)
                .unwrap_or_else(|error| serde_json::json!({"status_error": error.to_string()})),
            Err(status_error) => {
                serde_json::json!({"status_error": format!("{status_error:#}")})
            }
        };
        let error =
            anyhow::anyhow!("restart 停止阶段失败；当前 unit 状态 {observed}；原因：{error:#}");
        return Err(session.fail(error).await);
    }
    match launch(systemctl, &deployment, Some(&owner), timeout, Some(gate)).await {
        Ok(report) => {
            session
                .finish(
                    units,
                    report,
                    "服务重启已成功，但部署回执发布失败；请先执行 auction-cli service status 核实状态，不要重试重启",
                )
                .await
        }
        Err(error) => {
            let error = error.context(
                "重启未完成，所有服务角色当前均已停止；修正原因后请执行 auction-cli service start 恢复服务",
            );
            Err(session.fail(error).await)
        }
    }
}

/// 状态查询不取部署锁、不要求严格权限；配置无法加载时仍报告 systemd 状态。
async fn status(config_dir: &ConfigDir, systemctl: &Systemctl) -> anyhow::Result<()> {
    let deployment = crate::config_dir::check(config_dir, false);
    let config_error = deployment.as_ref().err().map(|error| format!("{error:#}"));
    let mut roles = Vec::with_capacity(3);
    let mut healthy = true;
    for role in ManagedRole::START_ORDER {
        let unit = systemctl.unit(role).to_owned();
        match systemctl.show(role).await {
            Ok(state) => {
                let ready = match (&deployment, state.running()) {
                    (Ok(deployment), true) => match endpoint(deployment, role) {
                        Ok((endpoint, path)) => {
                            Some(probe_ready(endpoint.readiness_target(), path).await)
                        }
                        Err(_) => None,
                    },
                    (_, false) => Some(false),
                    (Err(_), true) => None,
                };
                healthy &= ready == Some(true);
                roles.push(RoleStatus {
                    role: role.name(),
                    unit,
                    state: Some(state),
                    ready,
                    error: None,
                });
            }
            Err(error) => {
                healthy = false;
                roles.push(RoleStatus {
                    role: role.name(),
                    unit,
                    state: None,
                    ready: None,
                    error: Some(format!("{error:#}")),
                });
            }
        }
    }
    print_json(&serde_json::json!({
        "healthy": healthy, "config_error": config_error, "roles": roles,
    }))?;
    if healthy { Ok(()) } else { anyhow::bail!("部署未完全就绪") }
}
