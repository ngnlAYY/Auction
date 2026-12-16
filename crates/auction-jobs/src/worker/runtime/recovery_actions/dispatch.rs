//! Recovery action 的状态分派与 prepared delivery 构造。

use std::sync::Arc;

use auction_application::admin::RecoveryBuyerBlacklister;
use auction_application::core::diagnostics::{
    DiagnosticContext, DiagnosticError, SafeErrorKind, diagnostic_id,
};
use auction_application::core::{Clock, RequestHash};
use auction_application::mail::{
    MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryOperation, MailDeliveryOrigin,
    MailNotificationTemplate,
};
use auction_application::recovery::{RecoveryActionClaim, RecoveryWorkStore};
use auction_application::settlement::SYSTEM_RETURN_SENDER;
use auction_domain::{CommandId, FulfillmentExecutionState, deterministic_uuid};
use auction_observability::WorkerResult;
use auction_time::TimeDelta;
use serde::Serialize;

use super::{
    activate_recovery_action, mark_manual_reconcile, observe_recovery_action,
    process_recovery_buyer_blacklist, release_recovery_action,
};
use crate::worker::diagnostics;

/// 经投递 outbox 执行的 recovery action 形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MailAction {
    /// 寄给买家的逾期提醒。
    PaymentReminder,
    /// 领取已退回 Bot 收件箱的系统退件。
    Take,
    /// 在 Sent 侧召回买家逾期未付款的原付款邮件。
    PaymentRecall,
}

impl MailAction {
    fn of(kind: &str) -> Option<Self> {
        match kind {
            "payment_reminder" => Some(Self::PaymentReminder),
            "reclaim_equipment_take" | "cancel_carrier_take" | "recover_equipment_take" => {
                Some(Self::Take)
            }
            "payment_recall" => Some(Self::PaymentRecall),
            _ => None,
        }
    }

    /// 投递层用“收件人”字段核对邮件的对方：提醒与召回核对买家；系统退件的发件人恒为
    /// `MoogleMail`，领取时写买家名会让每次领取都因发件人不符转人工。
    fn counterparty(self, claim: &RecoveryActionClaim) -> Option<String> {
        match self {
            Self::Take => Some(SYSTEM_RETURN_SENDER.to_owned()),
            Self::PaymentReminder | Self::PaymentRecall => claim.recipient.clone(),
        }
    }

    /// 只有逾期提醒是寄给买家的新邮件，买家不可收信（例如已被拉黑）时不寄。领取与召回处理的是
    /// Bot 自己的邮件：买家状态不能挡住它们，否则拉黑后其名下其他记录的装备永远收不回。
    fn blocked_by_recipient(self, claim: &RecoveryActionClaim) -> bool {
        self == Self::PaymentReminder && !claim.recipient_eligible
    }
}

pub(crate) async fn process_recovery_action<C: Clock + 'static>(
    store: Arc<dyn RecoveryWorkStore>,
    delivery: Option<Arc<dyn MailDeliveryEnqueuer>>,
    blacklister: Option<Arc<dyn RecoveryBuyerBlacklister>>,
    clock: Arc<C>,
    retry_delay: TimeDelta,
    claim: auction_application::recovery::RecoveryActionClaim,
) -> WorkerResult {
    match diagnostics::catch_item_panic(
        "recovery_dispatch",
        process_recovery_action_inner(
            Arc::clone(&store),
            delivery,
            blacklister,
            clock,
            retry_delay,
            claim.clone(),
        ),
    )
    .await
    {
        Ok(result) => result,
        Err(()) => {
            match tokio::time::timeout(
                std::time::Duration::from_secs(2),
                store.mark_action_manual_reconcile(claim, "task_panic".to_owned()),
            )
            .await
            {
                Ok(Ok(())) => {}
                _ => diagnostics::unpersisted(SafeErrorKind::TASK_PANIC),
            }
            WorkerResult::Error
        }
    }
}

#[tracing::instrument(
    skip_all,
    fields(
        action_id = %claim.action_id,
    )
)]
async fn process_recovery_action_inner<C>(
    store: Arc<dyn RecoveryWorkStore>,
    delivery: Option<Arc<dyn MailDeliveryEnqueuer>>,
    blacklister: Option<Arc<dyn RecoveryBuyerBlacklister>>,
    clock: Arc<C>,
    retry_delay: TimeDelta,
    claim: auction_application::recovery::RecoveryActionClaim,
) -> WorkerResult
where
    C: Clock + 'static,
{
    if claim.kind == "buyer_blacklist" {
        let Some(blacklister) = blacklister else {
            return release_recovery_action(
                store,
                clock,
                claim,
                retry_delay,
                "recovery_buyer_blacklist_owner_unavailable",
            )
            .await;
        };
        return process_recovery_buyer_blacklist(store, blacklister, clock, retry_delay, claim)
            .await;
    }
    let Some(mail_action) = MailAction::of(&claim.kind) else {
        return mark_manual_reconcile(
            store.as_ref(),
            claim,
            "unsupported_recovery_action",
            "recovery_dispatch",
            "persist_unsupported_action",
        )
        .await;
    };

    let Some(delivery) = delivery else {
        diagnostics::info(
            "recovery_dispatch",
            "require_delivery_owner",
            SafeErrorKind::CAPABILITY_UNAVAILABLE,
            DiagnosticContext {
                action_id: diagnostic_id(&claim.action_id),
                defer_reason: Some("recovery_delivery_unavailable"),
                ..Default::default()
            },
        );
        return release_recovery_action(
            store,
            clock,
            claim,
            retry_delay,
            "recovery_delivery_unavailable",
        )
        .await;
    };

    if claim.execution_state == FulfillmentExecutionState::Pending {
        let recipient = match mail_action.counterparty(&claim) {
            Some(recipient) => recipient,
            None => {
                return mark_manual_reconcile(
                    store.as_ref(),
                    claim,
                    "recovery_recipient_missing",
                    "recovery_dispatch",
                    "persist_missing_recipient",
                )
                .await;
            }
        };
        if mail_action.blocked_by_recipient(&claim) {
            return release_recovery_action(
                store,
                clock,
                claim,
                retry_delay,
                "recovery_recipient_ineligible",
            )
            .await;
        }
        let action_id = claim.action_id.as_uuid();
        let is_payment_reminder = mail_action == MailAction::PaymentReminder;
        let external_mail_id = if is_payment_reminder {
            claim.payment_reference.clone()
        } else {
            let Some(source_external_mail_id) = claim.source_external_mail_id.clone() else {
                return mark_manual_reconcile(
                    store.as_ref(),
                    claim,
                    "recovery_source_mail_missing",
                    "recovery_dispatch",
                    "persist_missing_source_mail",
                )
                .await;
            };
            source_external_mail_id
        };
        let legacy_command_id = CommandId::from_uuid(deterministic_uuid(
            CommandId::from_uuid(action_id),
            if is_payment_reminder {
                "recovery-payment-reminder-prepare"
            } else {
                "recovery-take-prepare"
            },
            1,
        ));
        // action 可跨多次退件复用；MID 固定本轮，领取版本/租约变化不能改变命令身份。召回每条恢复
        // 记录至多一次，同样把目标 MID 写进命令身份。
        let mut command_id = match mail_action {
            MailAction::PaymentReminder => legacy_command_id,
            MailAction::Take => CommandId::from_uuid(deterministic_uuid(
                CommandId::from_uuid(action_id),
                &format!("recovery-take-prepare:{external_mail_id}"),
                2,
            )),
            MailAction::PaymentRecall => CommandId::from_uuid(deterministic_uuid(
                CommandId::from_uuid(action_id),
                &format!("recovery-recall-prepare:{external_mail_id}"),
                1,
            )),
        };
        let request_hash = if is_payment_reminder {
            let request = RecoveryPaymentReminderRequest {
                recovery_id: claim.recovery_id.as_uuid(),
                action_id,
                recipient: &recipient,
                payment_reference: &claim.payment_reference,
            };
            RequestHash::from_request("recovery_payment_reminder", action_id, &request)
        } else {
            let request = RecoveryTakeRequest {
                recovery_id: claim.recovery_id.as_uuid(),
                action_id,
                recipient: &recipient,
                source_external_mail_id: &external_mail_id,
                expected_credits: claim.expected_credits,
                expected_cod: claim.expected_cod,
                expected_attachment_ids: &claim.expected_attachment_ids,
            };
            let command_kind = if mail_action == MailAction::PaymentRecall {
                "recovery_recall"
            } else {
                "recovery_take"
            };
            RequestHash::from_request(command_kind, action_id, &request)
        };
        let request_hash = match request_hash {
            Ok(hash) => hash,
            Err(error) => {
                diagnostics::error("recovery_dispatch", "hash_command", error.diagnostic_kind());
                return release_recovery_action(
                    store,
                    clock,
                    claim,
                    retry_delay,
                    "recovery_request_hash_failed",
                )
                .await;
            }
        };
        let mut command = recovery_delivery_command(
            &claim,
            mail_action,
            command_id,
            request_hash,
            recipient,
            external_mail_id,
        );
        if mail_action == MailAction::Take {
            // 升级前可能已 prepare 提交却未 link；先精确恢复原 ID，避免同 MID 再建一个 take。
            let mut legacy_command = command.clone();
            legacy_command.command_id = legacy_command_id;
            match delivery.find_recovery_preparation(legacy_command).await {
                Ok(Some(_)) => {
                    command_id = legacy_command_id;
                    command.command_id = legacy_command_id;
                }
                Ok(None) => {}
                Err(error) => {
                    diagnostics::warn(
                        "recovery_dispatch",
                        "read_legacy_delivery",
                        error.diagnostic_kind(),
                    );
                    return release_recovery_action(
                        store,
                        clock,
                        claim,
                        retry_delay,
                        "recovery_prepare_identity_unproven",
                    )
                    .await;
                }
            }
        }
        let delivery_id = match delivery.prepare_recovery(command).await {
            Ok(result) if !result.delivery_id.is_nil() => result.delivery_id,
            Ok(_) => {
                return release_recovery_action(
                    store,
                    clock,
                    claim,
                    retry_delay,
                    "recovery_delivery_result_invalid",
                )
                .await;
            }
            Err(error) => {
                diagnostics::warn("recovery_dispatch", "prepare_delivery", error.diagnostic_kind());
                return release_recovery_action(
                    store,
                    clock,
                    claim,
                    retry_delay,
                    "recovery_delivery_unavailable",
                )
                .await;
            }
        };
        let linked = match store
            .link_action_preparation(claim.clone(), delivery_id, command_id, request_hash)
            .await
        {
            Ok(claim) => claim,
            Err(error) => {
                diagnostics::error("recovery_dispatch", "link_delivery", error.diagnostic_kind());
                return release_recovery_action(
                    store,
                    clock,
                    claim,
                    retry_delay,
                    "recovery_delivery_link_failed",
                )
                .await;
            }
        };
        return activate_recovery_action(store, delivery, clock, retry_delay, linked).await;
    }

    if claim.execution_state == FulfillmentExecutionState::Prepared {
        if mail_action.blocked_by_recipient(&claim) {
            return release_recovery_action(
                store,
                clock,
                claim,
                retry_delay,
                "recovery_recipient_ineligible",
            )
            .await;
        }
        return activate_recovery_action(store, delivery, clock, retry_delay, claim).await;
    }

    if claim.execution_state == FulfillmentExecutionState::Enqueued {
        return observe_recovery_action(store, clock, retry_delay, claim).await;
    }

    tracing::error!(state = claim.execution_state.as_str(), "恢复动作状态不可执行");
    WorkerResult::Error
}

/// recovery action 的 prepared delivery 命令：付款提醒固定寄往 main，领取退件与召回原付款邮件沿用
/// action 的目标世界与冻结的预期资产；三者都须落在统一投递判定内。
fn recovery_delivery_command(
    claim: &RecoveryActionClaim,
    mail_action: MailAction,
    command_id: CommandId,
    request_hash: RequestHash,
    recipient: String,
    external_mail_id: String,
) -> MailDeliveryCommand {
    let is_payment_reminder = mail_action == MailAction::PaymentReminder;
    MailDeliveryCommand {
        command_id,
        request_hash,
        origin: MailDeliveryOrigin::SettlementRecoveryAction,
        origin_id: format!("recovery:{}", claim.recovery_id),
        operation: match mail_action {
            MailAction::PaymentReminder => MailDeliveryOperation::Send,
            MailAction::Take => MailDeliveryOperation::Take,
            MailAction::PaymentRecall => MailDeliveryOperation::Return,
        },
        world_id: if is_payment_reminder { "main".to_owned() } else { claim.world_id.clone() },
        external_mail_id,
        recipient,
        template: is_payment_reminder.then_some(MailNotificationTemplate::RecoveryPaymentReminder),
        result_code: is_payment_reminder.then_some("payment_overdue".to_owned()),
        user_key_user_id: None,
        credits: if is_payment_reminder { 0 } else { claim.expected_credits },
        cod: if is_payment_reminder { 0 } else { claim.expected_cod },
        attachment_ids: if is_payment_reminder {
            Vec::new()
        } else {
            claim.expected_attachment_ids.clone()
        },
        notification_body: None,
    }
}

#[derive(Debug, Serialize)]
struct RecoveryPaymentReminderRequest<'a> {
    recovery_id: uuid::Uuid,
    action_id: uuid::Uuid,
    recipient: &'a str,
    payment_reference: &'a str,
}

/// 领取退件与召回原付款邮件共用的冻结请求体；两者以不同的命令种类入摘要。
#[derive(Debug, Serialize)]
struct RecoveryTakeRequest<'a> {
    recovery_id: uuid::Uuid,
    action_id: uuid::Uuid,
    recipient: &'a str,
    source_external_mail_id: &'a str,
    expected_credits: i64,
    expected_cod: i64,
    expected_attachment_ids: &'a [String],
}

#[cfg(test)]
mod tests {
    use auction_application::core::RequestHash;
    use auction_application::mail::MailDeliveryOperation;
    use auction_application::recovery::RecoveryActionClaim;
    use auction_application::settlement::SYSTEM_RETURN_SENDER;
    use auction_domain::{CommandId, FulfillmentExecutionState, SettlementId};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{MailAction, recovery_delivery_command};

    fn claim(
        kind: &str,
        world_id: &str,
        credits: i64,
        attachments: &[&str],
    ) -> RecoveryActionClaim {
        RecoveryActionClaim {
            action_id: SettlementId::from_uuid(Uuid::new_v4()),
            recovery_id: SettlementId::from_uuid(Uuid::new_v4()),
            kind: kind.to_owned(),
            world_id: world_id.to_owned(),
            buyer_user_id: Uuid::new_v4(),
            recipient: Some("Buyer".to_owned()),
            recipient_eligible: true,
            recipient_state_version: 1,
            payment_reference: Uuid::new_v4().to_string(),
            source_external_mail_id: Some("3125357".to_owned()),
            expected_credits: credits,
            expected_cod: 0,
            expected_attachment_ids: attachments.iter().map(|value| (*value).to_owned()).collect(),
            reason: None,
            execution_state: FulfillmentExecutionState::Pending,
            delivery_id: None,
            prepare_command_id: None,
            prepare_request_hash: None,
            activate_command_id: None,
            activate_request_hash: None,
            state_version: 1,
            claim_token: Uuid::new_v4(),
            lease_until: Timestamp::now(),
            fencing_version: 1,
            retry_count: 0,
            worker_id: "fixture-worker".to_owned(),
            claimed_at: Timestamp::now(),
            created_at: Timestamp::now(),
        }
    }

    /// 付款提醒、三种领取退件与召回的命令都落在统一投递判定内：规范 recovery UUID、main 提醒与
    /// 按冻结预期携带的资产。
    #[test]
    fn recovery_delivery_commands_pass_the_unified_delivery_judgement() {
        let reminder = claim("payment_reminder", "main", 0, &[]);
        let command = recovery_delivery_command(
            &reminder,
            MailAction::PaymentReminder,
            CommandId::from_uuid(Uuid::new_v4()),
            RequestHash::new([5; 32]),
            "Buyer".to_owned(),
            reminder.payment_reference.clone(),
        );
        assert_eq!(command.shape().check(), Ok(()));
        for (kind, world_id, credits, attachments) in [
            ("reclaim_equipment_take", "main", 0, &["900000001"][..]),
            ("cancel_carrier_take", "main", 1, &[]),
            ("recover_equipment_take", "isekai", 0, &["900000002"]),
        ] {
            let take = claim(kind, world_id, credits, attachments);
            assert_eq!(MailAction::of(kind), Some(MailAction::Take));
            let command = recovery_delivery_command(
                &take,
                MailAction::Take,
                CommandId::from_uuid(Uuid::new_v4()),
                RequestHash::new([6; 32]),
                SYSTEM_RETURN_SENDER.to_owned(),
                "3125357".to_owned(),
            );
            assert_eq!(command.shape().check(), Ok(()), "{kind}");
            assert_eq!(command.operation, MailDeliveryOperation::Take);
        }
        // 召回是对 Sent 侧原付款邮件的 Return，带冻结的装备与 COD 预期。
        let mut recall = claim("payment_recall", "main", 0, &["900000001"]);
        recall.expected_cod = 222_973;
        assert_eq!(MailAction::of("payment_recall"), Some(MailAction::PaymentRecall));
        let command = recovery_delivery_command(
            &recall,
            MailAction::PaymentRecall,
            CommandId::from_uuid(Uuid::new_v4()),
            RequestHash::new([7; 32]),
            "Buyer".to_owned(),
            "3136526".to_owned(),
        );
        assert_eq!(command.shape().check(), Ok(()));
        assert_eq!(command.operation, MailDeliveryOperation::Return);
        assert_eq!((command.cod, command.attachment_ids.len()), (222_973, 1));
        assert_eq!(MailAction::of("unknown_action"), None);
    }

    /// 领取核对的对方是系统退件发件人而不是买家；买家被拉黑只挡住寄给他的提醒，不挡住收回与
    /// 召回 Bot 自己的邮件。
    #[test]
    fn buyer_state_only_gates_mail_addressed_to_the_buyer() {
        let mut blacklisted = claim("reclaim_equipment_take", "main", 0, &["900000001"]);
        blacklisted.recipient_eligible = false;
        assert_eq!(
            MailAction::Take.counterparty(&blacklisted).as_deref(),
            Some(SYSTEM_RETURN_SENDER)
        );
        assert_eq!(MailAction::PaymentRecall.counterparty(&blacklisted).as_deref(), Some("Buyer"));
        assert!(MailAction::PaymentReminder.blocked_by_recipient(&blacklisted));
        assert!(!MailAction::Take.blocked_by_recipient(&blacklisted));
        assert!(!MailAction::PaymentRecall.blocked_by_recipient(&blacklisted));
        // 买家记录缺失时领取仍有明确的对方，提醒与召回没有。
        blacklisted.recipient = None;
        assert!(MailAction::Take.counterparty(&blacklisted).is_some());
        assert!(MailAction::PaymentRecall.counterparty(&blacklisted).is_none());
    }
}
