//! 无数据库 Worker 启动骨架与非持久化运行模式。

use std::sync::Arc;

use anyhow::Context;
use auction_config::AppConfig;
use auction_jobs::WorkerControlHandle;
use auction_observability::ProcessMetrics;
use auction_process::TaskGuard;

use super::ShutdownFuture;
use super::control::{WorkerRuntimeTaskExit, bind_worker_control_server, join_worker_control_task};

/// 运行没有数据库的启动骨架，并在启用时提供同一套本地 Worker control 观察面。
/// 该路径仍然不领取任务、不伪造数据库就绪；control 只报告进程存活和空的 poller 能力，
/// 让 Admin 在演示/部署检查时可以区分“进程已启动”和“持久化 Worker 已可用”。
pub(super) async fn run_worker_skeleton(
    config: &AppConfig,
    metrics: Arc<ProcessMetrics>,
    runtime_failure: tokio::sync::mpsc::Sender<&'static str>,
    shutdown: ShutdownFuture,
) -> anyhow::Result<()> {
    if !config.worker.control.enabled {
        auction_jobs::run_until_shutdown(config.worker_concurrency(), shutdown)
            .await
            .context("无数据库骨架模式的 Worker 运行失败")?;
        return Ok(());
    }

    let control = WorkerControlHandle::new(env!("CARGO_PKG_VERSION"), 0);
    control.mark_serving();
    let server = bind_worker_control_server(config, control.clone(), metrics)
        .await
        .context("为骨架模式 Worker 启动 control 失败")?;
    let control_shutdown = Arc::new(tokio::sync::Notify::new());
    let control_stop = Arc::clone(&control_shutdown);
    let task_exit =
        WorkerRuntimeTaskExit::new(control.clone(), runtime_failure, "control_server_stopped");
    let mut control_task = Some(TaskGuard::new(tokio::spawn(async move {
        let mut task_exit = task_exit;
        let result = server.run(async move { control_stop.notified().await }).await;
        // shutdown 通知触发的正常返回不是 control 故障；服务错误仍交给 join 报错。
        if result.is_ok() {
            task_exit.disarm();
        }
        result
    })));

    let worker_result = auction_jobs::run_until_shutdown(config.worker_concurrency(), shutdown)
        .await
        .context("无数据库骨架模式的 Worker 运行失败");
    control.mark_draining();
    // 启动后立即停机时，控制任务可能尚未开始等待；单接收者通知须保留许可。
    control_shutdown.notify_one();
    let control_result =
        join_worker_control_task(&mut control_task, "skeleton worker control").await;
    worker_result?;
    control_result
}
