//! 三角色进程树所有权、顺序启动与有界反序回收。

use std::{fs::File, os::fd::AsRawFd, process::Stdio, time::Duration};

use anyhow::{Context, bail};
use auction_process::TerminationSignals;
use tokio::{
    process::{Child, Command},
    time::{Instant, sleep, timeout_at},
};

use super::configuration::RolePlan;

struct RoleChild {
    name: &'static str,
    process: Child,
    drain_budget: Duration,
}

pub(super) async fn run(
    plans: Vec<RolePlan>,
    ownership: File,
    mut signals: TerminationSignals,
    startup: Duration,
) -> anyhow::Result<()> {
    let mut children = Vec::new();
    let result = tokio::select! {
        biased;
        signal = signals.recv() => signal.map(|_| ()).map_err(anyhow::Error::from),
        result = start_and_watch(&plans, &ownership, &mut children, startup) => result,
    };
    let stopped = stop(&mut children, &mut signals).await;
    // 所有角色都完成回收尝试后才释放父进程的锁；未退出子进程仍持有继承的 owner.lock。
    drop(ownership);
    match (result, stopped) {
        (Err(error), Err(stop_error)) => {
            Err(error.context(format!("角色关闭也失败：{stop_error:#}")))
        }
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

async fn start_and_watch(
    plans: &[RolePlan],
    ownership: &File,
    children: &mut Vec<RoleChild>,
    startup: Duration,
) -> anyhow::Result<()> {
    let executable = std::env::current_exe()?;
    for plan in plans {
        ensure_running(children)?;
        let mut command = Command::new(&executable);
        command
            .arg("--role")
            .arg(plan.role.name())
            .arg("--config-file")
            .arg(&plan.path)
            .env_remove("AUCTION_CONFIG_FILE")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let descriptor = ownership.as_raw_fd();
        // SAFETY：pre_exec 只调用 async-signal-safe 的 libc 操作，不分配或访问锁。
        // 子进程独立进程组，终端信号只由 supervisor 转发；父进程意外死亡则内核发送 SIGTERM。
        unsafe {
            let parent = libc::getpid();
            command.pre_exec(move || {
                if libc::setpgid(0, 0) != 0
                    || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0
                    || libc::fcntl(descriptor, libc::F_SETFD, 0) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        children.push(RoleChild {
            name: plan.role.name(),
            process: command.spawn().context("派生服务角色进程失败")?,
            // 普通 + 关键段 + tracing 合法上限 + 调度余量；不依赖当前是否启用 exporter。
            drain_budget: Duration::from_secs(
                plan.config.shutdown.drain_timeout_seconds
                    + plan.config.shutdown.critical_write_timeout_seconds
                    + 30
                    + 5,
            ),
        });
        let deadline = Instant::now() + startup;
        loop {
            ensure_running(children)?;
            let (target, path) = plan.readiness();
            if timeout_at(deadline, auction_process::probe_ready(target, path))
                .await
                .unwrap_or(false)
                && Instant::now() < deadline
            {
                ensure_running(children)?;
                eprintln!("role={} ready", plan.role.name());
                break;
            }
            if Instant::now() >= deadline {
                bail!("角色 {} 未在启动超时内就绪", plan.role.name());
            }
            sleep(Duration::from_millis(200)).await;
        }
    }
    eprintln!("auction-server ready: worker, admin, public");
    loop {
        ensure_running(children)?;
        sleep(Duration::from_millis(200)).await;
    }
}

fn ensure_running(children: &mut [RoleChild]) -> anyhow::Result<()> {
    for child in children {
        if let Some(status) = child.process.try_wait()? {
            bail!("角色 {} 意外退出：{}", child.name, status);
        }
    }
    Ok(())
}

async fn stop(children: &mut [RoleChild], signals: &mut TerminationSignals) -> anyhow::Result<()> {
    // 按反序（Public -> Admin -> Worker）为每个角色分配独立 `drain_budget`：前序角色卡死时只强杀
    // 该卡死角色进程组并立即继续，确保后续角色（尤其是 Worker）获得完整优雅排空窗口。
    let mut failed_status: Option<(&'static str, std::process::ExitStatus)> = None;
    let mut timed_out_roles: Vec<String> = Vec::new();
    let mut graceful_error: Option<std::io::Error> = None;
    let mut reap_error: Option<anyhow::Error> = None;
    let mut interrupted = false;

    for index in (0..children.len()).rev() {
        let role_name = children[index].name;
        let role_budget = children[index].drain_budget;
        let role_deadline = Instant::now() + role_budget;
        let outcome = wait_single_role(&mut children[index], role_deadline, signals).await;
        match outcome {
            RoleStopOutcome::Exited(status) => {
                if !status.success() && failed_status.is_none() {
                    failed_status = Some((role_name, status));
                }
            }
            RoleStopOutcome::TimedOut(elapsed) => {
                timed_out_roles.push(format!("{role_name}（{elapsed}）"));
                if let Err(error) = force_kill_and_reap(&mut children[index]).await
                    && reap_error.is_none()
                {
                    reap_error = Some(error);
                }
            }
            RoleStopOutcome::IoError(error) => {
                if graceful_error.is_none() {
                    graceful_error = Some(error);
                }
                if let Err(reap) = force_kill_and_reap(&mut children[index]).await
                    && reap_error.is_none()
                {
                    reap_error = Some(reap);
                }
            }
            RoleStopOutcome::Interrupted => {
                interrupted = true;
                for remaining in (0..=index).rev() {
                    if let Err(reap) = force_kill_and_reap(&mut children[remaining]).await
                        && reap_error.is_none()
                    {
                        reap_error = Some(reap);
                    }
                }
                break;
            }
        }
    }

    if let Some(error) = reap_error {
        return Err(error);
    }
    if let Some(error) = graceful_error {
        return Err(anyhow::Error::from(error).context("server 排空失败；已强制回收角色"));
    }
    if interrupted {
        bail!("server 关闭收到二次终止信号，已强制中止");
    }
    if !timed_out_roles.is_empty() {
        bail!("以下角色超出各自排空预算并被强制回收：{}", timed_out_roles.join("、"));
    }
    if let Some((role, status)) = failed_status {
        bail!("角色 {role} 在关闭期间以失败状态退出：{status}");
    }
    Ok(())
}

enum RoleStopOutcome {
    Exited(std::process::ExitStatus),
    TimedOut(tokio::time::error::Elapsed),
    IoError(std::io::Error),
    Interrupted,
}

async fn wait_single_role(
    child: &mut RoleChild,
    deadline: Instant,
    signals: &mut TerminationSignals,
) -> RoleStopOutcome {
    match child.process.try_wait() {
        Ok(Some(status)) => return RoleStopOutcome::Exited(status),
        Ok(None) => {}
        Err(error) => return RoleStopOutcome::IoError(error),
    }
    if let Some(pid) = child.process.id() {
        // SAFETY：只向仍由 Child 持有且未 wait 回收的 PID 发送终止信号。
        if unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) } != 0 {
            let error = std::io::Error::last_os_error();
            // 子进程可能在 try_wait 与 kill 之间自行退出；随后 wait 会回收真实状态。
            if error.raw_os_error() != Some(libc::ESRCH) {
                return RoleStopOutcome::IoError(error);
            }
        }
    }
    tokio::select! {
        biased;
        _ = signals.recv() => RoleStopOutcome::Interrupted,
        result = timeout_at(deadline, child.process.wait()) => match result {
            Ok(Ok(status)) => RoleStopOutcome::Exited(status),
            Ok(Err(error)) => RoleStopOutcome::IoError(error),
            Err(elapsed) => RoleStopOutcome::TimedOut(elapsed),
        },
    }
}

async fn force_kill_and_reap(child: &mut RoleChild) -> anyhow::Result<()> {
    if let Some(pid) = child.process.id() {
        // 每个角色在 spawn 前创建独立进程组；只强杀该角色整组，避免波及其他仍在排空的角色。
        // SAFETY：pid 来自尚未回收的 Child，且其进程组由本 supervisor 创建。
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    let _ = child.process.start_kill();
    tokio::time::timeout(Duration::from_secs(5), child.process.wait())
        .await
        .context("强制回收角色超时；继承的所有权锁会保留到进程退出")?
        .context("回收被强制停止的角色失败")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::time::Duration;

    use auction_process::TerminationSignals;
    use tokio::process::Command;

    use super::{RoleChild, stop};

    async fn spawn_script(tag: &str, script: &str) -> tokio::process::Child {
        let ready =
            std::env::temp_dir().join(format!("auction-server-sup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_file(&ready);
        let mut command = Command::new("sh");
        command.arg("-c").arg(script).arg("sh").arg(&ready).stdin(Stdio::null()).kill_on_drop(true);
        // SAFETY：pre_exec 只调用 async-signal-safe 的 setpgid。
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn test shell");
        for _ in 0..500 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let _ = std::fs::remove_file(&ready);
        child
    }

    #[tokio::test]
    async fn hung_public_role_is_killed_on_its_own_budget_preserving_worker_drain() {
        let mut signals = TerminationSignals::subscribe().expect("termination signals");
        // Worker 收到 SIGTERM 后延迟 200ms 才退出（长于 Public 的 80ms 预算），证明 Worker 独享自己的预算。
        let worker = spawn_script(
            "hung-worker",
            "trap 'sleep 0.2; exit 0' TERM; : > \"$1\"; while true; do sleep 0.05; done",
        )
        .await;
        // Public 忽略 SIGTERM 彻底卡死，必须在自身 80ms 预算到期时被强杀。
        let public = spawn_script(
            "hung-public",
            "trap '' TERM; : > \"$1\"; while true; do sleep 0.05; done",
        )
        .await;
        let mut children = vec![
            RoleChild { name: "worker", process: worker, drain_budget: Duration::from_secs(2) },
            RoleChild { name: "public", process: public, drain_budget: Duration::from_millis(80) },
        ];

        let err = stop(&mut children, &mut signals).await.expect_err("超时强杀 public 应返回错误");
        let message = format!("{err:#}");
        assert!(message.contains("public"), "错误应指明超时角色：{message}");
        assert!(!message.contains("worker"), "worker 应已优雅退出：{message}");
    }

    #[tokio::test]
    async fn all_roles_exiting_within_their_own_budgets_succeed() {
        let mut signals = TerminationSignals::subscribe().expect("termination signals");
        let worker = spawn_script(
            "ok-worker",
            "trap 'exit 0' TERM; : > \"$1\"; while true; do sleep 0.05; done",
        )
        .await;
        let public = spawn_script(
            "ok-public",
            "trap 'exit 0' TERM; : > \"$1\"; while true; do sleep 0.05; done",
        )
        .await;
        let mut children = vec![
            RoleChild { name: "worker", process: worker, drain_budget: Duration::from_secs(2) },
            RoleChild { name: "public", process: public, drain_budget: Duration::from_secs(2) },
        ];

        stop(&mut children, &mut signals).await.expect("双角色均应优雅退出");
    }
}
