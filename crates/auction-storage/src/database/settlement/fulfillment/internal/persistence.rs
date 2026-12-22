//! 独立命令账本、不可变证明、满足与直接blocked依赖同事务提交。

use auction_application::settlement::{
    FundingError, SettlementFulfillmentProof, SettlementInternalCommand,
    SettlementInternalEvidenceSnapshot,
};
use sqlx::{Postgres, Row};

use crate::database::TrackedTransaction as Transaction;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::settlement::funding::{evidence_error, storage as sql_error};

// 保留既有 v1 命令摘要。新记录冻结原地址；旧记录仅从同 UUID 的改名历史重建，
// 每个候选仍须重建完整原 payload 并逐字节命中既有摘要，绝不只比较义务 ID。
const REPLAY_QUERY: &str = r#"SELECT obligation_id,request_digest,action,
       ARRAY(SELECT recipient FROM (
         SELECT c.evidence->>'recipient' AS recipient
         UNION SELECT previous_username FROM public.user_renames WHERE user_id=$2
         UNION SELECT next_username FROM public.user_renames WHERE user_id=$2
         UNION SELECT previous_username FROM public.user_game_identity_history WHERE user_id=$2
         UNION SELECT next_username FROM public.user_game_identity_history WHERE user_id=$2
       ) names WHERE recipient IS NOT NULL) AS replay_recipients
     FROM public.settlement_internal_commands c WHERE command_id=$1"#;

pub(super) async fn replay_pool(
    pool: &crate::database::TrackedPool<Postgres>,
    command: &SettlementInternalCommand,
) -> Result<bool, FundingError> {
    let row = sqlx::query(REPLAY_QUERY)
        .bind(command.command_id)
        .bind(command.claim.recipient_user_id)
        .fetch_optional(pool)
        .await
        .map_err(sql_error)?;
    matches_replay(row.as_ref(), command)
}

pub(super) async fn replay(
    tx: &mut Transaction<'_, Postgres>,
    command: &SettlementInternalCommand,
) -> Result<bool, FundingError> {
    let row = sqlx::query(REPLAY_QUERY)
        .bind(command.command_id)
        .bind(command.claim.recipient_user_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
    matches_replay(row.as_ref(), command)
}

fn matches_replay(
    row: Option<&sqlx::postgres::PgRow>,
    command: &SettlementInternalCommand,
) -> Result<bool, FundingError> {
    let Some(row) = row else { return Ok(false) };
    let action = row.try_get::<String, _>("action").map_err(sql_error)?;
    validate_command(command, &action)?;
    if row.try_get::<uuid::Uuid, _>("obligation_id").map_err(sql_error)?
        != command.claim.obligation_id.as_uuid()
    {
        return Err(FundingError::Conflict);
    }
    let stored_digest = row.try_get::<Vec<u8>, _>("request_digest").map_err(sql_error)?;
    if stored_digest == command.request_digest {
        return Ok(true);
    }
    if action == "external_refund" && command.claim.recipient_user_id.is_some() {
        for recipient in row.try_get::<Vec<String>, _>("replay_recipients").map_err(sql_error)? {
            let mut original = command.claim.clone();
            original.recipient = recipient;
            let expected =
                SettlementInternalCommand::external_refund(original, command.recipient_version)
                    .map_err(|_| FundingError::Invalid)?;
            if expected.command_id == command.command_id && stored_digest == expected.request_digest
            {
                return Ok(true);
            }
        }
    }
    Err(FundingError::Conflict)
}

pub(super) fn validate_command(
    command: &SettlementInternalCommand,
    action: &str,
) -> Result<(), FundingError> {
    let expected = match action {
        "internal" => {
            SettlementInternalCommand::new(command.claim.clone(), command.recipient_version, false)
        }
        "collected" => {
            SettlementInternalCommand::new(command.claim.clone(), command.recipient_version, true)
        }
        "external_refund" => SettlementInternalCommand::external_refund(
            command.claim.clone(),
            command.recipient_version,
        ),
        _ => return Err(FundingError::Invalid),
    }
    .map_err(|_| FundingError::Invalid)?;
    if expected.command_id != command.command_id
        || expected.request_digest != command.request_digest
    {
        return Err(FundingError::Conflict);
    }
    Ok(())
}

pub(super) async fn satisfy(
    tx: &mut Transaction<'_, Postgres>,
    command: &SettlementInternalCommand,
    evidence: &SettlementInternalEvidenceSnapshot,
    external: Option<&SettlementFulfillmentProof>,
) -> Result<(), FundingError> {
    let kind = external.map_or("bot_internal_v1", |p| p.kind.as_str());
    let reference =
        external.map_or_else(|| command.command_id.to_string(), |p| p.reference.clone());
    let digest = external.map_or(evidence.digest, |p| p.digest);
    let observed = external.map_or(evidence.observed_from, |p| p.observed_at);
    let updated = sqlx::query(
        r#"WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
           UPDATE public.settlement_obligation_fulfillments
           SET execution_state='satisfied',
               proof_kind=$2,
               proof_reference=$3,
               proof_digest=$4,
               proof_observed_at=$5,
               claim_token=NULL,
               claimed_at=NULL,
               claim_expires_at=NULL,
               completed_at=(SELECT at FROM sql_clock),
               updated_at=(SELECT at FROM sql_clock),
               state_version=state_version+1,
               next_attempt_at=NULL,
               last_error_code=NULL
           WHERE obligation_id=$1
             AND execution_state=$6
             AND state_version=$7
             AND claim_token=$8
             AND claim_fencing=$9
             AND claim_expires_at>(SELECT at FROM sql_clock)"#,
    )
    .bind(command.claim.obligation_id.as_uuid())
    .bind(kind)
    .bind(reference)
    .bind(digest.as_slice())
    .bind(observed)
    .bind(if external.is_some() { "enqueued" } else { "pending" })
    .bind(i64::try_from(command.claim.state_version).map_err(|_| FundingError::Invalid)?)
    .bind(command.claim.claim_token)
    .bind(command.claim.claim_fencing)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    if updated.rows_affected() != 1 {
        return Err(FundingError::Conflict);
    }
    Ok(())
}

pub(super) async fn complete(
    tx: &mut Transaction<'_, Postgres>,
    command: &SettlementInternalCommand,
    evidence: &SettlementInternalEvidenceSnapshot,
    collected: bool,
    external_refund: bool,
) -> Result<(), FundingError> {
    crate::validate_mail_evidence_time(tx, evidence).await.map_err(evidence_error)?;
    let lease_valid: bool = sqlx::query_scalar("SELECT $1::timestamptz>clock_timestamp()")
        .bind(command.claim.lease_until)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    if !lease_valid {
        return Err(FundingError::Conflict);
    }
    let released = if external_refund {
        0
    } else {
        sqlx::query(
            r#"UPDATE public.settlement_obligations
               SET business_state='ready',
                   state_version=state_version+1,
                   updated_at=clock_timestamp()
               WHERE prerequisite_obligation_id=$1
                 AND business_state='blocked'"#,
        )
        .bind(command.claim.obligation_id.as_uuid())
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?
        .rows_affected()
    };
    let binding = |b: &auction_application::settlement::MailAccountEvidenceBinding| {
        serde_json::json!({
            "credential_id": b.credential_id,
            "credential_version": b.credential_version,
            "generation": b.runtime.generation,
            "uid": b.authenticated_uid,
            "player_name": b.player_name,
            "world": b.world,
            "observed_at": b.observed_at,
            "protocol": b.protocol_version,
            "digest": b.digest
        })
    };
    let evidence_record = serde_json::json!({
        "operation_id": evidence.operation_id,
        "identity": binding(&evidence.identity),
        "recipient": command.claim.recipient,
        "recipient_user_id": command.claim.recipient_user_id,
        "claim_token": command.claim.claim_token,
        "claim_fencing": command.claim.claim_fencing,
        "state_version": command.claim.state_version,
        "equipment": evidence.equipment.as_ref().map(|v| serde_json::json!({
            "binding": binding(&v.binding),
            "equipment_id": v.equipment_id,
            "external_equipment_id": v.external_equipment_id,
            "category": v.category,
            "observed_at": v.observed_at,
            "digest": v.digest
        })),
        "cash": evidence.main_cash.as_ref().map(|v| serde_json::json!({
            "binding": binding(&v.binding),
            "credits": v.credits,
            "observed_at": v.observed_at,
            "digest": v.digest
        })),
        "sent": evidence.sent_collection.as_ref().map(|v| serde_json::json!({
            "binding": binding(&v.binding),
            "external_mail_id": v.external_mail_id,
            "recipient": v.recipient,
            "subject": v.subject,
            "sent_at": v.sent_at,
            "observed_at": v.observed_at,
            "remaining_credits": v.remaining_credits,
            "cod_pending": v.cod_pending,
            "equipment": v.remaining_equipment_ids,
            "collected": v.collected,
            "digest": v.digest
        })),
        "observed_from": evidence.observed_from,
        "expires_at": evidence.expires_at,
        "digest": evidence.digest
    });
    sqlx::query(
        r#"INSERT INTO public.settlement_internal_commands
               (command_id, obligation_id, action, request_digest, uid, evidence_digest, evidence)
           VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
    )
    .bind(command.command_id)
    .bind(command.claim.obligation_id.as_uuid())
    .bind(if external_refund {
        "external_refund"
    } else if collected {
        "collected"
    } else {
        "internal"
    })
    .bind(command.request_digest.as_slice())
    .bind(&evidence.identity.authenticated_uid)
    .bind(evidence.digest.as_slice())
    .bind(evidence_record)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    insert_audit(
        &mut **tx,
        AuditRow {
            id: command.command_id,
            occurred_at: AuditTime::Clock,
            actor_type: "system",
            actor_id: "auction-fulfillment",
            action: if external_refund {
                "auction.fulfillment.refund_funded"
            } else if collected {
                "auction.fulfillment.collected_funded"
            } else {
                "auction.fulfillment.internally_satisfied"
            },
            entity_type: "settlement_obligation",
            entity_id: &command.claim.obligation_id.to_string(),
            result: "success",
            request_id: None,
            source: "worker",
            metadata: serde_json::json!({
                "command_id": command.command_id,
                "uid": evidence.identity.authenticated_uid,
                "evidence_digest": evidence.digest,
                "activated_dependent_count": released
            }),
        },
    )
    .await
    .map_err(sql_error)?;
    Ok(())
}
