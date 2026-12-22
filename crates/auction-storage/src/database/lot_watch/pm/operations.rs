//! CLI 安全列表与只读对账请求；复用命令账本，不接触论坛凭据。
use auction_application::core::{RequestHash, StoredCommand, TransactionPolicy, TransactionRunner};
use auction_application::lot_watch_pm::{
    LotWatchPmOperations, LotWatchPmSnapshot, RequestLotWatchPmReconcile,
};
use auction_application::public::{LotWatchError, LotWatchFuture};
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::lot_watch::pm::sql_error;
use crate::database::{DatabaseStore, TrackedTransaction as Transaction};

const KIND: &str = "request_lot_watch_pm_reconcile";

impl LotWatchPmOperations for DatabaseStore {
    fn list(
        &self,
        status: Option<String>,
        limit: i64,
        offset: i64,
    ) -> LotWatchFuture<'_, Vec<LotWatchPmSnapshot>> {
        Box::pin(async move {
            if !(1..=100).contains(&limit)
                || !(0..=10000).contains(&offset)
                || status.as_deref().is_some_and(|status| {
                    !matches!(
                        status,
                        "pending"
                            | "claimed"
                            | "sending"
                            | "succeeded"
                            | "suppressed"
                            | "manual_reconcile"
                    )
                })
            {
                return Err(LotWatchError::Invalid);
            }
            let store = self;
            let rows = sqlx::query("SELECT q.notification_id,n.lot_id,q.status,q.fencing_version,q.sender_forum_account_id,q.failure_code,q.sending_at,q.completed_at,q.reconcile_requested_at FROM public.lot_watch_pm_deliveries q JOIN public.lot_watch_notifications n ON n.id=q.notification_id WHERE ($1::text IS NULL OR q.status=$1) ORDER BY q.created_at,q.notification_id LIMIT $2 OFFSET $3")
                .bind(status).bind(limit).bind(offset).fetch_all(store.pool()).await.map_err(sql_error)?;
            rows.iter().map(snapshot).collect()
        })
    }
    fn request_reconcile(
        &self,
        command: RequestLotWatchPmReconcile,
    ) -> LotWatchFuture<'_, LotWatchPmSnapshot> {
        Box::pin(async move {
            if command.command_id.is_nil()
                || command.notification_id.is_nil()
                || command.expected_fencing_version <= 0
                || command.actor.is_empty()
                || command.actor.len() > 128
                || command.actor.trim() != command.actor
                || command.actor.chars().any(char::is_control)
            {
                return Err(LotWatchError::Invalid);
            }
            let hash = RequestHash::from_request(KIND, command.notification_id, &command)
                .map_err(|_| LotWatchError::Invalid)?;
            let store = self;
            store.for_transaction(auction_observability::DatabaseTransactionOwner::PublicWatch)
    .run(TransactionPolicy::serializable(), |transaction| {
                let command = command.clone();
                Box::pin(async move {
                    if let Some(stored) = transaction.find_command_inner(command.command_id).await? {
                        if !stored.matches_request(KIND, command.notification_id, hash) {
                            return Err(LotWatchError::Conflict);
                        }
                        let result: LotWatchPmSnapshot = serde_json::from_slice(&stored.result_payload)
                            .map_err(|_| LotWatchError::Unavailable)?;
                        if stored.result_code != "ok"
                            || result.notification_id != command.notification_id
                            || Some(result.fencing_version)
                                != command.expected_fencing_version.checked_add(1)
                            || result.status != "manual_reconcile"
                            || result.reconcile_requested_at.is_none()
                        {
                            return Err(LotWatchError::Unavailable);
                        }
                        return Ok(result);
                    }
                    // 新命令需要当前聚合行；已提交命令的重放则由上方的稳定账本结果满足。
                    let row = sqlx::query("SELECT q.notification_id,n.lot_id,q.status,q.fencing_version,q.sender_forum_account_id,q.failure_code,q.sending_at,q.completed_at,q.reconcile_requested_at FROM public.lot_watch_pm_deliveries q JOIN public.lot_watch_notifications n ON n.id=q.notification_id WHERE q.notification_id=$1 FOR UPDATE OF q")
                        .bind(command.notification_id).fetch_optional(&mut **transaction.transaction_mut()).await.map_err(sql_error)?.ok_or(LotWatchError::NotFound)?;
                    let current = snapshot(&row)?;
                    if current.fencing_version != command.expected_fencing_version || current.status != "manual_reconcile" { return Err(LotWatchError::Conflict); }
                    let next = current.fencing_version.checked_add(1).ok_or(LotWatchError::Unavailable)?;
                    let tx = transaction.transaction_mut();
                    let changed = sqlx::query("WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
                        UPDATE public.lot_watch_pm_deliveries SET fencing_version=$2,reconcile_requested_at=(SELECT at FROM sql_clock),
                        lease_token=NULL,lease_expires_at=NULL,lease_kind=NULL,worker_id=NULL,updated_at=(SELECT at FROM sql_clock)
                        WHERE notification_id=$1 AND status='manual_reconcile' AND sending_at IS NOT NULL
                        AND (lease_expires_at IS NULL OR lease_expires_at <= (SELECT at FROM sql_clock))")
                        .bind(command.notification_id).bind(next).execute(&mut **tx).await.map_err(sql_error)?.rows_affected();
                    if changed != 1 { return Err(LotWatchError::Conflict); }
                    audit_request(tx,&command,next).await?;
                    let row = sqlx::query("SELECT q.notification_id,n.lot_id,q.status,q.fencing_version,q.sender_forum_account_id,q.failure_code,q.sending_at,q.completed_at,q.reconcile_requested_at FROM public.lot_watch_pm_deliveries q JOIN public.lot_watch_notifications n ON n.id=q.notification_id WHERE q.notification_id=$1")
                        .bind(command.notification_id).fetch_one(&mut **tx).await.map_err(sql_error)?;
                    let result = snapshot(&row)?;
                    transaction.insert_command_inner(&StoredCommand { command_id:command.command_id,command_kind:KIND.to_owned(),aggregate_id:command.notification_id,request_hash:hash,result_code:"ok".to_owned(),result_payload:serde_json::to_vec(&result).map_err(|_| LotWatchError::Unavailable)? }).await.map(|_| ()).map_err(|error| match error {
                        auction_application::core::CompetitionTransactionError::CommandLedger(auction_application::core::CommandLedgerError::Conflict) => LotWatchError::Conflict,
                        error => error.into(),
                    })?;
                    Ok(result)
                })
            }).await
        })
    }
}

fn snapshot(row: &sqlx::postgres::PgRow) -> Result<LotWatchPmSnapshot, LotWatchError> {
    Ok(LotWatchPmSnapshot {
        notification_id: row.try_get("notification_id").map_err(sql_error)?,
        lot_id: row.try_get("lot_id").map_err(sql_error)?,
        status: row.try_get("status").map_err(sql_error)?,
        fencing_version: row.try_get("fencing_version").map_err(sql_error)?,
        sender_forum_account_id: row.try_get("sender_forum_account_id").map_err(sql_error)?,
        failure_code: row.try_get("failure_code").map_err(sql_error)?,
        sending_at: row.try_get("sending_at").map_err(sql_error)?,
        completed_at: row.try_get("completed_at").map_err(sql_error)?,
        reconcile_requested_at: row.try_get("reconcile_requested_at").map_err(sql_error)?,
    })
}
async fn audit_request(
    tx: &mut Transaction<'_, Postgres>,
    command: &RequestLotWatchPmReconcile,
    next: i64,
) -> Result<(), LotWatchError> {
    insert_audit(
        &mut **tx,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::TransactionDefault,
            actor_type: "admin",
            actor_id: &command.actor,
            action: "lot_watch_pm.reconcile_requested",
            entity_type: "lot_watch_notification",
            entity_id: &command.notification_id.to_string(),
            result: "success",
            request_id: None,
            source: if command.operator_identity.is_some() { "cli" } else { "system" },
            metadata: auction_application::core::cli_audit_metadata(
                command.operator_identity.as_ref(),
                serde_json::json!({"command_id":command.command_id,"fencing_version":next}),
            ),
        },
    )
    .await
    .map_err(sql_error)?;
    Ok(())
}
