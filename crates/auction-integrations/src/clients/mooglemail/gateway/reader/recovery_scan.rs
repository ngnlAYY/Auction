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
use crate::clients::mooglemail::gateway::operation_error;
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
        let (deadline, session) = self
            .begin_recovery_read(
                world,
                MoogleMailOperation::Sent,
                (cutoff_at, observed_at, maximum_pages),
                "acquire_sent_recovery_session_timeout",
            )
            .await?;
        let result: Result<MoogleMailSentRecoveryScan, MoogleMailError> =
            tokio::time::timeout_at(deadline, async {
                let round = self.client.read_round(session.cookie(), world, false)?;
                let list =
                    self.client.observe_sent_list(session.cookie(), &round, maximum_pages).await?;
                let observed_at = observed_at.min(round.observed_at());
                // Sent 页面只有分钟精度；含秒 cutoff 必须按所在分钟下界比较，保留整个重叠分钟。
                let cutoff_minute = cutoff_at.trunc_to_minute();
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
            .map_err(safe_diagnostics::warn_map_world(
                "mooglemail_read",
                "scan_sent_recovery_timeout",
                world.as_str(),
                || fetch_budget_exhausted(world, MoogleMailOperation::Sent),
            ))?;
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
        let (deadline, session) = self
            .begin_recovery_read(
                world,
                MoogleMailOperation::ReadMail,
                (cutoff_at, observed_at, maximum_pages),
                "acquire_read_mail_recovery_session_timeout",
            )
            .await?;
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
                let pages_scanned = list.pages_scanned;
                self.client.check_read_round(session.cookie(), &round).await?;
                Ok(MoogleMailInboundRecoveryScan {
                    entries,
                    covers_cutoff,
                    pages_scanned,
                    observed_at,
                })
            })
            .await
            .map_err(safe_diagnostics::warn_map_world(
                "mooglemail_read",
                "scan_read_mail_recovery_timeout",
                world.as_str(),
                || fetch_budget_exhausted(world, MoogleMailOperation::ReadMail),
            ))?;
        settle_recovery_session(&session, deadline, world, MoogleMailOperation::ReadMail, result)
            .await
    }

    /// 恢复核对读取的固定开场：校验扫描范围 `(cut-off, 观察时刻, 页数)`、建立绝对截止，
    /// 并在截止内取得读取会话。
    async fn begin_recovery_read(
        &self,
        world: MoogleMailWorld,
        operation: MoogleMailOperation,
        (cutoff_at, observed_at, maximum_pages): (Timestamp, Timestamp, usize),
        timeout_phase: &'static str,
    ) -> Result<(tokio::time::Instant, MoogleMailCredentialSession), MoogleMailError> {
        if cutoff_at.timestamp_nanos_opt().is_none()
            || observed_at.timestamp_nanos_opt().is_none()
            || maximum_pages == 0
            || maximum_pages > self.config.maximum_pages
        {
            return Err(operation_error(operation, world, MoogleMailErrorCategory::Configuration));
        }
        let deadline = self.fetch_deadline(world, operation)?;
        let session =
            tokio::time::timeout_at(deadline, self.credentials.begin_read(world, operation))
                .await
                .map_err(safe_diagnostics::warn_map_world(
                    "mooglemail_read",
                    timeout_phase,
                    world.as_str(),
                    || fetch_budget_exhausted(world, operation),
                ))??;
        Ok((deadline, session))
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
            // timeout_at 可能直接接受已就绪的结果，超预算的扫描不能当作成功。
            if tokio::time::Instant::now() >= deadline {
                return Err(fetch_budget_exhausted(world, operation));
            }
            Ok(value)
        }
        Err(error) if error.is_session_expired() => {
            // 超过截止只放弃等待：失效回写在独立任务中继续完成。
            match tokio::time::timeout_at(deadline, session.invalidate_current()).await {
                Ok(Ok(())) => {}
                Ok(Err(diagnostic_cause)) => safe_diagnostics::warn(
                    "mooglemail_read",
                    "recovery_invalidate_session",
                    safe_diagnostics::project(&diagnostic_cause),
                    world_context(),
                ),
                Err(diagnostic_cause) => safe_diagnostics::warn(
                    "mooglemail_read",
                    "recovery_invalidate_session_timeout",
                    safe_diagnostics::project(&diagnostic_cause),
                    world_context(),
                ),
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use auction_application::admin::AdminCredentialRuntimeWriter;
    use auction_application::core::ApplicationFuture;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::settle_recovery_session;
    use crate::clients::mooglemail::{
        MoogleMailCookie, MoogleMailCredentialSet, MoogleMailError, MoogleMailErrorCategory,
        MoogleMailOperation, MoogleMailRuntimeCredential, MoogleMailWorld,
    };

    /// 永不返回的失效回写。
    struct HangingInvalidation;

    impl AdminCredentialRuntimeWriter for HangingInvalidation {
        fn mark_invalid(&self, _id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
    }

    fn credentials() -> MoogleMailCredentialSet {
        MoogleMailCredentialSet::from_runtime_credentials(
            vec![MoogleMailRuntimeCredential {
                credential_id: Uuid::new_v4(),
                state_version: 1,
                world: None,
                player_name: None,
                cookie: MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
                    .expect("fixture cookie"),
            }],
            Arc::new(HangingInvalidation),
            None,
        )
        .expect("runtime credential set")
    }

    #[tokio::test]
    async fn settlement_of_recovery_reads_respects_the_deadline() {
        let credentials = credentials();
        let (world, operation) = (MoogleMailWorld::Main, MoogleMailOperation::Sent);
        let session = credentials.begin_read(world, operation).await.expect("read session");
        let expired = tokio::time::Instant::now();
        let late = settle_recovery_session(&session, expired, world, operation, Ok(())).await;
        assert!(late.is_err(), "超预算的扫描不能当作成功");

        let error =
            MoogleMailError::terminal(operation, world, MoogleMailErrorCategory::SessionExpired);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
        let settled = tokio::time::timeout(
            Duration::from_secs(5),
            settle_recovery_session::<()>(&session, deadline, world, operation, Err(error)),
        )
        .await
        .expect("失效回写挂起时仍须在截止后返回");
        let error = settled.expect_err("失效错误须原样返回");
        assert!(error.is_session_expired());
    }
}
