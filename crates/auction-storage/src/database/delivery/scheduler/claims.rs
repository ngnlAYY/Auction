//! delivery outbox due claim 与 claim payload 映射。

use auction_application::delivery::{DeliveryClaimExclusions, DeliveryWorkClaim};
use auction_time::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::mapping::{map_storage_error, request_hash};
use crate::database::delivery::audit::{
    CLAIM, DeliveryAudit, append as append_delivery_audit, worker_state_metadata,
};
use crate::database::repository_error;

/// 每一轮领取前执行一次过期回收与退役扫描；清理失败阻断本轮领取。
pub(super) async fn begin_claim_cycle_postgres(
    store: &crate::database::DatabaseStore,
    now: Timestamp,
    sending_grace: std::time::Duration,
) -> Result<(), auction_application::core::RepositoryError> {
    store
        .pool()
        .observe_transaction(
            auction_observability::DatabaseTransactionOwner::DeliveryClaim,
            async {
                let pool = store.pool();
                let sending_grace_micros = i64::try_from(sending_grace.as_micros())
                    .map_err(|_| repository_error("delivery sending grace 超出数据库范围"))?;
                // 过期结果单独短事务：资金 scope/account 必须在 delivery 前，不能批量先锁 delivery。
                super::expired::reconcile(
                    pool,
                    now,
                    sending_grace_micros,
                    store.notification_metrics(),
                )
                .await?;
                let mut transaction = pool.begin().await.map_err(map_storage_error)?;
                super::quarantine::quarantine_mail_dispositions(&mut transaction, now).await?;
                super::watch::retire_expired(&mut transaction, now, store.notification_metrics())
                    .await?;
                super::watch::retire_renamed(&mut transaction, now, store.notification_metrics())
                    .await?;
                super::watch::retire_receipts(&mut transaction, now, store.notification_metrics())
                    .await?;
                super::watch::retire_player_notifications(
                    &mut transaction,
                    now,
                    store.notification_metrics(),
                )
                .await?;
                super::watch::retire_voided_reminders(
                    &mut transaction,
                    now,
                    store.notification_metrics(),
                )
                .await?;
                transaction.commit().await.map_err(map_storage_error)
            },
        )
        .await
}

pub(super) async fn claim_postgres(
    store: &crate::database::DatabaseStore,
    worker_id: &str,
    now: Timestamp,
    lease_until: Timestamp,
    exclusions: &DeliveryClaimExclusions,
    limit: u16,
) -> Result<Vec<DeliveryWorkClaim>, auction_application::core::RepositoryError> {
    store.pool().observe_transaction(
        auction_observability::DatabaseTransactionOwner::DeliveryClaim,
        async {
    let Some(lease_micros) =
        lease_until.signed_duration_since(now).num_microseconds().filter(|value| *value > 0)
    else {
        return Err(repository_error("delivery claim 租约时间无效"));
    };
    let pool = store.pool();
    let intervals = serde_json::to_value(store.delivery_send_intervals())
        .map_err(|_| repository_error("delivery 发送间隔无法序列化"))?;
    let mut transaction = pool.begin().await.map_err(map_storage_error)?;
    let excluded_worlds =
        exclusions.recipients.iter().map(|excluded| excluded.world.as_str()).collect::<Vec<_>>();
    let excluded_names = exclusions
        .recipients
        .iter()
        .map(|excluded| excluded.recipient.as_str())
        .collect::<Vec<_>>();
    // 关闭类对应的来源/模板模式；与 runtime `operations.mail.send_classes` 同一闭集。
    let (suppressed_origins, suppressed_templates) =
        exclusions.suppressed_classes.suppressed_delivery_patterns();
    // 通用领取不碰寄售处置投递：其 Take/Return 只由寄售专用链在一次性起写许可下执行，
    // 结果未知只转人工核对（不变量 4）。
    let rows = sqlx::query(concat!(
        r#"WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
           SELECT id, command_id, request_digest, origin_kind, origin_id,
                  recipient, payload, fencing_version, attempt_count, created_at
           FROM public.deliveries AS deliveries
           WHERE (
                   (
                       status = 'pending'
                       AND (
                           origin_kind <> 'operations_alert'
                           OR EXISTS (
                               SELECT 1
                               FROM public.operations_alert_batches AS alert_batch
                               WHERE alert_batch.delivery_id = deliveries.id
                                 AND alert_batch.status = 'enqueued'
                           )
                       )
                   )
                   OR (
                       status = 'claimed'
                       AND lease_expires_at <= (SELECT at FROM sql_clock)
                       AND (
                           origin_kind <> 'operations_alert'
                           OR EXISTS (
                               SELECT 1
                               FROM public.operations_alert_batches AS alert_batch
                               WHERE alert_batch.delivery_id = deliveries.id
                                 AND alert_batch.status = 'enqueued'
                           )
                       )
                   )
                 )
             AND "#,
        delivery_completion_gate!("(SELECT at FROM sql_clock)"),
        " AND ",
        delivery_generic_origin_guard!(),
        " AND ",
        delivery_not_consignment_round_guard!(),
        r#"
             AND NOT EXISTS (
                 SELECT 1
                 FROM unnest($2::text[], $3::text[]) AS excluded(world, recipient)
                 WHERE lower(deliveries.payload_world) = excluded.world
                   AND lower(deliveries.recipient) = excluded.recipient
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM unnest($4::text[]) AS excluded(world)
                 WHERE lower(deliveries.payload_world) = excluded.world
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM unnest($5::text[]) AS excluded(world)
                 WHERE deliveries.payload_operation = 'send'
                   AND lower(deliveries.payload_world) = excluded.world
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM unnest($9::text[]) AS excluded(world)
                 WHERE deliveries.origin_kind = 'settlement_return_action'
                   AND lower(deliveries.payload_world) = excluded.world
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM unnest($7::text[], $8::text[]) AS suppressed(origin_kind, template)
                 WHERE suppressed.origin_kind = deliveries.origin_kind
                   AND deliveries.payload_operation = 'send'
                   AND (
                       suppressed.template = '*'
                       OR suppressed.template = deliveries.payload ->> 'template'
                   )
             )
             AND NOT EXISTS (
                 SELECT 1 FROM public.delivery_send_cadence AS cadence
                 WHERE cadence.category = public.delivery_send_category(deliveries.origin_kind, deliveries.payload)
                   AND cadence.last_started_at + (($6 ->> (cadence.category || '_seconds'))::bigint * interval '1 second') > (SELECT at FROM sql_clock)
             )
           ORDER BY CASE public.delivery_send_category(deliveries.origin_kind, deliveries.payload)
                      WHEN 'operations' THEN 0
                      WHEN 'account' THEN 1
                      WHEN 'outbid' THEN 2
                      ELSE 3
                    END,
                    CASE public.delivery_send_category(deliveries.origin_kind, deliveries.payload)
                      WHEN 'outbid' THEN (
                        SELECT notification_lot.effective_end_at
                        FROM public.lot_watch_notifications AS notification
                        JOIN public.lots AS notification_lot
                          ON notification_lot.id = notification.lot_id
                        WHERE notification.delivery_id = deliveries.id
                      )
                    END ASC NULLS LAST,
                    deliveries.created_at, deliveries.id
           LIMIT $1
           FOR UPDATE SKIP LOCKED"#
    ))
    .bind(i64::from(limit))
    .bind(excluded_worlds)
    .bind(excluded_names)
    .bind(&exclusions.unavailable_worlds)
    .bind(&exclusions.unavailable_send_worlds)
    .bind(intervals)
    .bind(suppressed_origins)
    .bind(suppressed_templates)
    // 不能冻结持久凭据身份的世界：结算退件 Take 留在待执行（见 `DeliveryClaimExclusions`）。
    .bind(&exclusions.unidentified_take_worlds)
    .fetch_all(&mut *transaction)
    .await
    .map_err(map_storage_error)?;

    let mut claims = Vec::with_capacity(rows.len());
    for row in rows {
        let delivery_id: Uuid = row.try_get("id").map_err(map_storage_error)?;
        let lease_token = Uuid::new_v4();
        let old_fencing: i64 = row.try_get("fencing_version").map_err(map_storage_error)?;
        let fencing_version = old_fencing
            .checked_add(1)
            .ok_or_else(|| repository_error("delivery fencing 版本溢出"))?;
        let old_attempt_count: i32 = row.try_get("attempt_count").map_err(map_storage_error)?;
        let attempt_count = old_attempt_count
            .checked_add(1)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| repository_error("delivery 尝试次数溢出"))?;
        let attempt_count_db = i32::try_from(attempt_count)
            .map_err(|_| repository_error("delivery 尝试次数超出数据库范围"))?;
        // 自动领取只清理上次结果证明；维护重排次数属于跨尝试预算，不能随领取归零。
        let (claimed_at, actual_lease_until): (Timestamp, Timestamp) = sqlx::query_as(concat!(
            r#"WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
               UPDATE public.deliveries AS deliveries
               SET status = 'claimed',
                   lease_token = $2,
                   lease_expires_at = (SELECT at FROM sql_clock) + ($3::bigint * interval '1 microsecond'),
                   fencing_version = $4,
                   attempt_count = $5,
                   claimed_at = (SELECT at FROM sql_clock),
                   sending_at = NULL,
                   completed_at = NULL,
                   external_reference = NULL,
                   failure_code = NULL,
                   result_metadata = CASE WHEN result_metadata ? 'sweep_retries'
                       THEN jsonb_build_object('sweep_retries', result_metadata -> 'sweep_retries')
                       ELSE '{}'::jsonb END,
                   updated_at = (SELECT at FROM sql_clock)
               WHERE id = $1
                 AND (
                       (
                           status = 'pending'
                           AND (
                               origin_kind <> 'operations_alert'
                               OR EXISTS (
                                   SELECT 1
                                   FROM public.operations_alert_batches AS alert_batch
                                   WHERE alert_batch.delivery_id = deliveries.id
                                     AND alert_batch.status = 'enqueued'
                               )
                           )
                       )
                       OR (
                           status = 'claimed'
                           AND lease_expires_at <= (SELECT at FROM sql_clock)
                           AND (
                               origin_kind <> 'operations_alert'
                               OR EXISTS (
                                   SELECT 1
                                   FROM public.operations_alert_batches AS alert_batch
                                   WHERE alert_batch.delivery_id = deliveries.id
                                     AND alert_batch.status = 'enqueued'
                               )
                           )
                       )
                 )
                 AND "#,
            delivery_completion_gate!("(SELECT at FROM sql_clock)"),
            " AND ",
            delivery_generic_origin_guard!(),
            " AND ",
            delivery_not_consignment_round_guard!(),
            " RETURNING claimed_at, lease_expires_at"
        ))
        .bind(delivery_id)
        .bind(lease_token)
        .bind(lease_micros)
        .bind(fencing_version)
        .bind(attempt_count_db)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| repository_error("delivery 领取时状态已变化"))?;
        let command_id: Uuid = row.try_get("command_id").map_err(map_storage_error)?;
        let request_id = command_id.to_string();
        append_delivery_audit(
            &mut transaction,
            DeliveryAudit {
                occurred_at: claimed_at,
                actor_type: "worker",
                actor_id: "delivery-worker",
                action: CLAIM,
                delivery_id,
                request_id: Some(&request_id),
                source: "worker",
                metadata: worker_state_metadata("claimed", fencing_version, attempt_count, None),
            },
        )
        .await
        .map_err(map_storage_error)?;
        claims.push(map_claim(
            &row,
            worker_id,
            lease_token,
            actual_lease_until,
            fencing_version,
            claimed_at,
            attempt_count,
        )?);
    }
    transaction.commit().await.map_err(map_storage_error)?;
    Ok(claims)

        },
    ).await
}

pub(super) fn map_claim(
    row: &PgRow,
    worker_id: &str,
    lease_token: Uuid,
    lease_until: Timestamp,
    fencing_version: i64,
    claimed_at: Timestamp,
    attempt_count: u32,
) -> Result<DeliveryWorkClaim, auction_application::core::RepositoryError> {
    let request_digest: Vec<u8> = row.try_get("request_digest").map_err(map_storage_error)?;
    let request_hash = request_hash(request_digest)?;
    let payload: serde_json::Value = row.try_get("payload").map_err(map_storage_error)?;
    if !payload.is_object() {
        return Err(repository_error("delivery payload 不是 JSON 对象"));
    }
    Ok(DeliveryWorkClaim {
        delivery_id: row.try_get("id").map_err(map_storage_error)?,
        command_id: row.try_get("command_id").map_err(map_storage_error)?,
        request_hash,
        origin_kind: row.try_get("origin_kind").map_err(map_storage_error)?,
        origin_id: row.try_get("origin_id").map_err(map_storage_error)?,
        recipient: row.try_get("recipient").map_err(map_storage_error)?,
        payload,
        lease_token,
        lease_until,
        fencing_version,
        attempt_count,
        worker_id: worker_id.to_owned(),
        claimed_at,
        created_at: row.try_get("created_at").map_err(map_storage_error)?,
    })
}
