//! 在已有身份/现金 session 中复用既有 Sent 解析，不重取 guard、不推算原 COD 金额。

use std::time::{Duration, Instant};

use auction_application::settlement::{
    InternalEvidenceError as Error, InternalEvidenceRequest, InternalSentCollectionTarget,
    MailAccountEvidenceBinding, PreparedSettlementInternalEvidence,
    VerifiedMailSentCollectionObservation,
};
use auction_time::Timestamp;

use super::credentials::MoogleMailCredentialSession;
use super::internal::{CleanComposeWorlds, map_read_error};
use super::reader::MoogleMailGateway;
use crate::clients::mooglemail::parser::subject_is_list_projection;
use crate::clients::mooglemail::protocol::{MoogleMailOperation, MoogleMailWorld};
use crate::safe_diagnostics;

impl MoogleMailGateway {
    pub(super) async fn prepare_with_sent(
        &self,
        mut request: InternalEvidenceRequest,
        target: InternalSentCollectionTarget,
    ) -> Result<PreparedSettlementInternalEvidence, Error> {
        if !request.validate() || !target.validate() {
            return Err(Error::InvalidRequest);
        }
        // 与不带 Sent 的入口同一预算：叠加读取路径的 fetch_budget 会让长 Sent 回扫永远超时。
        request.deadline =
            auction_application::settlement::internal_evidence_deadline(request.deadline);
        let deadline = request.deadline;
        tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), async {
            let session = self
                .credentials
                .begin_exclusive(
                    MoogleMailWorld::from(request.world),
                    MoogleMailOperation::Identity,
                )
                .await
                .map_err(map_read_error)?;
            // 同一 guard 内两段证据共用 compose 证明记录：实收世界已证明干净时不再重读。
            let mut clean = CleanComposeWorlds::default();
            let mut snapshot =
                self.read_internal_evidence_with_compose(&session, &request, &mut clean).await?;
            snapshot.sent_collection = Some(
                self.read_sent_collection_in_session(
                    &session,
                    &snapshot.identity,
                    &target,
                    deadline,
                    &mut clean,
                )
                .await?,
            );
            snapshot.digest = snapshot.compute_digest();
            // Sent 读取已在 read_deadline 内完成 owner 复核；不占用预留给提交的一秒再探测。
            PreparedSettlementInternalEvidence::new(snapshot, Box::new(session), deadline)
        })
        .await
        .map_err(safe_diagnostics::warn_map(
            "mooglemail_evidence",
            "prepare_sent_timeout",
            || Error::Expired,
        ))?
    }

    /// 同 session 窄读取入口；调用方保留原 guard/绝对预算，禁止嵌套 begin_exclusive。
    /// target 只来自可信成功 delivery；本方法不凭零剩余资产推算原金额或资金化资格。
    /// `clean` 是同一证据调用的 compose 证明记录，实收世界已证明干净时不再重读。
    pub(super) async fn read_sent_collection_in_session(
        &self,
        session: &MoogleMailCredentialSession,
        identity: &MailAccountEvidenceBinding,
        target: &InternalSentCollectionTarget,
        deadline: Instant,
        clean: &mut CleanComposeWorlds,
    ) -> Result<VerifiedMailSentCollectionObservation, Error> {
        if !target.validate() || !identity.validate() || !self.credentials.owns_session(session) {
            return Err(Error::InvalidRequest);
        }
        let now = Timestamp::now();
        if identity.observed_at > now
            || now - identity.observed_at
                > auction_time::Duration::seconds(
                    auction_application::settlement::INTERNAL_EVIDENCE_MAX_AGE_SECONDS,
                )
        {
            return Err(Error::Expired);
        }
        let read_deadline = deadline.checked_sub(Duration::from_secs(1)).ok_or(Error::Expired)?;
        if read_deadline <= Instant::now() {
            return Err(Error::Expired);
        }
        tokio::time::timeout_at(tokio::time::Instant::from_std(read_deadline), async {
            let world = MoogleMailWorld::from(target.world);
            let (credential_id, version, runtime, _) =
                session.internal_credential_binding(world)?;
            if identity.credential_id != credential_id
                || identity.credential_version != version
                || identity.runtime != runtime
            {
                return Err(Error::Revoked);
            }
            let binding = if identity.world == target.world {
                identity.clone()
            } else {
                self.read_identity_in_session(session, world, read_deadline).await?
            };
            if !identity.same_account(&binding) {
                return Err(Error::Unproven);
            }
            self.require_clean_compose(session, world, clean).await?;
            // 原路径已经严格核对列表与详情的 MID/world/recipient/subject/sent_at 和资产矩阵。
            let observed = match self
                .read_sent_with_cookie(
                    world,
                    &target.external_mail_id,
                    Timestamp::now(),
                    session.cookie(),
                    true,
                    tokio::time::Instant::from_std(read_deadline),
                )
                .await
            {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    if error.is_session_expired() {
                        let _ = session.invalidate_internal_current().await;
                    }
                    return Err(map_read_error(error));
                }
            };
            if !observed.validate()
                || observed.external_mail_id != target.external_mail_id
                || observed.world != world
                // HV 玩家名大小写不敏感，页面渲染的大小写可能与冻结收件人不同。
                || !observed.recipient.eq_ignore_ascii_case(&target.recipient)
                || !subject_is_list_projection(&target.subject, &observed.subject)
                || target.expected_sent_at.is_some_and(|expected| expected != observed.sent_at)
                || !observed.collected
            {
                return Err(Error::Unproven);
            }
            session.check_internal_current(read_deadline).await?;
            let observed_at = Timestamp::now();
            if identity.observed_at > observed_at
                || observed_at - identity.observed_at
                    > auction_time::Duration::seconds(
                        auction_application::settlement::INTERNAL_EVIDENCE_MAX_AGE_SECONDS,
                    )
            {
                return Err(Error::Expired);
            }
            let mut evidence = VerifiedMailSentCollectionObservation {
                binding,
                external_mail_id: observed.external_mail_id,
                recipient: observed.recipient,
                subject: observed.subject,
                sent_at: observed.sent_at,
                observed_at,
                remaining_credits: observed.remaining_credits,
                cod_pending: observed.cod_pending,
                remaining_equipment_ids: observed.remaining_equipment_ids,
                collected: observed.collected,
                digest: [0; 32],
            };
            evidence.digest = evidence.compute_digest();
            Ok(evidence)
        })
        .await
        .map_err(safe_diagnostics::warn_map(
            "mooglemail_evidence",
            "read_collection_timeout",
            || Error::Expired,
        ))?
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use auction_application::settlement::{
        InternalEvidenceError, InternalEvidencePurpose, InternalEvidenceRequest,
        InternalSentCollectionTarget,
    };
    use auction_domain::World;
    use auction_test_support::mooglemail::MailDouble;
    use uuid::Uuid;

    use crate::clients::mooglemail::test_support::{NoInvalidation, ValidOwner, loopback_client};
    use crate::clients::mooglemail::{
        MoogleMailCookie, MoogleMailCredentialSet, MoogleMailGateway, MoogleMailGatewayConfig,
        MoogleMailRuntimeCredential,
    };

    /// 带 Sent 的内部证据只受内部证据预算约束：读取路径预算很小也不能把它判成超时。
    #[tokio::test]
    async fn sent_evidence_is_not_capped_by_the_fetch_budget() {
        let server = MailDouble::start().await.expect("loopback server");
        let credentials = MoogleMailCredentialSet::from_runtime_credentials(
            vec![MoogleMailRuntimeCredential {
                credential_id: Uuid::new_v4(),
                state_version: 1,
                world: None,
                player_name: None,
                cookie: MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
                    .expect("fixture cookie"),
            }],
            Arc::new(NoInvalidation),
            Some(Arc::new(ValidOwner)),
        )
        .expect("runtime credential set");
        let gateway = MoogleMailGateway::new(
            Arc::new(loopback_client(server.endpoint(), Duration::from_secs(5))),
            credentials,
            MoogleMailGatewayConfig {
                fetch_budget: Duration::from_millis(500),
                ..MoogleMailGatewayConfig::default()
            },
        )
        .expect("gateway");
        let error = gateway
            .prepare_with_sent(
                InternalEvidenceRequest {
                    operation_id: Uuid::new_v4(),
                    purpose: InternalEvidencePurpose::SettlementClaim {
                        obligation_id: Uuid::new_v4(),
                        claim_token: Uuid::new_v4(),
                        claim_fencing: 1,
                        state_version: 1,
                    },
                    world: World::Main,
                    equipment: None,
                    observe_main_cash: false,
                    deadline: Instant::now() + Duration::from_secs(60),
                },
                InternalSentCollectionTarget {
                    external_mail_id: "3125366".to_owned(),
                    world: World::Main,
                    recipient: "FixtureBuyer".to_owned(),
                    subject: "Auction seller payout".to_owned(),
                    expected_sent_at: None,
                },
            )
            .await
            .err();
        // 未装配论坛资料能力：走到能力检查即说明没有在预算换算处提前超时。
        assert_eq!(error, Some(InternalEvidenceError::Unsupported));
    }
}
