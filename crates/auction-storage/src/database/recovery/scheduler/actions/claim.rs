//! Recovery action 的领取与 fencing。

use auction_application::recovery::RecoveryActionClaim;
use auction_domain::valid_text as valid_recovery_text;
use auction_domain::{CommandId, FulfillmentExecutionState, World};
use auction_time::Timestamp;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::RowField;
use crate::database::fenced_transaction::FencedTxError;
use crate::database::recovery::scheduler::actions::run_serializable_action_transaction;
use crate::database::recovery::scheduler::mapping::map_storage_error;
use crate::database::recovery::scheduler::mapping::request_hash_from_optional;
use crate::database::recovery::scheduler::mapping::valid_external_reference;
use crate::database::recovery::scheduler::reminder_closure::reminder_delivery_open;
use crate::database::recovery::scheduler::repository_error;

pub(crate) async fn claim_action_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    worker_id: &str,
    now: Timestamp,
    lease_until: Timestamp,
) -> Result<Option<RecoveryActionClaim>, auction_application::core::RepositoryError> {
    let lease_microseconds = (lease_until - now)
        .num_microseconds()
        .filter(|value| *value > 0)
        .ok_or_else(|| repository_error("recovery action 租约时长无效"))?;
    let claim_token = Uuid::new_v4();
    let worker_id = worker_id.to_owned();
    run_serializable_action_transaction(pool, move |transaction| {
        let worker_id = worker_id.clone();
        Box::pin(claim_action_in_transaction(
            transaction,
            worker_id,
            lease_microseconds,
            claim_token,
        ))
    })
    .await
}

async fn claim_action_in_transaction(
    transaction: &mut crate::database::TrackedTransaction<'static, Postgres>,
    worker_id: String,
    lease_microseconds: i64,
    claim_token: Uuid,
) -> Result<Option<RecoveryActionClaim>, FencedTxError> {
    let Some(row) = sqlx::query(concat!(
        r#"WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
                  SELECT action.id,
                  action.recovery_id,
                  action.kind,
                  action.execution_state,
                  action.delivery_id,
                  action.prepare_command_id,
                  action.prepare_request_digest,
                  action.activate_command_id,
                  action.activate_request_digest,
                  action.state_version,
                  action.claim_fencing,
                  action.retry_count,
                  action.source_mail_id,
                  action.expected_credits,
                  action.expected_cod,
                  action.expected_attachment_ids,
                  action.reason,
                  action.created_at,
                  recovery.world_id,
                  recovery.winner_user_id AS buyer_user_id,
                  recovery.payment_obligation_id,
                  -- 召回的目标是原付款邮件的 Sent MID：投递准备后以其冻结载荷为准，之前取付款投递
                  -- 的发送回执。
                  COALESCE(
                      source_mail.external_mail_id,
                      CASE WHEN action.kind = 'payment_recall' THEN COALESCE(
                          recall_d.payload ->> 'external_mail_id',
                          substring(payment_d.external_reference
                                    from '^mooglemail:main:send:([0-9]{1,20})$')
                      ) END
                  ) AS source_external_mail_id,
                  -- 召回核对的是原付款邮件寄出时冻结的收件人，买家之后改名不影响；其余动作取当前
                  -- 用户名。
                  CASE WHEN action.kind = 'payment_recall'
                       THEN COALESCE(recall_d.recipient, payment_d.recipient)
                       ELSE recipient.username
                  END AS recipient_player_name,
                  COALESCE(recipient.status = 'active', false) AS recipient_eligible,
                  COALESCE(recipient.state_version, 0) AS recipient_state_version
           FROM public.settlement_recovery_actions AS action
           INNER JOIN public.settlement_recoveries AS recovery
               ON recovery.id = action.recovery_id
           LEFT JOIN public.inbound_mail AS source_mail
               ON source_mail.id = action.source_mail_id
           LEFT JOIN public.users AS recipient
               ON recipient.id = recovery.winner_user_id
           LEFT JOIN public.deliveries AS recall_d
               ON recall_d.id = action.delivery_id
              AND action.kind = 'payment_recall'
           LEFT JOIN public.settlement_obligation_fulfillments AS payment_f
               ON payment_f.obligation_id = recovery.payment_obligation_id
              AND action.kind = 'payment_recall'
           LEFT JOIN public.deliveries AS payment_d
               ON payment_d.id = payment_f.delivery_id
           WHERE action.kind IN (
                     'payment_reminder',
                     'reclaim_equipment_take',
                     'cancel_carrier_take',
                     'recover_equipment_take',
                     'buyer_blacklist',
                     'payment_recall'
                 )
             AND action.execution_state IN ('pending', 'prepared', 'enqueued')
             AND recovery.stage <> 'completed'
             AND recovery.blocking_code IS NULL
             AND (
                 action.kind <> 'buyer_blacklist'
                 OR EXISTS (
                     SELECT 1
                     FROM public.settlement_recovery_actions AS prerequisite
                     WHERE prerequisite.recovery_id = action.recovery_id
                       AND prerequisite.ordinal = 1
                       AND prerequisite.kind IN ('reclaim_equipment_take', 'cancel_carrier_take')
                       AND prerequisite.execution_state = 'satisfied'
                 )
             )
             -- 召回只在仍逾期且没有退件时发起；已排队的投递任何未完成阶段都要观察结果。目标 MID
             -- 无法确定的召回不领取而不是报错，避免占住 LIMIT 1 队头（不变量 6）。
             AND (
                 action.kind <> 'payment_recall'
                 OR (
                     (action.execution_state = 'enqueued'
                      OR (recovery.stage = 'payment_overdue' AND recovery.return_mail_id IS NULL))
                     AND COALESCE(
                             recall_d.payload ->> 'external_mail_id',
                             substring(payment_d.external_reference
                                       from '^mooglemail:main:send:([0-9]{1,20})$')
                         ) IS NOT NULL
                 )
             )
             -- 付款提醒只在逾期阶段派发：退件收回或重寄后尚未派发的提醒冻结在原状态，再次逾期时由
             -- 同一动作、同一命令身份寄出。已有投递的提醒任何未完成阶段都沿原路径走完（不变量 4）：
             -- 已排队的要观察结果；已关联投递的 prepared，以及投递已准备而动作尚未回写的 pending，
             -- 冻结它们会把那条投递永久留在 prepared 或让在途的投递无人观察。冻结的提醒若还带着
             -- 过期未释放的领取而付款已成立，由到期推进的空闲轮次收口，不靠重新领取。
             AND (
                 action.kind <> 'payment_reminder'
                 OR action.execution_state <> 'pending'
                 OR recovery.stage = 'payment_overdue'
                 OR "#,
        reminder_delivery_open!("action"),
        r#"
             )
             AND (action.claim_token IS NULL OR action.claim_expires_at <= (SELECT at FROM sql_clock))
             AND (action.next_attempt_at IS NULL OR action.next_attempt_at <= (SELECT at FROM sql_clock))
           ORDER BY COALESCE(action.next_attempt_at, action.created_at),
                    action.recovery_id,
                    action.ordinal,
                    action.id
           LIMIT 1
           FOR UPDATE OF action SKIP LOCKED"#,
    ))
    .fetch_optional(&mut **transaction)
    .await
    .map_err(FencedTxError::from)?
    else {
        return Ok(None);
    };

    let action_id: Uuid = row.try_get("id").map_err(map_storage_error)?;
    let recovery_id: Uuid = row.try_get("recovery_id").map_err(map_storage_error)?;
    let kind: String = row.try_get("kind").map_err(map_storage_error)?;
    let execution_state = row
        .try_named("execution_state", FulfillmentExecutionState::from_name)
        .map_err(map_storage_error)?;
    let delivery_id: Option<Uuid> = row.try_get("delivery_id").map_err(map_storage_error)?;
    let prepare_command_id: Option<Uuid> =
        row.try_get("prepare_command_id").map_err(map_storage_error)?;
    let prepare_request_digest: Option<Vec<u8>> =
        row.try_get("prepare_request_digest").map_err(map_storage_error)?;
    let activate_command_id: Option<Uuid> =
        row.try_get("activate_command_id").map_err(map_storage_error)?;
    let activate_request_digest: Option<Vec<u8>> =
        row.try_get("activate_request_digest").map_err(map_storage_error)?;
    let state_version: i64 = row.try_get("state_version").map_err(map_storage_error)?;
    let recovery_world_id: String = row.try_get("world_id").map_err(map_storage_error)?;
    let buyer_user_id: Uuid = row.try_get("buyer_user_id").map_err(map_storage_error)?;
    let payment_obligation_id: Uuid =
        row.try_get("payment_obligation_id").map_err(map_storage_error)?;
    let source_mail_id: Option<Uuid> = row.try_get("source_mail_id").map_err(map_storage_error)?;
    let source_external_mail_id: Option<String> =
        row.try_get("source_external_mail_id").map_err(map_storage_error)?;
    let expected_credits: i64 = row.try_get("expected_credits").map_err(map_storage_error)?;
    let expected_cod: i64 = row.try_get("expected_cod").map_err(map_storage_error)?;
    let expected_attachment_ids: Vec<String> =
        row.try_get("expected_attachment_ids").map_err(map_storage_error)?;
    let reason: Option<String> = row.try_get("reason").map_err(map_storage_error)?;
    let created_at: Timestamp = row.try_get("created_at").map_err(map_storage_error)?;
    if action_id.is_nil()
        || recovery_id.is_nil()
        || buyer_user_id.is_nil()
        || !matches!(
            kind.as_str(),
            "payment_reminder"
                | "reclaim_equipment_take"
                | "cancel_carrier_take"
                | "recover_equipment_take"
                | "buyer_blacklist"
                | "payment_recall"
        )
        || !claimable_execution_shape(
            execution_state,
            delivery_id,
            prepare_command_id,
            prepare_request_digest.as_deref(),
            activate_command_id,
            activate_request_digest.as_deref(),
        )
        || !World::is_code(&recovery_world_id)
        || expected_credits < 0
        || expected_cod < 0
        || expected_attachment_ids.len() > 1000
        || expected_attachment_ids.iter().any(|value| !valid_recovery_text(value, 128))
        || expected_attachment_ids.windows(2).any(|values| values[0] >= values[1])
        || (kind == "payment_reminder"
            && (source_mail_id.is_some()
                || source_external_mail_id.is_some()
                || expected_credits != 0
                || expected_cod != 0
                || !expected_attachment_ids.is_empty()))
        || (matches!(
            kind.as_str(),
            "reclaim_equipment_take" | "cancel_carrier_take" | "recover_equipment_take"
        ) && (source_mail_id.is_none()
            || source_external_mail_id
                .as_deref()
                .is_none_or(|value| !valid_external_reference(value))))
        || (kind == "payment_recall"
            && (source_mail_id.is_some()
                || source_external_mail_id
                    .as_deref()
                    .is_none_or(|value| !valid_external_reference(value))))
        || (kind == "buyer_blacklist"
            && (source_mail_id.is_some()
                || source_external_mail_id.is_some()
                || expected_credits != 0
                || expected_cod != 0
                || !expected_attachment_ids.is_empty()))
        || (reason
            .as_deref()
            .is_some_and(|value| kind != "buyer_blacklist" || !valid_recovery_text(value, 256)))
    {
        return Err(repository_error("recovery action 持久化事实无效").into());
    }
    let world_id = match kind.as_str() {
        // 付款邮件（含 isekai 的载体 COD）一律由 main 账号寄出，提醒与召回都在 main 执行。
        "payment_reminder" | "payment_recall" => "main".to_owned(),
        "cancel_carrier_take" => {
            if recovery_world_id != "isekai" {
                return Err(repository_error("recovery carrier action 世界不匹配").into());
            }
            "main".to_owned()
        }
        "reclaim_equipment_take" => {
            if recovery_world_id != "main" {
                return Err(repository_error("recovery reclaim action 世界不匹配").into());
            }
            "main".to_owned()
        }
        "recover_equipment_take" => {
            if recovery_world_id != "isekai" {
                return Err(repository_error("recovery equipment action 世界不匹配").into());
            }
            "isekai".to_owned()
        }
        "buyer_blacklist" => recovery_world_id.clone(),
        _ => return Err(repository_error("recovery action 世界无法确定").into()),
    };

    let previous_fencing: i64 = row.try_get("claim_fencing").map_err(map_storage_error)?;
    let fencing_version = previous_fencing
        .checked_add(1)
        .ok_or_else(|| repository_error("recovery action fencing 版本溢出"))?;
    if fencing_version <= 0 {
        return Err(repository_error("recovery action fencing 版本无效").into());
    }
    let previous_retry_count: i32 = row.try_get("retry_count").map_err(map_storage_error)?;
    let retry_count = u32::try_from(previous_retry_count)
        .map_err(|_| repository_error("recovery action 重试次数无效"))?;
    let claimed_state_version = state_version
        .checked_add(1)
        .ok_or_else(|| repository_error("recovery action 状态版本溢出"))?;
    let updated = sqlx::query(
        r#"WITH claim_clock AS MATERIALIZED (
               SELECT clock_timestamp() AS claimed_at
           )
           UPDATE public.settlement_recovery_actions AS action
           SET claim_token = $1,
               claimed_at = claim_clock.claimed_at,
               claim_expires_at = claim_clock.claimed_at
                   + $2::bigint * interval '1 microsecond',
               claim_fencing = $3,
               state_version = action.state_version + 1,
               next_attempt_at = NULL,
               updated_at = claim_clock.claimed_at
           FROM claim_clock
           WHERE action.id = $4
             AND action.execution_state = $5
             AND action.state_version = $6
             AND action.claim_fencing = $7
             AND (action.claim_token IS NULL OR action.claim_expires_at <= claim_clock.claimed_at)
             AND (action.next_attempt_at IS NULL OR action.next_attempt_at <= claim_clock.claimed_at)
           RETURNING action.state_version, action.claimed_at, action.claim_expires_at"#,
    )
    .bind(claim_token)
    .bind(lease_microseconds)
    .bind(fencing_version)
    .bind(action_id)
    .bind(execution_state.as_str())
    .bind(state_version)
    .bind(previous_fencing)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(FencedTxError::from)?
    .ok_or_else(|| repository_error("recovery action 领取 fence 已失效"))?;
    let stored_state_version: i64 = updated.try_get("state_version").map_err(map_storage_error)?;
    let claimed_at: Timestamp = updated.try_get("claimed_at").map_err(map_storage_error)?;
    let stored_lease_until: Timestamp =
        updated.try_get("claim_expires_at").map_err(map_storage_error)?;
    if stored_state_version != claimed_state_version
        || claimed_at < created_at
        || stored_lease_until <= claimed_at
    {
        return Err(repository_error("recovery action 领取结果无效").into());
    }
    let recipient: Option<String> =
        row.try_get("recipient_player_name").map_err(map_storage_error)?;
    let recipient_eligible: bool = row.try_get("recipient_eligible").map_err(map_storage_error)?;
    let recipient_state_version: i64 =
        row.try_get("recipient_state_version").map_err(map_storage_error)?;
    if (recipient.is_some() && recipient_state_version <= 0) || recipient_state_version < 0 {
        return Err(repository_error("recovery 收件人 Users 状态版本无效").into());
    }
    Ok(Some(RecoveryActionClaim {
        action_id: auction_domain::SettlementId::from_uuid(action_id),
        recovery_id: auction_domain::SettlementId::from_uuid(recovery_id),
        kind,
        world_id,
        buyer_user_id,
        recipient,
        recipient_eligible,
        recipient_state_version,
        payment_reference: payment_obligation_id.to_string(),
        source_external_mail_id,
        expected_credits,
        expected_cod,
        expected_attachment_ids,
        reason,
        execution_state,
        delivery_id,
        prepare_command_id: prepare_command_id.map(CommandId::from_uuid),
        prepare_request_hash: request_hash_from_optional(prepare_request_digest)?,
        activate_command_id: activate_command_id.map(CommandId::from_uuid),
        activate_request_hash: request_hash_from_optional(activate_request_digest)?,
        claim_token,
        state_version: claimed_state_version,
        lease_until: stored_lease_until,
        fencing_version,
        retry_count,
        worker_id,
        claimed_at,
        created_at,
    }))
}

/// 可领取动作的执行状态与投递、准备 / 激活命令字段的组合是否自洽。
///
/// 按变体穷尽匹配：新增执行状态时必须在这里决定它能否被领取（不变量 6）。
fn claimable_execution_shape(
    execution_state: FulfillmentExecutionState,
    delivery_id: Option<Uuid>,
    prepare_command_id: Option<Uuid>,
    prepare_request_digest: Option<&[u8]>,
    activate_command_id: Option<Uuid>,
    activate_request_digest: Option<&[u8]>,
) -> bool {
    let present = |id: Option<Uuid>| id.is_some_and(|value| !value.is_nil());
    let digest = |value: Option<&[u8]>| value.is_some_and(|value| value.len() == 32);
    match execution_state {
        FulfillmentExecutionState::Pending => {
            delivery_id.is_none()
                && prepare_command_id.is_none()
                && prepare_request_digest.is_none()
                && activate_command_id.is_none()
                && activate_request_digest.is_none()
        }
        FulfillmentExecutionState::Prepared => {
            present(delivery_id)
                && present(prepare_command_id)
                && digest(prepare_request_digest)
                && activate_command_id.is_none()
                && activate_request_digest.is_none()
        }
        FulfillmentExecutionState::Enqueued => {
            present(delivery_id)
                && present(prepare_command_id)
                && digest(prepare_request_digest)
                && present(activate_command_id)
                && digest(activate_request_digest)
        }
        // 终态动作不会被领取。
        FulfillmentExecutionState::Satisfied
        | FulfillmentExecutionState::Failed
        | FulfillmentExecutionState::ManualReconcile => false,
    }
}
