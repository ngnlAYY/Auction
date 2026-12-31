//! 持久资金策略控制现金观察；记账模式仍刷新恢复积压，不读取余额或伪造现金证明。

use std::sync::Arc;

use auction_domain::World;
use auction_time::Timestamp;

use crate::errors::ApplicationError;
use crate::errors::diagnostics::{
    DiagnosticContext, DiagnosticError, DiagnosticLevel, diagnosed, record_error,
};
use crate::ports::core::RepositoryError;
use crate::ports::recovery::{
    RecoveryBalanceStatus, RecoveryEvidenceStatus, RecoveryHealthConfig, RecoveryHealthStore,
    RecoveryHealthUpdate,
};
use crate::ports::settlement::SettlementFulfillmentEvidenceReader;

/// 刷新 recovery health；仅严格现金策略读取外部 Balance。
pub struct RecoveryHealthService {
    config: RecoveryHealthConfig,
    store: Arc<dyn RecoveryHealthStore>,
    balances: Arc<dyn SettlementFulfillmentEvidenceReader>,
    funding_policy_reader: Option<Arc<dyn crate::ports::settlement::FundingPolicyReader>>,
}

impl RecoveryHealthService {
    /// 建立 health 刷新服务；外部读取失败通常落为 unavailable，账号战斗中则落为 busy。
    pub fn new(
        config: RecoveryHealthConfig,
        store: Arc<dyn RecoveryHealthStore>,
        balances: Arc<dyn SettlementFulfillmentEvidenceReader>,
    ) -> Result<Self, &'static str> {
        config.validate()?;
        Ok(Self { config, store, balances, funding_policy_reader: None })
    }

    /// 与履约和投递共用数据库持久策略，避免健康轮询单独采集记账账号余额。
    pub fn with_funding_policy_reader(
        mut self,
        reader: Arc<dyn crate::ports::settlement::FundingPolicyReader>,
    ) -> Self {
        self.funding_policy_reader = Some(reader);
        self
    }

    /// 按持久资金策略与 world 集合刷新安全投影；记账模式仅刷新非现金计数。
    pub async fn refresh(&self, now: Timestamp) -> Result<(), ApplicationError> {
        if now.timestamp_nanos_opt().is_none() {
            return Err(ApplicationError::Repository(RepositoryError::Failed(
                "recovery health 刷新时间无效".to_owned(),
            )));
        }

        let observe_cash = match &self.funding_policy_reader {
            Some(reader) => reader
                .funding_policy()
                .await
                .map_err(diagnosed(
                    DiagnosticLevel::Warn,
                    "recovery_health",
                    "read_funding_policy",
                    || {
                        ApplicationError::Repository(RepositoryError::Failed(
                            "recovery health 资金策略暂不可用".to_owned(),
                        ))
                    },
                ))?
                .observes_cash(),
            None => true,
        };
        // 两个结算世界每轮都重算积压。记账模式不读取任何外部余额，只投影 not_applicable，
        // 与是否配置邮箱无关；现金模式只读取已配置邮箱的世界，未配置世界写回未知以便告警，
        // 不让邮箱移除前或记账模式下留下的状态与计数停在旧值。
        for world in [World::Main, World::Isekai] {
            let mut update = RecoveryHealthUpdate {
                world,
                balance_credits: None,
                balance_observed_at: None,
                balance_status: RecoveryBalanceStatus::Unavailable,
                evidence_last_success_at: None,
                evidence_status: RecoveryEvidenceStatus::Unavailable,
                updated_at: now,
            };

            if !observe_cash {
                update.balance_status = RecoveryBalanceStatus::NotApplicable;
                update.evidence_status = RecoveryEvidenceStatus::NotApplicable;
                // 不写新余额或成功时间；原历史值由存储保留，状态明确其已不参与当前健康。
                update.validate().map_err(|message| {
                    ApplicationError::Repository(RepositoryError::Failed(message.to_owned()))
                })?;
                self.store.refresh_world_health(update).await?;
                continue;
            }

            if !self.config.worlds.contains(&world) {
                update.balance_status = RecoveryBalanceStatus::Unknown;
                update.evidence_status = RecoveryEvidenceStatus::Unknown;
                update.validate().map_err(|message| {
                    ApplicationError::Repository(RepositoryError::Failed(message.to_owned()))
                })?;
                self.store.refresh_world_health(update).await?;
                continue;
            }

            match self.balances.read_balance(world, now).await {
                Ok(snapshot) => {
                    let valid_snapshot = snapshot.world == world
                        && snapshot.credits >= 0
                        && snapshot.observed_at.timestamp_nanos_opt().is_some()
                        && snapshot.observed_at <= now;
                    if valid_snapshot {
                        let observed_at = snapshot.observed_at;
                        update.balance_credits = Some(snapshot.credits);
                        update.balance_observed_at = Some(observed_at);
                        update.evidence_last_success_at = Some(observed_at);
                        if now
                            .signed_duration_since(observed_at)
                            .to_std()
                            .is_ok_and(|age| age > self.config.evidence_stale_after)
                        {
                            update.balance_status = RecoveryBalanceStatus::Stale;
                            update.evidence_status = RecoveryEvidenceStatus::Stale;
                        } else {
                            update.balance_status =
                                if snapshot.credits < self.config.low_balance_threshold {
                                    RecoveryBalanceStatus::Low
                                } else {
                                    RecoveryBalanceStatus::Ok
                                };
                            update.evidence_status = RecoveryEvidenceStatus::Fresh;
                        }
                    }
                }
                Err(ApplicationError::FulfillmentAccountBusy) => {
                    update.balance_status = RecoveryBalanceStatus::Busy;
                }
                Err(error) => {
                    record_error(
                        DiagnosticLevel::Warn,
                        error.diagnostic_kind(),
                        "recovery_health",
                        "read_balance",
                        DiagnosticContext::default(),
                    );
                }
            }

            update.validate().map_err(|message| {
                ApplicationError::Repository(RepositoryError::Failed(message.to_owned()))
            })?;
            self.store.refresh_world_health(update).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use auction_domain::World;
    use auction_time::Timestamp;

    use super::RecoveryHealthService;
    use crate::ports::core::ApplicationFuture;
    use crate::ports::recovery::{
        RecoveryBalanceStatus, RecoveryEvidenceStatus, RecoveryHealthConfig, RecoveryHealthStore,
        RecoveryHealthUpdate,
    };
    use crate::ports::settlement::{
        SettlementFulfillmentBalanceEvidence, SettlementFulfillmentEvidenceReader,
        SettlementFulfillmentSentEvidence,
    };
    use crate::ports::test_support::block_on;

    #[derive(Default)]
    struct Updates(Mutex<Vec<RecoveryHealthUpdate>>);

    impl RecoveryHealthStore for Updates {
        fn refresh_world_health(&self, update: RecoveryHealthUpdate) -> ApplicationFuture<'_, ()> {
            self.0.lock().expect("记录更新").push(update);
            Box::pin(async { Ok(()) })
        }
    }

    struct UnreadableBalances;

    impl SettlementFulfillmentEvidenceReader for UnreadableBalances {
        fn read_sent(
            &self,
            _world: World,
            _external_mail_id: String,
        ) -> ApplicationFuture<'_, SettlementFulfillmentSentEvidence> {
            Box::pin(async { Err(crate::errors::ApplicationError::FulfillmentAccountBusy) })
        }

        fn read_balance(
            &self,
            world: World,
            _observed_at: Timestamp,
        ) -> ApplicationFuture<'_, SettlementFulfillmentBalanceEvidence> {
            assert_eq!(world, World::Main, "未配置邮箱的世界不得读取余额");
            Box::pin(async { Err(crate::errors::ApplicationError::FulfillmentAccountBusy) })
        }
    }

    #[test]
    fn unconfigured_world_is_refreshed_as_unknown() {
        let store = Arc::new(Updates::default());
        let service = RecoveryHealthService::new(
            RecoveryHealthConfig {
                worlds: vec![World::Main],
                low_balance_threshold: 0,
                evidence_stale_after: Duration::from_secs(60),
            },
            store.clone(),
            Arc::new(UnreadableBalances),
        )
        .expect("健康配置");

        block_on(service.refresh(Timestamp::now())).expect("刷新");

        let updates = store.0.lock().expect("读取更新");
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].balance_status, RecoveryBalanceStatus::Busy);
        assert_eq!(updates[1].world, World::Isekai);
        assert_eq!(updates[1].balance_status, RecoveryBalanceStatus::Unknown);
        assert_eq!(updates[1].evidence_status, RecoveryEvidenceStatus::Unknown);
    }
}
