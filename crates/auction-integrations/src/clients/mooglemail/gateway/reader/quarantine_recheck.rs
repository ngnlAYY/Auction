//! 隔离信的无 poll 租约重读与收件就绪会话读取。
//!
//! 重检只使用自己的持久 lease/fence 与定位，不写 `mail_poll_pending_reads`；列表缺失或
//! 详情不可读保留 pending，不伪造观察。

use std::time::Instant;

use auction_application::consignment::MailEvidenceSessionDraft;
use auction_application::mail::QuarantineMailLocator;
use auction_application::settlement::InternalEvidenceError;

use super::consignment::{
    ConsignmentReadOutcome, ConsignmentReadPending, pending_from_error, pending_reason,
};
use super::inbox::{ConsignmentReadClassification, classify_consignment_read_error};
use crate::clients::mooglemail::MoogleMailOperation;
use crate::clients::mooglemail::MoogleMailWorld;
use crate::clients::mooglemail::gateway::MoogleMailGateway;
use crate::clients::mooglemail::parser::ConsignmentListRow;
use crate::clients::mooglemail::parser::subject_is_list_projection;
use crate::clients::mooglemail::protocol::valid_opaque_id;

impl MoogleMailGateway {
    /// 按持久定位重读一封隔离信：先枚举 Inbox / Read Mail 的列表行，再 GET 详情。
    pub async fn reread_quarantine(
        &self,
        locator: &QuarantineMailLocator,
        deadline: Instant,
    ) -> ConsignmentReadOutcome {
        if deadline <= Instant::now()
            || !valid_opaque_id(&locator.external_mail_id)
            || locator.external_mail_id.is_empty()
        {
            return ConsignmentReadOutcome::Pending(
                ConsignmentReadPending::TransientReadUnavailable,
            );
        }
        let world = MoogleMailWorld::from(locator.world);
        let tokio_deadline = tokio::time::Instant::from_std(deadline);
        let row = match tokio::time::timeout_at(
            tokio_deadline,
            self.find_quarantine_row(world, locator, deadline),
        )
        .await
        {
            Ok(Ok(row)) if Instant::now() < deadline => row,
            Ok(Err(reason)) => return ConsignmentReadOutcome::Pending(reason),
            _ => {
                return ConsignmentReadOutcome::Pending(
                    ConsignmentReadPending::TransientReadUnavailable,
                );
            }
        };
        let session = match tokio::time::timeout_at(
            tokio_deadline,
            self.credentials.begin_exclusive(world, MoogleMailOperation::Detail),
        )
        .await
        {
            Ok(Ok(session)) if Instant::now() < deadline => session,
            Ok(Err(error)) => return pending_from_error(error),
            _ => {
                return ConsignmentReadOutcome::Pending(
                    ConsignmentReadPending::TransientReadUnavailable,
                );
            }
        };
        let target = match self.client.detail(world, &row.external_mail_id) {
            Ok(target) => target,
            Err(error) => return pending_from_error(error),
        };
        let document = match tokio::time::timeout_at(
            tokio_deadline,
            self.client.get(&target, session.cookie()),
        )
        .await
        {
            Ok(Ok(document)) if Instant::now() < deadline => document,
            Ok(Ok(_)) => {
                return ConsignmentReadOutcome::Pending(
                    ConsignmentReadPending::TransientReadUnavailable,
                );
            }
            Err(elapsed) => {
                tracing::warn!(
                    world = world.as_str(),
                    error = %elapsed,
                    "隔离重读详情 GET 达到预算截止"
                );
                return ConsignmentReadOutcome::Pending(
                    ConsignmentReadPending::TransientReadUnavailable,
                );
            }
            Ok(Err(error)) => {
                if error.is_session_expired() {
                    let _ = session.invalidate_current().await;
                }
                return match classify_consignment_read_error(error) {
                    ConsignmentReadClassification::Pending(reason) => {
                        ConsignmentReadOutcome::Pending(reason)
                    }
                    ConsignmentReadClassification::ObservedUnclear => {
                        ConsignmentReadOutcome::Pending(
                            ConsignmentReadPending::TransientReadUnavailable,
                        )
                    }
                };
            }
        };
        match tokio::time::timeout_at(
            tokio_deadline,
            super::consignment_candidate::bind_candidate(
                self,
                &session,
                world,
                tokio_deadline,
                &row,
                &document,
            ),
        )
        .await
        {
            Ok(Ok(bound)) if Instant::now() < deadline => {
                ConsignmentReadOutcome::Observed(Box::new(bound))
            }
            Ok(Err(reason)) => ConsignmentReadOutcome::Pending(reason),
            _ => ConsignmentReadOutcome::Pending(ConsignmentReadPending::TransientReadUnavailable),
        }
    }

    /// 为收件就绪心跳读取一次认证会话绑定；只在装配根确认读取器已就绪时调用。
    ///
    /// 返回的会话 UUID 是本次进程的运行身份；数据库仍会复核凭据版本、owner 与世界。
    pub async fn readiness_session(
        &self,
        world: MoogleMailWorld,
        deadline: Instant,
    ) -> Result<MailEvidenceSessionDraft, crate::clients::mooglemail::MoogleMailError> {
        let pending = |reason| super::consignment_candidate::pending_error(world, reason);
        if deadline <= Instant::now() {
            return Err(pending(ConsignmentReadPending::TransientReadUnavailable));
        }
        let tokio_deadline = tokio::time::Instant::from_std(deadline);
        let session = tokio::time::timeout_at(
            tokio_deadline,
            self.credentials.begin_exclusive(world, MoogleMailOperation::Detail),
        )
        .await
        .map_err(|elapsed| {
            tracing::warn!(
                world = world.as_str(),
                error = %elapsed,
                "收件就绪取独占会话达到预算截止"
            );
            pending(ConsignmentReadPending::TransientReadUnavailable)
        })?
        .map_err(|error| {
            super::consignment_candidate::pending_error(
                world,
                match classify_consignment_read_error(error) {
                    ConsignmentReadClassification::Pending(reason) => reason,
                    ConsignmentReadClassification::ObservedUnclear => {
                        ConsignmentReadPending::TransientReadUnavailable
                    }
                },
            )
        })?;
        if Instant::now() >= deadline {
            return Err(pending(ConsignmentReadPending::TransientReadUnavailable));
        }
        let binding = tokio::time::timeout_at(
            tokio_deadline,
            self.read_identity_in_session(&session, world, deadline),
        )
        .await
        .map_err(|elapsed| {
            tracing::warn!(
                world = world.as_str(),
                error = %elapsed,
                "收件就绪读取认证身份达到预算截止"
            );
            pending(ConsignmentReadPending::TransientReadUnavailable)
        })?
        .map_err(|error| match error {
            InternalEvidenceError::Unsupported
            | InternalEvidenceError::Unproven
            | InternalEvidenceError::InvalidRequest => {
                pending(ConsignmentReadPending::AuthenticatedUidUnavailable)
            }
            _ => pending(ConsignmentReadPending::TransientReadUnavailable),
        })?;
        let (credential_id, credential_version, runtime, _) = session
            .internal_credential_binding(world)
            .map_err(|error| pending(evidence_pending(error)))?;
        let credential_version = u64::try_from(credential_version).map_err(|error| {
            tracing::warn!(error = %error, "MoogleMail 凭据版本超出可签收范围");
            pending(ConsignmentReadPending::AuthenticatedUidUnavailable)
        })?;
        let runtime_generation = u64::try_from(runtime.generation).map_err(|error| {
            tracing::warn!(error = %error, "MoogleMail 运行代次超出可签收范围");
            pending(ConsignmentReadPending::AuthenticatedUidUnavailable)
        })?;
        tokio::time::timeout_at(tokio_deadline, session.check_internal_current(deadline))
            .await
            .map_err(|elapsed| {
                tracing::warn!(
                    world = world.as_str(),
                    error = %elapsed,
                    "收件就绪复核会话当前性达到预算截止"
                );
                pending(ConsignmentReadPending::TransientReadUnavailable)
            })?
            .map_err(|error| pending(evidence_pending(error)))?;
        Ok(MailEvidenceSessionDraft {
            session_id: uuid::Uuid::new_v4(),
            world: binding.world,
            bot_uid: binding.authenticated_uid,
            player_name: binding.player_name,
            credential_id,
            credential_version,
            runtime_generation,
            protocol_version: binding.protocol_version.to_owned(),
            binding_digest: binding.digest,
        })
    }

    async fn find_quarantine_row(
        &self,
        world: MoogleMailWorld,
        locator: &QuarantineMailLocator,
        deadline: Instant,
    ) -> Result<ConsignmentListRow, ConsignmentReadPending> {
        if deadline <= Instant::now() {
            return Err(ConsignmentReadPending::TransientReadUnavailable);
        }
        let tokio_deadline = tokio::time::Instant::from_std(deadline);
        // 详情 GET 已把原信标为已读；先读 Read Mail，再读 Inbox 覆盖尚未移出收件箱的旧状态。
        for read_mail in [true, false] {
            if deadline <= Instant::now() {
                return Err(ConsignmentReadPending::TransientReadUnavailable);
            }
            let operation =
                if read_mail { MoogleMailOperation::ReadMail } else { MoogleMailOperation::Inbox };
            let session = tokio::time::timeout_at(
                tokio_deadline,
                self.credentials.begin_read(world, operation),
            )
            .await
            .map_err(|elapsed| {
                tracing::warn!(
                    world = world.as_str(),
                    error = %elapsed,
                    "隔离重读列表取读会话达到预算截止"
                );
                ConsignmentReadPending::TransientReadUnavailable
            })?
            .map_err(pending_reason)?;
            if deadline <= Instant::now() {
                return Err(ConsignmentReadPending::TransientReadUnavailable);
            }
            let round =
                self.client.read_round(session.cookie(), world, false).map_err(pending_reason)?;
            let list = match tokio::time::timeout_at(
                tokio_deadline,
                self.client.observe_incoming_list(
                    session.cookie(),
                    &round,
                    self.config.maximum_pages,
                    read_mail,
                ),
            )
            .await
            {
                Ok(Ok(list)) if Instant::now() < deadline => list,
                Ok(Err(error)) => {
                    if error.is_session_expired() {
                        let _ = session.invalidate_current().await;
                    }
                    return Err(pending_reason(error));
                }
                _ => return Err(ConsignmentReadPending::TransientReadUnavailable),
            };
            let row = list
                .summaries
                .iter()
                .find(|summary| locator_matches(locator, summary))
                .map(super::consignment_candidate::row_from_summary);
            match tokio::time::timeout_at(
                tokio_deadline,
                self.client.check_read_round(session.cookie(), &round),
            )
            .await
            {
                Ok(Ok(())) if Instant::now() < deadline => {}
                Ok(Err(error)) => {
                    if error.is_session_expired() {
                        let _ = session.invalidate_current().await;
                    }
                    return Err(pending_reason(error));
                }
                _ => return Err(ConsignmentReadPending::TransientReadUnavailable),
            }
            tokio::time::timeout_at(tokio_deadline, session.check_current())
                .await
                .map_err(|elapsed| {
                    tracing::warn!(
                        world = world.as_str(),
                        error = %elapsed,
                        "隔离重读列表复核会话当前性达到预算截止"
                    );
                    ConsignmentReadPending::TransientReadUnavailable
                })?
                .map_err(pending_reason)?;
            if let Some(row) = row {
                return Ok(row);
            }
        }
        Err(ConsignmentReadPending::TransientReadUnavailable)
    }
}

fn evidence_pending(error: InternalEvidenceError) -> ConsignmentReadPending {
    match error {
        InternalEvidenceError::Unsupported
        | InternalEvidenceError::Unproven
        | InternalEvidenceError::InvalidRequest => {
            ConsignmentReadPending::AuthenticatedUidUnavailable
        }
        InternalEvidenceError::Unavailable
        | InternalEvidenceError::Expired
        | InternalEvidenceError::Revoked => ConsignmentReadPending::TransientReadUnavailable,
    }
}

fn locator_matches(
    locator: &QuarantineMailLocator,
    summary: &crate::clients::mooglemail::parser::MoogleMailSummary,
) -> bool {
    summary.external_mail_id == locator.external_mail_id
        && summary.world == MoogleMailWorld::from(locator.world)
        && (locator.sender.is_empty() || summary.sender == locator.sender)
        && subject_matches(&locator.subject, &summary.subject)
        && (locator.received_minute_raw.is_empty()
            || summary.received_minute_raw == locator.received_minute_raw)
}

/// 列表标题按 35 字节截断；定位保存的是规范系统主题，必须按可证明前缀匹配。
fn subject_matches(locator_subject: &str, list_subject: &str) -> bool {
    if locator_subject.is_empty() {
        return true;
    }
    if list_subject.eq_ignore_ascii_case(locator_subject) {
        return true;
    }
    subject_is_list_projection(
        &list_subject.to_ascii_lowercase(),
        &locator_subject.to_ascii_lowercase(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use auction_application::admin::{
        AdminCredentialRuntimeOwnership, AdminCredentialRuntimeWriter,
    };
    use auction_application::core::ApplicationFuture;
    use auction_application::mail::QuarantineMailLocator;
    use auction_application::settlement::MailRuntimeBinding;
    use auction_domain::SettlementWorld;
    use auction_test_support::mooglemail::{Fault, MailDouble};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::super::consignment::{ConsignmentReadOutcome, ConsignmentReadPending};
    use super::super::{MoogleMailGateway, MoogleMailGatewayConfig};
    use crate::clients::mooglemail::{
        MoogleMailClient, MoogleMailClientConfig, MoogleMailCookie, MoogleMailCredentialSet,
        MoogleMailOperation, MoogleMailRuntimeCredential, MoogleMailWorld,
    };

    struct CountingInvalidation(AtomicUsize);

    impl AdminCredentialRuntimeWriter for CountingInvalidation {
        fn mark_invalid(&self, _credential_id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    struct ValidOwner;

    impl AdminCredentialRuntimeOwnership for ValidOwner {
        fn check(&self) -> ApplicationFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }

        fn is_valid(&self) -> bool {
            true
        }

        fn mail_runtime_binding(&self) -> Option<MailRuntimeBinding> {
            Some(MailRuntimeBinding { generation: 1 })
        }

        fn revoke_internal_use(&self) {}
    }

    fn gateway(
        server: &MailDouble,
        request_timeout: Duration,
        invalidation: Arc<CountingInvalidation>,
    ) -> (MoogleMailGateway, MoogleMailCredentialSet) {
        let client = MoogleMailClient::with_config(MoogleMailClientConfig {
            endpoint: server.endpoint(),
            maximum_response_bytes: 8 * 1024 * 1024,
            minimum_request_interval: Duration::from_millis(1),
            request_timeout,
        })
        .expect("loopback client");
        let credentials = MoogleMailCredentialSet::from_runtime_credentials(
            vec![MoogleMailRuntimeCredential {
                credential_id: Uuid::from_u128(0xd001),
                state_version: 1,
                world: None,
                player_name: None,
                cookie: MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
                    .expect("fixture cookie"),
            }],
            invalidation,
            Some(Arc::new(ValidOwner)),
        )
        .expect("runtime credentials");
        let gateway = MoogleMailGateway::new(
            Arc::new(client),
            credentials.clone(),
            MoogleMailGatewayConfig {
                maximum_pages: 4,
                sender_allowlist: Vec::new(),
                sender_allowlist_disabled: true,
                fetch_budget: Duration::from_secs(5),
            },
        )
        .expect("gateway");
        (gateway, credentials)
    }

    fn locator() -> QuarantineMailLocator {
        QuarantineMailLocator {
            world: SettlementWorld::Main,
            external_mail_id: "3125305".to_owned(),
            sender: String::new(),
            subject: String::new(),
            received_minute_raw: String::new(),
            received_at: Timestamp::now(),
        }
    }

    #[tokio::test]
    async fn reread_quarantine_times_out_when_exclusive_lock_or_remote_read_exceeds_deadline() {
        let server = MailDouble::start().await.expect("loopback server");
        let invalidation = Arc::new(CountingInvalidation(AtomicUsize::new(0)));
        let (gw, credentials) = gateway(&server, Duration::from_secs(5), invalidation);

        // 场景 1：独占写锁被占用时，`begin_exclusive` 必须受 `deadline` 约束并快速失败关闭。
        let _held = credentials
            .begin_exclusive(MoogleMailWorld::Main, MoogleMailOperation::Detail)
            .await
            .expect("占用独占锁");
        let started = Instant::now();
        let outcome =
            gw.reread_quarantine(&locator(), Instant::now() + Duration::from_millis(40)).await;
        assert!(matches!(
            outcome,
            ConsignmentReadOutcome::Pending(ConsignmentReadPending::TransientReadUnavailable)
        ));
        assert!(started.elapsed() < Duration::from_secs(1), "独占锁等待不得绕过 deadline");
        drop(_held);

        // 场景 2：远端列表读取慢于外层 deadline，`find_quarantine_row` 必须在 deadline 处中止。
        server.set_fault(Some(Fault::Timeout(Duration::from_secs(3))));
        let started = Instant::now();
        let outcome =
            gw.reread_quarantine(&locator(), Instant::now() + Duration::from_millis(80)).await;
        assert!(matches!(
            outcome,
            ConsignmentReadOutcome::Pending(ConsignmentReadPending::TransientReadUnavailable)
        ));
        assert!(started.elapsed() < Duration::from_secs(1), "find_quarantine_row 超时不得拖延");

        // 场景 3：`readiness_session` 的 `begin_exclusive` 同样受 deadline 约束。
        let _held = credentials
            .begin_exclusive(MoogleMailWorld::Main, MoogleMailOperation::Detail)
            .await
            .expect("占用独占锁");
        let started = Instant::now();
        let readiness = gw
            .readiness_session(MoogleMailWorld::Main, Instant::now() + Duration::from_millis(40))
            .await;
        assert!(readiness.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn reread_quarantine_invalidates_session_on_session_expired() {
        let server = MailDouble::start().await.expect("loopback server");
        let invalidation = Arc::new(CountingInvalidation(AtomicUsize::new(0)));
        let (gw, _credentials) =
            gateway(&server, Duration::from_secs(5), Arc::clone(&invalidation));
        // inbox/read_mail 列表之后在 detail GET 返回登录跳转 -> SessionExpired。
        server.set_fault(Some(Fault::CookieInvalid));

        let outcome =
            gw.reread_quarantine(&locator(), Instant::now() + Duration::from_secs(2)).await;
        assert!(matches!(
            outcome,
            ConsignmentReadOutcome::Pending(ConsignmentReadPending::TransientReadUnavailable)
        ));
        assert!(
            invalidation.0.load(Ordering::SeqCst) >= 1,
            "SessionExpired 必须立即调用 invalidate_current 撤销失效凭据"
        );
    }
}
