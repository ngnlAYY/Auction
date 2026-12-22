//! 一次 `service start/restart` 调用的回执会话：固定状态目录、动作与回执上下文，
//! 失败回执与成功回执都经这里发布。

use auction_time::Timestamp;

use super::lifecycle::LaunchReport;
use super::receipts::{publish_receipt, record_failure};
use super::systemd::Systemctl;
use crate::app::print_json;
use crate::cli::UnitArgs;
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
