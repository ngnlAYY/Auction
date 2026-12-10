//! v2 确定拒绝的测试入口；拒绝闭集与 000134 的结果码 CHECK 逐项对应。

use auction_application::consignment::{
    ConsignmentError, DepositActor, DepositBusinessRejection, DepositOperation,
};
use auction_application::core::RequestHash;

use super::super::errors::WriteError;
use super::super::ledger::DepositArbitration;
use super::super::session::{LockKeys, with_deposit_transaction};
use super::TestDepositLocks;
use super::TestDepositOutcome;
use super::TestDepositTarget;
use super::primitives::fixture_now;
use crate::database::DatabaseStore;

impl DatabaseStore {
    /// 首次写入或重放一条确定拒绝；只写安全回执与拒绝审计，不写业务事件。
    pub async fn test_deposit_submit_rejection(
        &self,
        locks: TestDepositLocks,
        actor: DepositActor,
        operation: DepositOperation,
        target: TestDepositTarget,
        request_hash: [u8; 32],
        rejection: DepositBusinessRejection,
    ) -> Result<TestDepositOutcome, ConsignmentError> {
        let keys = LockKeys {
            command_id: locks.command_id,
            sellers: &locks.sellers,
            equipment: &locks.equipment,
        };
        let target: super::super::ledger::DepositTarget = target.into();
        let input = (actor, operation, target, request_hash, rejection);
        with_deposit_transaction(self, keys, &locks.mail_keys, &input, |input, tx| {
            Box::pin(async move {
                match tx
                    .arbitrate(
                        input.0.clone(),
                        input.1,
                        input.2.clone(),
                        RequestHash::new(input.3),
                        None,
                    )
                    .await?
                {
                    DepositArbitration::Replay(stored) => {
                        Ok(TestDepositOutcome::Replay(stored.into()))
                    }
                    DepositArbitration::First(writer) => {
                        let now = fixture_now()?;
                        // 测试入口只用于已存在的目标；目标不存在时失败关闭。
                        let stored =
                            writer.finish_rejection(input.4, now).await?.ok_or_else(|| {
                                WriteError::invariant("consignment_test_missing_target")
                            })?;
                        Ok(TestDepositOutcome::First(stored.into()))
                    }
                }
            })
        })
        .await
        .map_err(WriteError::into_application)
    }
}
