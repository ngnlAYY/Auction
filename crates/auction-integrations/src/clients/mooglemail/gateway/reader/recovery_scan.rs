//! 恢复核对的列表枚举：按 cut-off 只读列表摘要，不读详情、不改变任何事实。

use auction_application::core::diagnostics::{DiagnosticContext, diagnostic_world};
use auction_time::Timestamp;

use super::MoogleMailGateway;
use super::error::fetch_budget_exhausted;
use crate::clients::mooglemail::error::{MoogleMailError, MoogleMailErrorCategory};
use crate::clients::mooglemail::gateway::credentials::MoogleMailCredentialSession;
use crate::clients::mooglemail::gateway::model::{
    MoogleMailInboundRecoveryScan, MoogleMailSentRecoveryScan,
};
use crate::clients::mooglemail::gateway::{configuration, operation_error};
use crate::clients::mooglemail::protocol::{MoogleMailOperation, MoogleMailWorld};
use crate::safe_diagnostics;

impl MoogleMailGateway {
    /// 恢复核对：枚举 `cutoff_at` 之后的 Sent 摘要；止于扫描预算与配置页数。
    pub async fn scan_sent_since(
        &self,
        world: MoogleMailWorld,
        cutoff_at: Timestamp,
        observed_at: Timestamp,
        maximum_pages: usize,
    ) -> Result<MoogleMailSentRecoveryScan, MoogleMailError> {
        if cutoff_at.timestamp_nanos_opt().is_none()
            || observed_at.timestamp_nanos_opt().is_none()
            || maximum_pages == 0
            || maximum_pages > self.config.maximum_pages
        {
            return Err(operation_error(
                MoogleMailOperation::Sent,
                world,
                MoogleMailErrorCategory::Configuration,
            ));
        }
        let deadline = tokio::time::Instant::now()
            .checked_add(self.config.fetch_budget)
            .ok_or_else(|| configuration(world, MoogleMailOperation::Sent))?;
        let session = tokio::time::timeout_at(
            deadline,
            self.credentials.begin_read(world, MoogleMailOperation::Sent),
        )
        .await
        .map_err(|diagnostic_cause| {
            safe_diagnostics::warn(
                "mooglemail_read",
                "acquire_sent_recovery_session_timeout",
                safe_diagnostics::project(&diagnostic_cause),
                DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() },
            );
            fetch_budget_exhausted(world, MoogleMailOperation::Sent)
        })??;
        let result: Result<MoogleMailSentRecoveryScan, MoogleMailError> =
            tokio::time::timeout_at(deadline, async {
                let round = self.client.read_round(session.cookie(), world, false)?;
                let list =
                    self.client.observe_sent_list(session.cookie(), &round, maximum_pages).await?;
                let observed_at = observed_at.min(round.observed_at());
                // Sent 页面只有分钟精度；含秒 cutoff 必须按所在分钟下界比较，保留整个重叠分钟。
                let cutoff_minute = cutoff_at
                    - auction_time::Duration::seconds(i64::from(
                        cutoff_at.to_utc_datetime().second(),
                    ))
                    - auction_time::Duration::nanoseconds(i64::from(
                        cutoff_at.timestamp_subsec_nanos(),
                    ));
                // 只有整份列表严格按时间非升序排列时，最后一行早于 cutoff 才能证明
                // 其余行都已被枚举；乱序列表不得据此宣称覆盖，一律按未覆盖失败关闭。
                let ordered =
                    list.summaries.windows(2).all(|pair| pair[0].sent_at >= pair[1].sent_at);
                let covers_cutoff = list.complete
                    || (ordered
                        && list.summaries.last().is_some_and(|row| row.sent_at < cutoff_minute));
                let entries = list
                    .summaries
                    .iter()
                    .filter(|row| row.sent_at >= cutoff_minute)
                    .cloned()
                    .collect();
                self.client.check_read_round(session.cookie(), &round).await?;
                Ok(MoogleMailSentRecoveryScan {
                    entries,
                    covers_cutoff,
                    pages_scanned: list.pages_scanned,
                    observed_at,
                })
            })
            .await
            .map_err(|diagnostic_cause| {
                safe_diagnostics::warn(
                    "mooglemail_read",
                    "scan_sent_recovery_timeout",
                    safe_diagnostics::project(&diagnostic_cause),
                    DiagnosticContext {
                        world: diagnostic_world(world.as_str()),
                        ..Default::default()
                    },
                );
                fetch_budget_exhausted(world, MoogleMailOperation::Sent)
            })?;
        settle_recovery_session(&session, deadline, world, MoogleMailOperation::Sent, result).await
    }

    /// 恢复核对：枚举 Read Mail 全部摘要；不含正文，不改变已读状态。
    ///
    /// Read Mail 的列表时间列是远端 `Sent`（原始到达时间），不是本地处理时间。恢复库丢失
    /// 的投递可能“备份前到达、恢复后才处理”，按 `cutoff_at` 过滤恰好会漏掉这类记录，因此
    /// 这里对 Read Mail 不使用时间截断；是否完整只取决于列表是否读到末页（`complete`）。
    /// `cutoff_at` 只做与 Sent 恢复扫描相同的输入校验，不参与过滤。
    pub async fn scan_read_mail_since(
        &self,
        world: MoogleMailWorld,
        cutoff_at: Timestamp,
        observed_at: Timestamp,
        maximum_pages: usize,
    ) -> Result<MoogleMailInboundRecoveryScan, MoogleMailError> {
        if cutoff_at.timestamp_nanos_opt().is_none()
            || observed_at.timestamp_nanos_opt().is_none()
            || maximum_pages == 0
            || maximum_pages > self.config.maximum_pages
        {
            return Err(operation_error(
                MoogleMailOperation::ReadMail,
                world,
                MoogleMailErrorCategory::Configuration,
            ));
        }
        let deadline = tokio::time::Instant::now()
            .checked_add(self.config.fetch_budget)
            .ok_or_else(|| configuration(world, MoogleMailOperation::ReadMail))?;
        let session = tokio::time::timeout_at(
            deadline,
            self.credentials.begin_read(world, MoogleMailOperation::ReadMail),
        )
        .await
        .map_err(|diagnostic_cause| {
            safe_diagnostics::warn(
                "mooglemail_read",
                "acquire_read_mail_recovery_session_timeout",
                safe_diagnostics::project(&diagnostic_cause),
                DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() },
            );
            fetch_budget_exhausted(world, MoogleMailOperation::ReadMail)
        })??;
        let result: Result<MoogleMailInboundRecoveryScan, MoogleMailError> =
            tokio::time::timeout_at(deadline, async {
                let round = self.client.read_round(session.cookie(), world, false)?;
                let list = self
                    .client
                    .observe_incoming_list(session.cookie(), &round, maximum_pages, true)
                    .await?;
                let observed_at = observed_at.min(round.observed_at());
                let covers_cutoff = list.complete;
                let entries = list.summaries.clone();
                self.client.check_read_round(session.cookie(), &round).await?;
                Ok(MoogleMailInboundRecoveryScan { entries, covers_cutoff, observed_at })
            })
            .await
            .map_err(|diagnostic_cause| {
                safe_diagnostics::warn(
                    "mooglemail_read",
                    "scan_read_mail_recovery_timeout",
                    safe_diagnostics::project(&diagnostic_cause),
                    DiagnosticContext {
                        world: diagnostic_world(world.as_str()),
                        ..Default::default()
                    },
                );
                fetch_budget_exhausted(world, MoogleMailOperation::ReadMail)
            })?;
        settle_recovery_session(&session, deadline, world, MoogleMailOperation::ReadMail, result)
            .await
    }
}

/// 恢复核对会话的收尾：owner 复核仍受同一绝对截止时间约束；已确认的远程失效必须回写，
/// 但回写失败不能覆盖原始 `session_expired` 分类，否则调用方会误判为凭据错误。
async fn settle_recovery_session<T>(
    session: &MoogleMailCredentialSession,
    deadline: tokio::time::Instant,
    world: MoogleMailWorld,
    operation: MoogleMailOperation,
    result: Result<T, MoogleMailError>,
) -> Result<T, MoogleMailError> {
    let world_context =
        || DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() };
    match result {
        Ok(value) => {
            tokio::time::timeout_at(deadline, session.check_current()).await.map_err(
                |diagnostic_cause| {
                    safe_diagnostics::warn(
                        "mooglemail_read",
                        "recovery_session_check_timeout",
                        safe_diagnostics::project(&diagnostic_cause),
                        world_context(),
                    );
                    fetch_budget_exhausted(world, operation)
                },
            )??;
            Ok(value)
        }
        Err(error) if error.is_session_expired() => {
            if let Err(diagnostic_cause) = session.invalidate_current().await {
                safe_diagnostics::warn(
                    "mooglemail_read",
                    "recovery_invalidate_session",
                    safe_diagnostics::project(&diagnostic_cause),
                    world_context(),
                );
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}
