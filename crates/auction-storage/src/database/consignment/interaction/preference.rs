//! 个人寄售 MoogleMail 互动通知偏好的 PostgreSQL 读写实现（独立 CAS 与命令幂等）。

use auction_application::consignment::{
    ConsignmentFuture, ConsignmentNotificationPreferenceError,
    ConsignmentNotificationPreferencePort, ConsignmentNotificationPreferenceRecord,
    SetConsignmentNotificationPreferenceCommand,
};
use auction_domain::UserId;
use auction_domain::consignment::ConsignmentMmNotificationPreference;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::{
    DatabaseStore, log_discarded_sql_error, observed_serialization_conflict, retry_serializable,
};

const COMMAND_KIND: &str = "set_consignment_notification_preference";

#[derive(Serialize, Deserialize)]
struct StoredPreferencePayload {
    offers: bool,
    comments: bool,
    sales: bool,
    version: i64,
}

#[derive(Debug)]
enum PrefTxError {
    Sqlx(sqlx::Error),
    Domain(ConsignmentNotificationPreferenceError),
}

impl PrefTxError {
    fn is_retryable(&self) -> bool {
        matches!(self, Self::Sqlx(error) if observed_serialization_conflict(error))
    }

    fn into_port(self) -> ConsignmentNotificationPreferenceError {
        match self {
            Self::Sqlx(_) => ConsignmentNotificationPreferenceError::Unavailable,
            Self::Domain(error) => error,
        }
    }
}

impl From<sqlx::Error> for PrefTxError {
    fn from(error: sqlx::Error) -> Self {
        Self::Sqlx(error)
    }
}

impl From<ConsignmentNotificationPreferenceError> for PrefTxError {
    fn from(error: ConsignmentNotificationPreferenceError) -> Self {
        Self::Domain(error)
    }
}

impl ConsignmentNotificationPreferencePort for DatabaseStore {
    fn get_notification_preference(
        &self,
        user_id: UserId,
    ) -> ConsignmentFuture<'_, Option<ConsignmentNotificationPreferenceRecord>> {
        Box::pin(async move {
            let row = sqlx::query(
                "SELECT consignment_mm_notify_offers,
                        consignment_mm_notify_comments,
                        consignment_mm_notify_sales,
                        consignment_mm_notify_version
                 FROM public.users WHERE id = $1",
            )
            .bind(user_id.as_uuid())
            .fetch_optional(self.pool())
            .await
            .map_err(pref_read_unavailable)?;
            let Some(row) = row else {
                return Ok(None);
            };
            let version: i64 =
                row.try_get("consignment_mm_notify_version").map_err(pref_read_unavailable)?;
            if version <= 0 {
                return Err(auction_application::consignment::ConsignmentError::Unavailable);
            }
            Ok(Some(ConsignmentNotificationPreferenceRecord {
                user_id,
                preference: ConsignmentMmNotificationPreference {
                    offers: row
                        .try_get("consignment_mm_notify_offers")
                        .map_err(pref_read_unavailable)?,
                    comments: row
                        .try_get("consignment_mm_notify_comments")
                        .map_err(pref_read_unavailable)?,
                    sales: row
                        .try_get("consignment_mm_notify_sales")
                        .map_err(pref_read_unavailable)?,
                },
                version,
            }))
        })
    }

    fn set_notification_preference(
        &self,
        command: SetConsignmentNotificationPreferenceCommand,
    ) -> ConsignmentFuture<
        '_,
        Result<ConsignmentNotificationPreferenceRecord, ConsignmentNotificationPreferenceError>,
    > {
        Box::pin(async move {
            Ok(retry_serializable(
                self.pool(),
                auction_observability::DatabaseTransactionOwner::PublicWatch,
                PrefTxError::is_retryable,
                || set_once(self, &command),
            )
            .await
            .map_err(PrefTxError::into_port))
        })
    }
}

async fn set_once(
    store: &DatabaseStore,
    command: &SetConsignmentNotificationPreferenceCommand,
) -> Result<ConsignmentNotificationPreferenceRecord, PrefTxError> {
    let mut tx = store.pool().begin_serializable().await?;
    let version: Option<i64> = sqlx::query_scalar(
        "SELECT consignment_mm_notify_version FROM public.users WHERE id = $1 FOR UPDATE",
    )
    .bind(command.user_id.as_uuid())
    .fetch_optional(&mut *tx)
    .await?;
    let current_version = version.ok_or(ConsignmentNotificationPreferenceError::Unavailable)?;

    if let Some(stored) = sqlx::query(
        "SELECT command_kind, aggregate_id, request_hash, result_code, result_payload
         FROM public.auction_commands WHERE command_id = $1",
    )
    .bind(command.command_id.as_uuid())
    .fetch_optional(&mut *tx)
    .await?
    {
        let kind: &str = stored.try_get("command_kind")?;
        let aggregate_id: Uuid = stored.try_get("aggregate_id")?;
        let hash: &[u8] = stored.try_get("request_hash")?;
        let code: &str = stored.try_get("result_code")?;
        let same = kind == COMMAND_KIND
            && aggregate_id == command.user_id.as_uuid()
            && hash.len() == 32
            && bool::from(hash.ct_eq(command.request_hash.as_bytes().as_slice()));
        if !same {
            return Err(ConsignmentNotificationPreferenceError::CommandConflict.into());
        }
        let payload: sqlx::types::Json<StoredPreferencePayload> =
            stored.try_get("result_payload")?;
        if code != "ok"
            || payload.version
                != command
                    .expected_version
                    .checked_add(1)
                    .ok_or(ConsignmentNotificationPreferenceError::Unavailable)?
        {
            return Err(ConsignmentNotificationPreferenceError::Unavailable.into());
        }
        tx.commit().await?;
        return Ok(ConsignmentNotificationPreferenceRecord {
            user_id: command.user_id,
            preference: ConsignmentMmNotificationPreference {
                offers: payload.offers,
                comments: payload.comments,
                sales: payload.sales,
            },
            version: payload.version,
        });
    }

    if current_version != command.expected_version {
        return Err(ConsignmentNotificationPreferenceError::VersionConflict.into());
    }
    let next_version = current_version
        .checked_add(1)
        .ok_or(ConsignmentNotificationPreferenceError::Unavailable)?;

    let changed = sqlx::query(
        "UPDATE public.users
         SET consignment_mm_notify_offers = $2,
             consignment_mm_notify_comments = $3,
             consignment_mm_notify_sales = $4,
             consignment_mm_notify_version = $5
         WHERE id = $1 AND consignment_mm_notify_version = $6",
    )
    .bind(command.user_id.as_uuid())
    .bind(command.preference.offers)
    .bind(command.preference.comments)
    .bind(command.preference.sales)
    .bind(next_version)
    .bind(command.expected_version)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(ConsignmentNotificationPreferenceError::VersionConflict.into());
    }

    let payload = StoredPreferencePayload {
        offers: command.preference.offers,
        comments: command.preference.comments,
        sales: command.preference.sales,
        version: next_version,
    };
    let payload_value = serde_json::to_value(&payload).map_err(|error| {
        tracing::warn!(%error, "序列化寄售通知偏好回执失败");
        ConsignmentNotificationPreferenceError::Unavailable
    })?;
    sqlx::query(
        "INSERT INTO public.auction_commands
            (command_id, command_kind, aggregate_id, request_hash, result_code, result_payload)
         VALUES ($1, $2, $3, $4, 'ok', $5)",
    )
    .bind(command.command_id.as_uuid())
    .bind(COMMAND_KIND)
    .bind(command.user_id.as_uuid())
    .bind(command.request_hash.as_bytes().as_slice())
    .bind(&payload_value)
    .execute(&mut *tx)
    .await?;

    insert_audit(
        &mut *tx,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::TransactionDefault,
            actor_type: "public_user",
            actor_id: &command.user_id.as_uuid().to_string(),
            action: "consignment.notification_preference",
            entity_type: "user",
            entity_id: &command.user_id.as_uuid().to_string(),
            result: "success",
            request_id: None,
            source: "public",
            metadata: serde_json::json!({
                "command_id": command.command_id.as_uuid(),
                "offers": command.preference.offers,
                "comments": command.preference.comments,
                "sales": command.preference.sales,
                "version": next_version,
            }),
        },
    )
    .await?;

    tx.commit().await?;
    Ok(ConsignmentNotificationPreferenceRecord {
        user_id: command.user_id,
        preference: command.preference,
        version: next_version,
    })
}

fn pref_read_unavailable(error: sqlx::Error) -> auction_application::consignment::ConsignmentError {
    log_discarded_sql_error(&error, "consignment_preference_read", "读取寄售通知偏好失败");
    auction_application::consignment::ConsignmentError::Unavailable
}
