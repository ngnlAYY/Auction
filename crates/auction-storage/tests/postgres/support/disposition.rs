//! 寄售处置工作（`DispositionWorkStore`）用例共用的存储装配、投递载荷与领取夹具。

use std::sync::Arc;

use auction_application::consignment::DispositionAction;
use auction_application::mail::{
    DispositionManifest, DispositionManifestAttachment, DispositionWorkClaim,
};
use auction_domain::SettlementWorld;
use auction_domain::consignment::FeeBps;
use auction_storage::{DatabaseStore, DepositRepository, DepositSettings};
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::doubles::NoCrypto;
use crate::support::query_ext::RunExt;

/// 只走处置工作路径的寄售存储：预约密钥 AEAD 一律失败。
pub fn deposit_repo(store: DatabaseStore) -> DepositRepository {
    DepositRepository::new(
        store,
        Arc::new(NoCrypto),
        DepositSettings::with_standard_price_bounds(FeeBps::new(500).expect("费率"), 24, 100)
            .expect("价格上下界"),
    )
}

/// 寄售处置投递（`consignment_disposition`）的固定载荷；`operation` 为 `take` 或 `return`。
pub fn consignment_payload(decision_id: Uuid, work_id: Uuid, operation: &str) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 2,
        "operation": operation,
        "world": "main",
        "external_mail_id": "555",
        "mail_key": {
            "bot_uid": "12345",
            "world_id": "main",
            "external_mid": "555",
        },
        "decision_id": decision_id,
        "work_id": work_id,
        "template": if operation == "take" { "consignment_take" } else { "consignment_return" },
        "result_code": null,
        "body": "",
        "user_key_user_id": null,
        "credits": 0,
        "cod": 0,
        "attachment_ids": [],
    })
}

/// 写入 fence 1 的 claimed 寄售处置投递（Take 载荷），租约到 `lease_until`。
pub async fn insert_claimed_delivery(
    pool: &PgPool,
    delivery_id: Uuid,
    decision_id: Uuid,
    work_id: Uuid,
    claim_token: Uuid,
    now: Timestamp,
    lease_until: Timestamp,
) {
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
    .bind(consignment_payload(decision_id, work_id, "take"))
    .run(pool, "写入 claimed 处置投递")
    .await;
}

/// 已领取的 Take 处置工作：fence 1、首次尝试，清单与载荷夹具同一封邮件。
pub fn make_claim(
    work_id: Uuid,
    decision_id: Uuid,
    delivery_id: Uuid,
    attempt_id: Uuid,
    claim_token: Uuid,
    observation_id: Uuid,
    lease_until: Timestamp,
) -> DispositionWorkClaim {
    DispositionWorkClaim {
        work_id,
        final_decision_id: decision_id,
        delivery_id,
        action: DispositionAction::Take,
        attempt_id,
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
            received_at: Timestamp::parse_from_rfc3339("2026-01-01T03:00:00Z").expect("时刻"),
            attachments: vec![DispositionManifestAttachment {
                ordinal: 1,
                name: "Fake Gear".to_owned(),
                canonical_eid: Some("42".to_owned()),
            }],
            manifest_digest: [0x68; 32],
        },
        expected_observation_id: observation_id,
    }
}
