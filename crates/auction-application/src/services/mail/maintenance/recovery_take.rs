//! 恢复收回 Take 结果未知后的系统证明出口：只认原 Take 会话里的领取回执，与结算退件 Take 同强度。
//!
//! 恢复动作（`settlement_recovery_action`）领取的是 Bot 收件箱里的一封系统退件。Take 的 POST
//! 结果未知时，装备可能已经进了 Bot 账号：此时重试的预检不再成立，人工声明又不是证明，恢复记录
//! 会一直停在人工核对。这里按原退件身份复核领取回执，成立时交存储在同一事务里收口投递并解除
//! 恢复动作的人工核对。
//!
//! 保护不变量 4、6：只读收件箱详情，不产生远端写入、不重排投递；回执不成立、原信仍在、邮件缺失、
//! 换账号或换凭据版本的观察都不写任何事实，投递保持人工核对（原信仍在时的出口是 Admin 对账重试）。

use super::MailboxMaintenanceService;
use super::diagnostics::record_unpersisted_error;
use super::sent::{RETURN_TAKE_RECEIPT_REASON, RecoveryStep};
use crate::errors::ApplicationError;
use crate::ports::delivery::{DeliverySendCredentialBinding, DeliveryTakeExpectation};
use crate::ports::mail::{MoogleMailboxReturnTake, MoogleMailboxUnprovenSend};

impl MailboxMaintenanceService {
    /// 调用方已核对冻结 Take 身份（世界、MID、发送围栏）并取出冻结凭据。证据缺少系统后缀事实
    /// （原收件人、原正文摘要）时没有可核对的原身份，不读远端。只有 integrations 给出的领取完成
    /// 结论才绑定证明；证明携带预期资产，由存储锁内与恢复动作冻结事实逐项比对。
    pub(super) async fn recover_recovery_take(
        &self,
        world_id: &str,
        candidate: &MoogleMailboxUnprovenSend,
        expectation: &DeliveryTakeExpectation,
        expected_credential: &DeliverySendCredentialBinding,
    ) -> Result<RecoveryStep, ApplicationError> {
        let Some(identity) = candidate.return_take.as_ref() else {
            return Ok(RecoveryStep::default());
        };
        let observed = match self
            .maintenance
            .return_take_receipt(world_id, &candidate.inbound_mail_id, identity)
            .await
        {
            Ok(value) => value,
            Err(error) => {
                record_unpersisted_error("read_recovery_take_receipt", world_id, &error);
                return Ok(RecoveryStep { failed: true, ..RecoveryStep::default() });
            }
        };
        let Some(observation) = observed.observation_credential.as_ref() else {
            return Ok(RecoveryStep::default());
        };
        // 重启可推进 generation，但不能换凭据或版本；本次 generation 仍由存储锁内复核。
        if !observation.validate()
            || observation.credential_id != expected_credential.credential_id
            || observation.credential_version != expected_credential.credential_version
        {
            return Ok(RecoveryStep::default());
        }
        match observed.outcome {
            MoogleMailboxReturnTake::Taken => {
                self.bind_take(candidate, expectation, observation, RETURN_TAKE_RECEIPT_REASON)
                    .await
            }
            MoogleMailboxReturnTake::Present { .. }
            | MoogleMailboxReturnTake::Missing
            | MoogleMailboxReturnTake::Unproven => Ok(RecoveryStep::default()),
        }
    }
}
