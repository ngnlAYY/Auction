//! 隔离解除后的原 owner 交接：退件案件与恢复流程都在同一顶层事务内交给旧消费者。

use auction_application::consignment::ConsignmentError;
use auction_time::Timestamp;
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction;
use crate::database::consignment::commands::errors::WriteError;
#[cfg(feature = "test-db")]
use crate::database::consignment::deposit::repository::DepositRepository;
use crate::database::recovery::scheduler::{RecoveryHandoff, RecoveryHandoffError};
use crate::database::settlement::fulfillment::{
    ReturnCaseIntakeError, consume_return_for_mail_in_tx,
};

/// 交还原拍卖退件案件：复用旧消费者的事务内写入链，返回可空义务与原证据引用。
pub(crate) async fn handoff_return_case_in_tx(
    transaction: &mut TrackedTransaction<'_, Postgres>,
    return_mail_id: Uuid,
    observation_id: Uuid,
    now: Timestamp,
) -> Result<ReturnCaseHandoff, WriteError> {
    if !observation_matches_inbound(transaction, observation_id, return_mail_id).await? {
        return Err(WriteError::Application(ConsignmentError::Unavailable));
    }
    let consumption = consume_return_for_mail_in_tx(transaction, return_mail_id, now)
        .await
        .map_err(|error| match error {
            ReturnCaseIntakeError::Sqlx(error) => WriteError::from(error),
            ReturnCaseIntakeError::Rejected(error) => {
                WriteError::Application(ConsignmentError::from(error))
            }
        })?;
    Ok(ReturnCaseHandoff {
        obligation_id: consumption.obligation_id,
        return_evidence_id: return_mail_id,
    })
}

/// 交还原拍卖恢复流程：只写唯一接管引用，等待旧消费者在下一事务分类与消费。
pub(crate) async fn handoff_recovery_return_in_tx(
    transaction: &mut TrackedTransaction<'_, Postgres>,
    return_mail_id: Uuid,
    recovery_id: Uuid,
    obligation_id: Uuid,
    observation_id: Uuid,
    now: Timestamp,
) -> Result<RecoveryHandoff, WriteError> {
    crate::database::recovery::scheduler::handoff_recovery_return_in_tx(
        transaction,
        return_mail_id,
        recovery_id,
        obligation_id,
        observation_id,
        now,
    )
    .await
    .map_err(|error| match error {
        RecoveryHandoffError::Sqlx(error) => WriteError::from(error),
        RecoveryHandoffError::Rejected(error) => {
            WriteError::Application(ConsignmentError::from(error))
        }
    })
}

/// 隔离解除引用的观察必须与退件入站邮件同世界、同 MID；若旧链路已建立 K 映射，认证 Bot 也必须
/// 一致。没有映射时沿用旧直达兼容，不以 Bot UID 缺失拒绝。
async fn observation_matches_inbound(
    transaction: &mut TrackedTransaction<'_, Postgres>,
    observation_id: Uuid,
    return_mail_id: Uuid,
) -> Result<bool, WriteError> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1
             FROM public.mail_envelope_observations AS observation
             JOIN public.inbound_mail AS inbound
               ON inbound.id = $2
              AND inbound.world_id = observation.world_id
              AND inbound.external_mail_id = observation.external_mid
             LEFT JOIN public.mail_original_links AS link ON link.inbound_id = inbound.id
             WHERE observation.id = $1
               AND (link.bot_uid IS NULL OR link.bot_uid = observation.bot_uid)
         )",
    )
    .bind(observation_id)
    .bind(return_mail_id)
    .fetch_one(&mut **transaction)
    .await
    .map_err(WriteError::from)
}

/// 原案件交接返回的原 owner 引用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReturnCaseHandoff {
    /// 可空义务 UUID。
    pub(crate) obligation_id: Option<Uuid>,
    /// 原退件证据 UUID。
    pub(crate) return_evidence_id: Uuid,
}

#[cfg(feature = "test-db")]
impl DepositRepository {
    /// PG 测试入口：直接调用原案件交接原语；成功返回可空义务，失败返回诊断文本。
    pub async fn test_handoff_return_case(
        &self,
        return_mail_id: Uuid,
        observation_id: Uuid,
    ) -> Result<Option<Uuid>, String> {
        use sqlx::Connection as _;

        let mut connection =
            self.store().pool().acquire().await.map_err(|error| format!("{error:?}"))?;
        let transaction = connection.begin().await.map_err(|error| format!("{error:?}"))?;
        let mut tracked = TrackedTransaction::borrowed(transaction);
        match handoff_return_case_in_tx(
            &mut tracked,
            return_mail_id,
            observation_id,
            Timestamp::now(),
        )
        .await
        {
            Ok(handoff) => {
                tracked.commit().await.map_err(|error| format!("{error:?}"))?;
                Ok(handoff.obligation_id)
            }
            Err(error) => {
                tracked.rollback().await.map_err(|error| format!("{error:?}"))?;
                Err(error.to_string())
            }
        }
    }
}
