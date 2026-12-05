//! 独立进程运行会写入审计健康计数的 PG18 集成测试。

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod consignment;

// 复用 postgres 的夹具；空库迁移入口和其他场景的种子由 postgres 目标使用。
#[allow(dead_code)]
mod support;

use std::sync::Arc;

use auction_application::consignment::DispositionAction;
use auction_application::mail::{
    DispositionManifest, DispositionManifestAttachment, DispositionReconcileReason,
    DispositionWorkClaim, DispositionWorkStore,
};
use auction_domain::SettlementWorld;
use auction_domain::consignment::FeeBps;
use auction_domain::consignment::deposit::TokenText;
use auction_storage::{
    DepositRepository, DepositSettings, ReservationSecretAad, ReservationSecretCrypto,
    ReservationSecretCryptoError, SealedReservationSecret,
};
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use crate::support::TestDatabase;

struct NoCrypto;

impl ReservationSecretCrypto for NoCrypto {
    fn seal(
        &self,
        _token: &TokenText,
        _aad: ReservationSecretAad,
    ) -> Result<SealedReservationSecret, ReservationSecretCryptoError> {
        Err(ReservationSecretCryptoError)
    }

    fn open(
        &self,
        _sealed: &SealedReservationSecret,
        _aad: ReservationSecretAad,
    ) -> Result<TokenText, ReservationSecretCryptoError> {
        Err(ReservationSecretCryptoError)
    }
}

#[tokio::test]
async fn postgres_audit_failure_rolls_back() {
    let database = TestDatabase::create().await.expect("建临时数据库失败");
    let maintenance = database.maintenance_store().await.expect("连接维护账号失败");
    let store = database.store().await.expect("连接运行账号失败");
    store
        .test_consignment_transactions(&maintenance, "audit_failure_rolls_back")
        .await
        .expect("寄售审计失败回滚场景失败");
}

#[tokio::test]
async fn postgres_disposition_work_reconcile_rolls_back_on_audit_failure() {
    let database = TestDatabase::create().await.expect("建临时数据库失败");
    let maintenance = database.maintenance_store().await.expect("连接维护账号失败");
    let store = database.store().await.expect("连接运行账号失败");
    let pool = store.postgres_pool();
    let repo = DepositRepository::new(
        store.clone(),
        Arc::new(NoCrypto),
        DepositSettings::with_standard_price_bounds(FeeBps::new(500).expect("费率"), 24, 100)
            .expect("价格上下界"),
    );

    let delivery_id = Uuid::new_v4();
    let decision_id = Uuid::new_v4();
    let work_id = Uuid::new_v4();
    let claim_token = Uuid::new_v4();
    let now = Timestamp::now();
    let lease_until = now + Duration::minutes(5);
    let payload = serde_json::json!({
        "schema_version": 2,
        "operation": "take",
        "world": "main",
        "external_mail_id": "555",
        "mail_key": {
            "bot_uid": "12345",
            "world_id": "main",
            "external_mid": "555",
        },
        "decision_id": decision_id,
        "work_id": work_id,
        "template": "consignment_take",
        "result_code": null,
        "body": "",
        "user_key_user_id": null,
        "credits": 0,
        "cod": 0,
        "attachment_ids": [],
    });
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, lease_token, lease_expires_at, fencing_version, attempt_count,
             claimed_at, created_at, updated_at)
         VALUES ($1, $2, decode(repeat('31', 32), 'hex'), 'consignment_disposition', $3,
                 'FakeBot', $7, 'claimed', $4, $5, 1, 1, $6, $6, $6)",
    )
    .bind(delivery_id)
    .bind(Uuid::new_v4())
    .bind(format!("consignment:{decision_id}:{work_id}"))
    .bind(claim_token)
    .bind(lease_until)
    .bind(now)
    .bind(payload)
    .execute(pool)
    .await
    .expect("写入 claimed 处置投递");

    let claim = DispositionWorkClaim {
        work_id,
        final_decision_id: decision_id,
        delivery_id,
        action: DispositionAction::Take,
        attempt_id: Uuid::new_v4(),
        fence: 1,
        claim_token,
        attempt_count: 1,
        lease_until,
        manifest: DispositionManifest {
            world: SettlementWorld::Main,
            external_mail_id: "555".to_owned(),
            sender: "FakeSellerOne".to_owned(),
            recipient: "FakeBot".to_owned(),
            subject: "consign".to_owned(),
            body_digest: [0x67; 32],
            credits: 0,
            cod: 0,
            received_minute_raw: "2026-01-01T03:00".to_owned(),
            received_at: now,
            attachments: vec![DispositionManifestAttachment {
                ordinal: 1,
                name: "Fake Gear".to_owned(),
                canonical_eid: Some("42".to_owned()),
            }],
            manifest_digest: [0x68; 32],
        },
        expected_observation_id: Uuid::new_v4(),
    };

    sqlx::raw_sql(
        "CREATE FUNCTION public.fake_delivery_audit_reject() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION '测试审计失败' USING ERRCODE = '23514'; END;
         $$;
         CREATE TRIGGER fake_delivery_audit_reject BEFORE INSERT ON public.audit_records
             FOR EACH ROW EXECUTE FUNCTION public.fake_delivery_audit_reject();",
    )
    .execute(maintenance.postgres_pool())
    .await
    .expect("安装审计失败触发器");

    assert!(
        repo.reconcile(&claim, DispositionReconcileReason::WriteUnknown, None).await.is_err(),
        "审计插入失败时 reconcile 必须返回错误并回滚"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
        .bind(delivery_id)
        .fetch_one(pool)
        .await
        .expect("读取投递状态");
    assert_eq!(status, "claimed", "审计失败后投递状态必须回滚为 claimed");

    sqlx::raw_sql(
        "DROP TRIGGER fake_delivery_audit_reject ON public.audit_records;
         DROP FUNCTION public.fake_delivery_audit_reject();",
    )
    .execute(maintenance.postgres_pool())
    .await
    .expect("移除审计失败触发器");

    repo.reconcile(&claim, DispositionReconcileReason::WriteUnknown, None)
        .await
        .expect("撤掉注入后 reconcile 应成功");
}
