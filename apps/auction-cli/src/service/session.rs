//! 一次 `service start/restart` 调用的回执会话：固定状态目录、动作与回执上下文，
//! 失败回执与成功回执都经这里发布。

use auction_process::TerminationShield;
use auction_time::Timestamp;

use super::lifecycle::{LaunchReport, stop_all};
use super::receipts::{publish_receipt, record_failure};
use super::systemd::Systemctl;
use crate::app::print_json;
use crate::cli::UnitArgs;
use crate::deploy::{engage_shield, unit_states};
use crate::receipt::{Action, DeploymentReceipt, MigrationRecord, Outcome, ReceiptContext};
use crate::support::files::PrivateDirectory;

pub(super) struct Session<'a> {
    pub(super) directory: &'a PrivateDirectory,
    pub(super) systemctl: &'a Systemctl,
    pub(super) action: Action,
    pub(super) started_at: Timestamp,
    pub(super) context: &'a ReceiptContext,
}

impl Session<'_> {
    /// 尽力追加失败回执，返回原错误。
    pub(super) async fn fail(&self, error: anyhow::Error) -> anyhow::Error {
        record_failure(
            self.directory,
            self.systemctl,
            self.action,
            self.started_at,
            self.context,
            error,
        )
        .await
    }

    /// 重启的停止阶段：先屏蔽终止信号，再反序停止三角色；失败时已追加失败回执。
    ///
    /// 不变量：第一个 unit 停止之后，SSH 断线或 Ctrl-C 不能让进程在没有回执的情况下退出并留下
    /// 停止的服务。返回的守卫必须持有到启动完成且回执写出；屏蔽失败时尚未停止任何 unit。
    pub(super) async fn stop_shielded(&self) -> anyhow::Result<TerminationShield> {
        let shield = match engage_shield("重启") {
            Ok(shield) => shield,
            Err(error) => return Err(self.fail(error).await),
        };
        let Err(error) = stop_all(self.systemctl).await else { return Ok(shield) };
        let observed = match unit_states(self.systemctl).await {
            Ok(states) => serde_json::to_value(states)
                .unwrap_or_else(|error| serde_json::json!({"status_error": error.to_string()})),
            Err(status_error) => {
                serde_json::json!({"status_error": format!("{status_error:#}")})
            }
        };
        let error = anyhow::anyhow!(
            "restart 停止阶段失败；当前 unit 状态 {observed}；原因：{error:#}；修正原因后先执行 \
             auction-cli service stop，再执行 auction-cli service start 恢复服务"
        );
        Err(self.fail(error).await)
    }

    /// 发布非失败回执；写不进去就返回错误。
    pub(super) async fn publish(
        &self,
        outcome: Outcome,
        migration: Option<MigrationRecord>,
    ) -> anyhow::Result<DeploymentReceipt> {
        publish_receipt(
            self.directory,
            self.systemctl,
            self.action,
            outcome,
            self.started_at,
            self.context,
            migration,
            None,
        )
        .await
    }

    /// 启动成功后发布回执并输出启动结果；回执发布失败时以 `receipt_hint` 说明服务已启动。
    pub(super) async fn finish(
        &self,
        units: &UnitArgs,
        report: LaunchReport,
        receipt_hint: &'static str,
    ) -> anyhow::Result<()> {
        let migration = report.migration.as_ref().map(|migration| migration.record.clone());
        let published = match self.publish(Outcome::Succeeded, migration).await {
            Ok(published) => published,
            Err(error) => return Err(error.context(receipt_hint)),
        };
        print_json(&report.report_json(units, &published))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use auction_time::Timestamp;

    use super::Session;
    use crate::cli::UnitArgs;
    use crate::receipt::{Action, Outcome, ReceiptContext};
    use crate::service::Systemctl;
    use crate::support::files::PrivateDirectory;
    use crate::support::temp_root::TempRoot;

    /// 记录每次停止的 systemctl 替身；停止 Public 时向调用它的 CLI 发送 SIGHUP。
    /// 由子进程写脚本：本进程从不持有它的写描述符，并发用例 fork 时不会触发 ETXTBSY。
    fn fake_systemctl(root: &Path) -> PathBuf {
        const BODY: &str = r#"#!/bin/sh
for last; do :; done
case "$1 $2" in
  "show --property=TimeoutStopUSec") echo 45s;;
  show*) printf 'LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\nInvocationID=\n';;
  stop*)
    echo "$last" >> "$(dirname "$0")/stopped"
    if [ "$last" = public.service ]; then kill -s HUP "$PPID"; fi
    if [ "$last" = broken.service ]; then echo "stop refused" >&2; exit 1; fi;;
esac
"#;
        let path = root.join("systemctl");
        let status = Command::new("sh")
            .args(["-c", r#"printf %s "$1" > "$2" && chmod 755 "$2""#, "sh", BODY])
            .arg(&path)
            .status()
            .expect("写入脚本");
        assert!(status.success());
        path
    }

    fn receipts(state: &Path) -> Vec<serde_json::Value> {
        fs::read_dir(crate::receipt::receipts_dir(state))
            .expect("回执目录")
            .map(|entry| entry.expect("目录项").path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
            .map(|path| serde_json::from_slice(&fs::read(path).expect("读取回执")).expect("JSON"))
            .collect()
    }

    /// 停机期间收到 SIGHUP 时继续停完三角色并能写出回执；停止失败时返回错误并留下失败回执。
    #[tokio::test]
    async fn restart_stop_survives_hangup_and_always_leaves_a_receipt() {
        let root = TempRoot::new("restart-shield", 0o700);
        let script = fake_systemctl(root.path());
        let context = ReceiptContext::resolve(None, Some("tester")).expect("上下文");
        for (worker, outcome) in [("worker.service", "succeeded"), ("broken.service", "failed")] {
            let state = root.join(worker);
            let directory = PrivateDirectory::prepare(&state).expect("状态目录");
            let systemctl = Systemctl::new(&UnitArgs {
                systemctl: script.clone(),
                state_dir: state.clone(),
                worker_unit: worker.to_owned(),
                admin_unit: "admin.service".to_owned(),
                public_unit: "public.service".to_owned(),
            })
            .expect("systemctl 替身");
            let session = Session {
                directory: &directory,
                systemctl: &systemctl,
                action: Action::Restart,
                started_at: Timestamp::now(),
                context: &context,
            };
            match session.stop_shielded().await {
                Ok(_shield) => {
                    session.publish(Outcome::Succeeded, None).await.expect("成功回执");
                }
                Err(error) => {
                    assert!(format!("{error:#}").contains("service start"), "{error:#}");
                }
            }
            let stopped = fs::read_to_string(root.join("stopped")).expect("停止记录");
            assert_eq!(
                stopped.lines().collect::<Vec<_>>(),
                ["public.service", "admin.service", worker]
            );
            fs::remove_file(root.join("stopped")).expect("重置停止记录");
            let written = receipts(&state);
            assert_eq!(written.len(), 1);
            assert_eq!(written[0]["action"], "restart");
            assert_eq!(written[0]["outcome"], outcome);
        }
    }
}
