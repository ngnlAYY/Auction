//! 确认已处置只追加 operator_acknowledged 事实，并在 Admin 详情中可见。
//!
//! 仅在 `test-db` feature 下编译，入口见 `mise run test-db`。

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::assert_matches;

use auction_application::delivery::DeliveryAdminGuardBlocker;
use auction_application::delivery::{
    DeliveryAcknowledgementCommand, DeliveryAdminPort, DeliveryDispositionCommandError,
    DeliveryDispositionPort,
};
use auction_domain::DeliveryDispositionActorSource;
use auction_time::Timestamp;
use uuid::Uuid;

use crate::support;

/// 建立一条无资金/资产影响的已失败投递；payload 不携带 credits/cod/附件。
async fn insert_failed_notification(pool: &sqlx::PgPool) -> (Uuid, i64) {
    let id = Uuid::new_v4();
    let fencing_version = 1_i64;
    let created_at = Timestamp::now() - auction_time::Duration::minutes(3);
    let claimed_at = created_at + auction_time::Duration::minutes(1);
    let completed_at = claimed_at + auction_time::Duration::minutes(1);
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, fencing_version, attempt_count, claimed_at, sending_at, completed_at,
             created_at, updated_at, failure_code, result_metadata)
         VALUES ($1, $2, decode(repeat('22', 32), 'hex'), 'mail_intake', $3, $4,
                 $5::jsonb, 'failed', $6, 1, $7, $7, $8, $9, $10,
                 'verified_not_sent', '{}'::jsonb)",
    )
    .bind(id)
    .bind(Uuid::new_v4())
    .bind(format!("w2-5:{id}"))
    .bind(format!("player-{id}"))
    .bind(
        r#"{"schema_version":1,"operation":"send","template":"register_key",
            "credits":0,"cod":0,"attachment_ids":[]}"#,
    )
    .bind(fencing_version)
    .bind(claimed_at)
    .bind(completed_at)
    .bind(created_at)
    .bind(completed_at)
    .execute(pool)
    .await
    .expect("写入失败投递");
    (id, fencing_version)
}

#[tokio::test]
async fn postgres_acknowledge_appends_disposition_and_is_visible_in_detail() {
    let database = support::TestDatabase::create().await.expect("克隆模板库");
    let store = database.store().await.expect("连接克隆测试数据库");
    let (delivery_id, fencing_version) = insert_failed_notification(store.postgres_pool()).await;
    let command_id = Uuid::new_v4();
    let reason = "historical failure handled outside the outbox";
    let command = DeliveryAcknowledgementCommand {
        command_id,
        delivery_id,
        expected_fencing_version: fencing_version,
        actor_source: DeliveryDispositionActorSource::Admin,
        actor_id: "admin".to_owned(),
        reason: reason.to_owned(),
        operator_identity: None,
        request_id: None,
        request_hash: DeliveryAcknowledgementCommand::request_hash(
            delivery_id,
            fencing_version,
            "admin",
            reason,
        ),
    };

    let (_, _, blocker) = store.detail_with_guard(delivery_id).await.unwrap();
    assert_eq!(blocker, None);

    let result = store.acknowledge(command.clone()).await.expect("确认处置");
    assert_eq!(result.kind, "operator_acknowledged");
    assert_eq!(result.fencing_version, fencing_version);
    let (_, _, blocker) = store.detail_with_guard(delivery_id).await.unwrap();
    assert_eq!(blocker, Some(DeliveryAdminGuardBlocker::AlreadyDisposed));

    // 统一处置表中的预检退役也要出现在详情中；它没有命令账本身份，
    // 详情以处置事实自身 UUID 作为稳定展示身份。
    sqlx::query(
        "INSERT INTO public.delivery_dispositions
            (delivery_id, fencing_version, kind, actor_source, actor_id,
             reason_code, resolves_alert, detail)
         VALUES ($1, $2, 'preflight_retired', 'worker', 'delivery-worker',
                 'lot_watch_invalidated', true, '{}'::jsonb)",
    )
    .bind(delivery_id)
    .bind(fencing_version)
    .execute(store.postgres_pool())
    .await
    .expect("写入预检退役处置");

    let detail = store.detail(delivery_id).await.expect("读取 Admin 详情");
    let acknowledged = detail
        .dispositions
        .iter()
        .find(|value| value.kind == "operator_acknowledged")
        .expect("Admin 详情必须回显确认已处置事实");
    assert_eq!(acknowledged.command_id, command_id, "确认事实以命令 ID 作为展示身份");
    assert_eq!(acknowledged.actor.as_deref(), Some("admin"));
    assert_eq!(acknowledged.reason.as_deref(), Some(reason));
    assert!(
        detail.dispositions.iter().any(|value| value.kind == "preflight_retired"),
        "Admin 详情必须回显统一处置表中的预检退役"
    );

    // 同一命令同参重放返回原结果；不同原因同命令 ID 必须冲突。
    let replay = store.acknowledge(command).await.expect("同参重放");
    assert_eq!(replay.kind, "operator_acknowledged");
    let conflicting = DeliveryAcknowledgementCommand {
        command_id,
        delivery_id,
        expected_fencing_version: fencing_version,
        actor_source: DeliveryDispositionActorSource::Admin,
        actor_id: "admin".to_owned(),
        reason: "different reason".to_owned(),
        operator_identity: None,
        request_id: None,
        request_hash: DeliveryAcknowledgementCommand::request_hash(
            delivery_id,
            fencing_version,
            "admin",
            "different reason",
        ),
    };
    assert_matches!(
        store.acknowledge(conflicting).await,
        Err(auction_application::core::ApplicationError::DeliveryDisposition(
            DeliveryDispositionCommandError::CommandConflict
        ))
    );

    // 模拟重排推进 fence 后再次失败，历史确认不能挡住新的失败处置。
    sqlx::query("UPDATE public.deliveries SET fencing_version = fencing_version + 1 WHERE id = $1")
        .bind(delivery_id)
        .execute(store.postgres_pool())
        .await
        .unwrap();
    let (detail, _, blocker) = store.detail_with_guard(delivery_id).await.unwrap();
    assert_eq!(detail.delivery.fencing_version, fencing_version + 1);
    assert!(detail.dispositions.iter().any(|fact| fact.kind == "operator_acknowledged"));
    assert_eq!(blocker, None);
}

#[tokio::test]
async fn postgres_acknowledge_rejects_funded_or_obligation_delivery() {
    let database = support::TestDatabase::create().await.expect("克隆模板库");
    let store = database.store().await.expect("连接克隆测试数据库");
    let (delivery_id, fencing_version) = insert_failed_notification(store.postgres_pool()).await;
    // 追加非零 Credits 后不再具备确认资格；服务端必须从数据库重新读取，不信命令形状。
    sqlx::query(
        "UPDATE public.deliveries
         SET payload = payload || '{\"credits\":1}'::jsonb
         WHERE id = $1",
    )
    .bind(delivery_id)
    .execute(store.postgres_pool())
    .await
    .expect("修改测试载荷");
    let (_, _, blocker) = store.detail_with_guard(delivery_id).await.unwrap();
    assert_eq!(blocker, Some(DeliveryAdminGuardBlocker::NotAcknowledgeable));
    let reason = "must not be accepted";
    let command = DeliveryAcknowledgementCommand {
        command_id: Uuid::new_v4(),
        delivery_id,
        expected_fencing_version: fencing_version,
        actor_source: DeliveryDispositionActorSource::Admin,
        actor_id: "admin".to_owned(),
        reason: reason.to_owned(),
        operator_identity: None,
        request_id: None,
        request_hash: DeliveryAcknowledgementCommand::request_hash(
            delivery_id,
            fencing_version,
            "admin",
            reason,
        ),
    };
    assert_matches!(
        store.acknowledge(command).await,
        Err(auction_application::core::ApplicationError::DeliveryDisposition(
            DeliveryDispositionCommandError::NotAcknowledgeable
        ))
    );
}

#[tokio::test]
async fn postgres_acknowledge_rejects_non_send_operation_and_consignment_disposition() {
    let database = support::TestDatabase::create().await.expect("克隆模板库");
    let store = database.store().await.expect("连接克隆测试数据库");
    let decision = Uuid::new_v4();
    let work = Uuid::new_v4();
    let consignment_origin_id = format!("consignment:{decision}:{work}");
    let consignment_payload = format!(
        r#"{{"schema_version":2,"operation":"take","world":"main","external_mail_id":"555",
             "mail_key":{{"bot_uid":"12345","world_id":"main","external_mid":"555"}},
             "decision_id":"{decision}","work_id":"{work}"}}"#
    );

    for (origin_kind, origin_id, payload, is_consignment_disposition) in [
        (
            "mail_intake",
            None,
            r#"{"schema_version":1,"operation":"return","credits":0,"cod":0,"attachment_ids":[]}"#
                .to_owned(),
            false,
        ),
        ("consignment_disposition", Some(consignment_origin_id), consignment_payload, true),
    ] {
        let (delivery_id, fencing_version) =
            insert_failed_notification(store.postgres_pool()).await;
        sqlx::query(
            "UPDATE public.deliveries
             SET origin_kind = $2,
                 origin_id = COALESCE($3, origin_id),
                 payload = $4::jsonb,
                 sending_at = CASE WHEN $5 THEN NULL ELSE sending_at END,
                 failure_code = CASE WHEN $5 THEN 'season_ended' ELSE failure_code END
             WHERE id = $1",
        )
        .bind(delivery_id)
        .bind(origin_kind)
        .bind(origin_id.as_deref())
        .bind(&payload)
        .bind(is_consignment_disposition)
        .execute(store.postgres_pool())
        .await
        .expect("更新测试投递");
        let (_, _, blocker) = store.detail_with_guard(delivery_id).await.unwrap();
        assert_eq!(blocker, Some(DeliveryAdminGuardBlocker::NotAcknowledgeable));
        let reason = "must reject non-send or consignment_disposition";
        let command = DeliveryAcknowledgementCommand {
            command_id: Uuid::new_v4(),
            delivery_id,
            expected_fencing_version: fencing_version,
            actor_source: DeliveryDispositionActorSource::Admin,
            actor_id: "admin".to_owned(),
            reason: reason.to_owned(),
            operator_identity: None,
            request_id: None,
            request_hash: DeliveryAcknowledgementCommand::request_hash(
                delivery_id,
                fencing_version,
                "admin",
                reason,
            ),
        };
        assert_matches!(
            store.acknowledge(command).await,
            Err(auction_application::core::ApplicationError::DeliveryDisposition(
                DeliveryDispositionCommandError::NotAcknowledgeable
            ))
        );
    }
}
