//! 订单复核的只读 Sent 读取适配：把原 attempt 冻结的 Send 身份交给 MoogleMail 投递传输的只读复核入口。
//!
//! 不变量 4、6、7：只读，不取写锁、不 POST；世界与冻结 Send 身份不一致时不读，按“查不到”交完成推导
//! （`still_unknown`）。冻结 Credits 与 COD、附件一起交给复核入口逐项比对（现金轮的载体 1、卖款 S、退款 P）。
//! 收件人与主题只进入本次比对，不进日志。

use std::sync::Arc;

use auction_application::consignment::{ConsignmentFuture, RecheckDispatchAttempt};
use auction_application::core::Clock;
use auction_integrations::mooglemail::{
    ConsignmentDispatchRecheck, ConsignmentDispatchRecheckTarget, MoogleMailDeliveryTransport,
    MoogleMailWorld,
};
use auction_jobs::consignment::{DispatchSentReader, SentObservation};

/// 经 Worker 已装配的投递传输只读复核寄售派发。
pub struct MoogleMailDispatchSentReader {
    /// 与派发同一个 transport 实例（只用其只读入口）。
    pub transport: Arc<MoogleMailDeliveryTransport>,
    /// Sent 观察时刻来源。
    pub clock: Arc<dyn Clock>,
}

impl DispatchSentReader for MoogleMailDispatchSentReader {
    fn find_sent<'a>(
        &'a self,
        attempt: &'a RecheckDispatchAttempt,
    ) -> ConsignmentFuture<'a, Option<SentObservation>> {
        Box::pin(async move {
            let world = MoogleMailWorld::from(attempt.world);
            let expectation = &attempt.expectation;
            // 冻结 Send 身份的世界必须就是轮的世界。
            if expectation.world_id != world.as_str() {
                tracing::warn!(
                    code = "recheck_identity_mismatch",
                    "订单复核的冻结 Send 身份不符，不读取"
                );
                return Ok(None);
            }
            let target = ConsignmentDispatchRecheckTarget {
                world,
                sending_at: attempt.sending_at,
                recipient: expectation.recipient.clone(),
                subject: expectation.subject.clone(),
                body_digest: expectation.body_digest,
                credits: expectation.credits,
                cod: expectation.cod,
                equipment_ids: expectation.equipment_ids.clone(),
                credential: expectation.credential.clone(),
            };
            Ok(match self.transport.recheck_consignment_dispatch(&target).await {
                ConsignmentDispatchRecheck::Found(sent) => Some(SentObservation {
                    sent_mid: sent.sent_mid,
                    observed_at: self.clock.now(),
                    validator_version: sent.validator_version.to_owned(),
                    evidence_digest: sent.evidence_digest,
                }),
                ConsignmentDispatchRecheck::CredentialMismatch => {
                    tracing::warn!(
                        code = "recheck_credential_mismatch",
                        "订单复核当前会话凭据与冻结发送绑定不符，保持待确认"
                    );
                    None
                }
                ConsignmentDispatchRecheck::NotFound | ConsignmentDispatchRecheck::Unavailable => {
                    None
                }
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use auction_application::admin::{
        AdminCredentialRuntimeOwnership, AdminCredentialRuntimeWriter,
    };
    use auction_application::consignment::RecheckDispatchAttempt;
    use auction_application::core::{ApplicationError, ApplicationFuture, Clock};
    use auction_application::delivery::{DeliverySendCredentialBinding, DeliverySendExpectation};
    use auction_application::mail::{MailLoginKey, MailLoginKeyReader};
    use auction_application::settlement::MailRuntimeBinding;
    use auction_domain::SettlementWorld;
    use auction_integrations::mooglemail::{
        MoogleMailClient, MoogleMailClientConfig, MoogleMailCookie, MoogleMailCredentialSet,
        MoogleMailDeliveryTransport,
    };
    use auction_jobs::consignment::DispatchSentReader;
    use auction_test_support::mooglemail::MailDouble;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::MoogleMailDispatchSentReader;

    struct NoLoginKeys;

    impl MailLoginKeyReader for NoLoginKeys {
        fn read(&self, _user_id: Uuid) -> ApplicationFuture<'_, MailLoginKey> {
            Box::pin(async { Err(ApplicationError::CapabilityUnavailable("login key")) })
        }
    }

    struct StaticOwnership(i64);

    impl AdminCredentialRuntimeOwnership for StaticOwnership {
        fn check(&self) -> ApplicationFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }

        fn is_valid(&self) -> bool {
            true
        }

        fn mail_runtime_binding(&self) -> Option<MailRuntimeBinding> {
            Some(MailRuntimeBinding { generation: self.0 })
        }

        fn revoke_internal_use(&self) {}
    }

    struct FixedClock(Timestamp);

    impl Clock for FixedClock {
        fn now(&self) -> Timestamp {
            self.0
        }
    }

    struct NoInvalidation;

    impl AdminCredentialRuntimeWriter for NoInvalidation {
        fn mark_invalid(&self, _credential_id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn recheck_forwards_credential_binding_and_rejects_mismatch_without_reading_sent() {
        let server = MailDouble::start().await.expect("loopback server");
        server.set_captured_pages_complete(true);
        let client = MoogleMailClient::with_config(MoogleMailClientConfig {
            endpoint: server.endpoint(),
            maximum_response_bytes: 8 * 1024 * 1024,
            minimum_request_interval: Duration::from_millis(1),
            request_timeout: Duration::from_secs(5),
        })
        .expect("loopback client");
        let active_credential = Uuid::from_u128(0xa1);
        let credentials = MoogleMailCredentialSet::from_runtime_credentials(
            vec![auction_integrations::mooglemail::MoogleMailRuntimeCredential {
                credential_id: active_credential,
                state_version: 2,
                world: None,
                player_name: None,
                cookie: MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
                    .expect("fixture cookie"),
            }],
            Arc::new(NoInvalidation),
            Some(Arc::new(StaticOwnership(10))),
        )
        .expect("runtime credential set");
        let transport =
            Arc::new(MoogleMailDeliveryTransport::new(client, credentials, Arc::new(NoLoginKeys)));
        let reader = MoogleMailDispatchSentReader {
            transport,
            clock: Arc::new(FixedClock(
                Timestamp::parse_from_rfc3339("2026-01-01T00:00:00Z").expect("时刻"),
            )),
        };

        let base_expectation = DeliverySendExpectation {
            world_id: "main".to_owned(),
            recipient: "Uqqkeyxklyws".to_owned(),
            subject: "Auction seller payout [b11a4e25-ad30-544e-b717-52ccd3e3f4cc]".to_owned(),
            body_digest: [
                68, 172, 236, 238, 1, 105, 127, 219, 174, 226, 131, 217, 65, 206, 61, 81, 252, 164,
                148, 76, 172, 112, 110, 50, 52, 87, 35, 43, 163, 120, 102, 151,
            ],
            credits: 0,
            cod: 0,
            equipment_ids: Vec::new(),
            credential: Some(DeliverySendCredentialBinding {
                credential_id: Uuid::from_u128(0xb2),
                credential_version: 2,
                runtime_generation: 10,
            }),
        };
        let mismatched = RecheckDispatchAttempt {
            attempt_id: Uuid::from_u128(1),
            round_id: Uuid::from_u128(2),
            obligation_id: Uuid::from_u128(3),
            round: 1,
            leg: "original".to_owned(),
            delivery_id: Uuid::from_u128(4),
            fence: 1,
            bot_uid: "7001".to_owned(),
            world: SettlementWorld::Main,
            expectation: base_expectation.clone(),
            sending_at: Timestamp::parse_from_rfc3339("2000-01-01T00:00:00Z").expect("时刻"),
            started_at: Timestamp::parse_from_rfc3339("2000-01-01T00:00:00Z").expect("时刻"),
        };
        assert!(reader.find_sent(&mismatched).await.expect("复核返回").is_none());
        assert_eq!(server.read_requests(), 0, "凭据不符时不得读取 Sent 箱");

        let matched = RecheckDispatchAttempt {
            expectation: DeliverySendExpectation {
                credential: Some(DeliverySendCredentialBinding {
                    credential_id: active_credential,
                    credential_version: 2,
                    runtime_generation: 10,
                }),
                ..base_expectation
            },
            ..mismatched
        };
        let found = reader.find_sent(&matched).await.expect("复核返回").expect("同凭据应找到");
        assert_eq!(found.sent_mid, "3125305");
    }
}
