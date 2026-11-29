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
    // 三角色反序关闭共享由 RolePlan 派生的预算；默认 45 + 45 + 105 = 195 秒。
    let budget: Duration = children.iter().map(|child| child.drain_budget).sum();
    let deadline = Instant::now() + budget;
    let mut failed_status = None;
    let mut graceful_error = None;
    let graceful = async {
        for child in children.iter_mut().rev() {
            let status = if let Some(status) = child.process.try_wait()? {
                status
            } else {
                if let Some(pid) = child.process.id() {
                    // SAFETY：只向仍由 Child 持有且未 wait 回收的 PID 发送终止信号。
                    if unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) } != 0 {
                        let error = std::io::Error::last_os_error();
                        // 子进程可能在 try_wait 与 kill 之间自行退出；随后 wait 会回收真实状态。
                        if error.raw_os_error() != Some(libc::ESRCH) {
                            return Err(error);
                        }
                    }
                }
                child.process.wait().await?
            };
            // 一项 drain 失败仍须回收其余角色；全部 wait 后才把失败传播给 supervisor。
            if !status.success() && failed_status.is_none() {
                failed_status = Some((child.name, status));
            }
        }
        Ok::<_, std::io::Error>(())
    };
    let complete = tokio::select! {
        biased;
        _ = signals.recv() => false,
        result = timeout_at(deadline, graceful) => match result {
            Ok(Ok(())) => Instant::now() < deadline,
            Ok(Err(error)) => {
                graceful_error = Some(error);
                false
            }
            _ => false,
        },
    };
    if !complete {
        for child in children.iter_mut().rev() {
            if let Some(pid) = child.process.id() {
                // 每个角色在 spawn 前创建独立进程组；先停止整组，避免孤儿工作进程继续持有锁。
                // SAFETY：pid 来自尚未回收的 Child，且其进程组由本 supervisor 创建。
                unsafe {
                    libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                }
            }
            let _ = child.process.start_kill();
        }
        let mut reap_error = None;
        for child in children.iter_mut().rev() {
            let result = tokio::time::timeout(Duration::from_secs(5), child.process.wait())
                .await
                .context("强制回收角色超时；继承的所有权锁会保留到进程退出")
                .and_then(|result| result.context("回收被强制停止的角色失败"));
            // 单个 wait 失败也必须继续等待其他角色，不能把剩余 Child 留给运行时兜底回收。
            if let Err(error) = result
                && reap_error.is_none()
            {
                reap_error = Some(error);
            }
        }
        if let Some(error) = reap_error {
            return Err(error);
        }
        if let Some(error) = graceful_error {
            return Err(anyhow::Error::from(error).context("server 排空失败；已强制回收角色"));
        }
        bail!("server 关闭被强制中止或超出排空预算");
    }
    if let Some((role, status)) = failed_status {
        bail!("角色 {role} 在关闭期间以失败状态退出：{status}");
    }
    Ok(())
}
