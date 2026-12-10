//! 部署停机窗口的终止信号屏蔽守卫。

use std::io;

use tokio::signal::unix::{SignalKind, signal};

use super::TaskGuard;

/// 屏蔽 SIGHUP/SIGINT/SIGTERM 的默认终止行为，只把信号上报给回调，直到守卫被丢弃。
///
/// 保护的不变量：停机之后进程必须走到持久回执（成功或失败），不能被信号截断成
/// “三角色已停止、现场无回执”。信号只用于提示，不决定任何业务状态。
///
/// 局限：
/// - SIGKILL 不可捕获。
/// - tokio 注册信号后无法恢复 SIG_DFL，守卫丢弃后到进程退出前的信号同样被忽略。
/// - 子进程经 exec 重置信号处置；终端 Ctrl-C 仍会送达同进程组的子进程，其失败走调用方
///   既有的错误路径。
pub struct TerminationShield {
    _task: TaskGuard<()>,
}

impl TerminationShield {
    /// 先同步订阅三种信号再返回；订阅失败必须由调用方在停机前终止，不能退回默认终止。
    /// 需在 Tokio 运行时内调用；`on_signal` 只应做轻量提示，不得阻塞。
    pub fn engage(on_signal: impl Fn(&'static str) + Send + 'static) -> io::Result<Self> {
        let mut hangup = signal(SignalKind::hangup())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let handle = tokio::spawn(async move {
            loop {
                let name = tokio::select! {
                    value = hangup.recv() => value.map(|()| "sighup"),
                    value = interrupt.recv() => value.map(|()| "sigint"),
                    value = terminate.recv() => value.map(|()| "sigterm"),
                };
                // 信号流关闭只在运行时退出时发生，退出循环避免热循环。
                let Some(name) = name else { break };
                on_signal(name);
            }
        });
        Ok(Self { _task: TaskGuard::new(handle) })
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Duration;

    use tokio::sync::mpsc;

    use super::TerminationShield;

    #[tokio::test]
    async fn shield_reports_hangup_instead_of_terminating() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let shield = TerminationShield::engage(move |name| {
            sender.send(name).ok();
        })
        .unwrap();
        let status = Command::new("kill")
            .args(["-s", "HUP", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
        let name = tokio::time::timeout(Duration::from_secs(5), receiver.recv()).await.unwrap();
        assert_eq!(name, Some("sighup"));

        // 守卫丢弃后任务被取消，回调通道随之关闭。
        drop(shield);
        let closed = tokio::time::timeout(Duration::from_secs(5), receiver.recv()).await.unwrap();
        assert_eq!(closed, None);
    }
}
