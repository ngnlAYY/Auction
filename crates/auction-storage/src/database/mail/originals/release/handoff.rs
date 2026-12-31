//! 隔离解除后的原 owner 交接：退件案件与恢复流程都在同一顶层事务内交给旧消费者。

use auction_application::consignment::DepositBusinessRejection;
use auction_domain::{EnvelopeObservationId, InboundMailId};
use auction_time::Timestamp;
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::outcome::conflict;
#[cfg(feature = "test-db")]
use crate::database::consignment::deposit::repository::DepositRepository;
use crate::database::recovery::scheduler::RecoveryHandoffError;
use crate::database::settlement::fulfillment::{
    ReturnCaseIntakeError, consume_return_for_mail_in_tx,
};

/// 交还原拍卖退件案件：复用旧消费者的事务内写入链，返回可空义务与原证据引用。
pub(crate) async fn handoff_return_case_in_tx(
    transaction: &mut TrackedTransaction<'_, Postgres>,
    return_mail_id: InboundMailId,
    observation_id: EnvelopeObservationId,
    now: Timestamp,
) -> Result<ReturnCaseHandoff, WriteError> {
    if !observation_matches_inbound(transaction, observation_id, return_mail_id).await? {
        // 证据不符是确定结论，不能报成暂时不可用。
        return Err(conflict(DepositBusinessRejection::EvidenceUnproven));
    }
    let consumption =
        consume_return_for_mail_in_tx(transaction, return_mail_id.as_uuid(), now).await?;
    Ok(ReturnCaseHandoff {
        obligation_id: consumption.obligation_id,
        return_evidence_id: return_mail_id.as_uuid(),
    })
}

/// 旧消费者的拒绝按寄售应用错误返回；SQL 错误沿用 [`WriteError`] 的冲突分类。
impl From<ReturnCaseIntakeError> for WriteError {
    fn from(error: ReturnCaseIntakeError) -> Self {
        match error {
            ReturnCaseIntakeError::Sqlx(error) => Self::from(error),
            ReturnCaseIntakeError::Rejected(error) => Self::Application(error.into()),
        }
    }
}

/// 恢复接管的拒绝按寄售应用错误返回；SQL 错误沿用 [`WriteError`] 的冲突分类。
impl From<RecoveryHandoffError> for WriteError {
    fn from(error: RecoveryHandoffError) -> Self {
        match error {
            RecoveryHandoffError::Sqlx(error) => Self::from(error),
            RecoveryHandoffError::Rejected(error) => Self::Application(error.into()),
        }
    }
}

/// 隔离解除引用的观察必须与退件入站邮件同世界、同 MID；若旧链路已建立 K 映射，认证 Bot 也必须
/// 一致。没有映射时沿用旧直达兼容，不以 Bot UID 缺失拒绝。
async fn observation_matches_inbound(
    transaction: &mut TrackedTransaction<'_, Postgres>,
    observation_id: EnvelopeObservationId,
    return_mail_id: InboundMailId,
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
    .bind(observation_id.as_uuid())
    .bind(return_mail_id.as_uuid())
    .fetch_one(&mut **transaction)
    .await
    .map_err(WriteError::from)
}

/// 原案件交接返回的原 owner 引用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReturnCaseHandoff {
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
            InboundMailId::from_uuid(return_mail_id),
            EnvelopeObservationId::from_uuid(observation_id),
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
