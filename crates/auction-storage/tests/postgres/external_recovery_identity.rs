//! 恢复后外部核对的投递恢复身份：没有冻结发送尝试的 pending/claimed Send 投递按载荷重建装备身份。
//!
//! 寄售轮投递以 `settlement` 来源入队，载荷直接冻结外部装备 ID（`equipment_ids`），没有
//! `equipment_secret_refs`。恢复身份必须带上这份清单，已寄出未领取的邮件才会与 Sent 详情判为
//! 精确匹配而被隔离，而不是按“明确无装备”判资产不符后继续可派发。
//!
//! 保护不变量 4、6：外部结果未知时不自动重发；载荷形状异常时装备身份是未知，不静默当作无装备。

use auction_application::recovery::{
    ExternalRecoveryDeliveryExpectation, ExternalRecoveryQuarantineMatch,
    ExternalRecoverySendEvidence, ExternalRecoveryStore, SentDetailMatch, sent_detail_match,
};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support;
use crate::support::delivery_rows::frozen_notice;
use crate::support::query_ext::{RunExt, scalar};

const RECIPIENT: &str = "SamplePlayer";
const COD: i64 = 250_000;

/// 寄售轮投递的载荷：键集合与 `consignment::dispatch::first_dispatch::send_payload` 写入的一致，
/// `equipment_ids` 由用例给出（生产值恒为单个规范装备 ID 的文本数组）。
fn round_payload(equipment_ids: Value) -> Value {
    json!({
        "operation": "send",
        "world": "isekai",
        "template": "consignment_dispatch",
        "subject": "Frozen subject",
        "credits": 0,
        "cod": COD,
        "equipment_ids": equipment_ids,
        "round_ref": "R-0001",
        "identity_digest": "ab".repeat(32),
    })
}

async fn insert_pending(pool: &PgPool, origin_kind: &str, payload: &Value) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status)
         VALUES ($1, $2, decode(repeat('5a', 32), 'hex'), $3, $4, $5, $6, 'pending')",
    )
    .bind(id)
    .bind(Uuid::new_v4())
    .bind(origin_kind)
    .bind(format!("{origin_kind}:{id}"))
    .bind(RECIPIENT)
    .bind(payload)
    .run(pool, "写入待发送投递")
    .await;
    id
}

/// 把投递置为已领取、尚未进入发送围栏：备份点上最常见的“claimed 且没有冻结尝试”形态。
async fn mark_claimed(pool: &PgPool, delivery_id: Uuid) {
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'claimed', lease_token = $2,
             lease_expires_at = clock_timestamp() + interval '5 minutes',
             fencing_version = fencing_version + 1, attempt_count = attempt_count + 1,
             claimed_at = clock_timestamp(), updated_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(delivery_id)
    .bind(Uuid::new_v4())
    .run(pool, "领取投递")
    .await;
}

/// 经 `auction-cli recovery external-reconcile` 使用的同一存储入口读取恢复身份。
async fn expectation_of(
    store: &DatabaseStore,
    delivery_id: Uuid,
) -> ExternalRecoveryDeliveryExpectation {
    store
        .pending_claimed_send_expectations()
        .await
        .expect("读取恢复投递身份")
        .into_iter()
        .find(|expectation| expectation.delivery_id == delivery_id)
        .expect("投递在核对候选里")
}

/// 一封未领取的 Sent 详情（金额与 COD 等于载荷值）与恢复身份的比较结论。
fn unclaimed_sent_match(
    expectation: &ExternalRecoveryDeliveryExpectation,
    remaining_equipment_ids: &[&str],
) -> SentDetailMatch {
    let sent_at = Timestamp::now();
    let remaining: Vec<String> =
        remaining_equipment_ids.iter().map(|id| (*id).to_owned()).collect();
    sent_detail_match(
        expectation,
        "isekai",
        RECIPIENT,
        "Frozen subject",
        sent_at,
        sent_at - Duration::hours(1),
        false,
        0,
        COD,
        &remaining,
    )
}

#[tokio::test]
async fn postgres_external_recovery_identity_carries_consignment_round_equipment() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    // 生产形态：单个规范装备 ID；另一条用乱序多值固定“按字节序排序”的口径。
    let pending = insert_pending(pool, "settlement", &round_payload(json!(["317632875"]))).await;
    let claimed =
        insert_pending(pool, "settlement", &round_payload(json!(["30", "4", "100"]))).await;
    mark_claimed(pool, claimed).await;

    let pending_identity = expectation_of(&store, pending).await;
    assert_eq!(pending_identity.evidence, ExternalRecoverySendEvidence::RestoredPayload);
    assert_eq!(pending_identity.fencing_version, 0);
    assert_eq!((pending_identity.credits, pending_identity.cod), (0, COD));
    assert_eq!(pending_identity.equipment_ids, Some(vec!["317632875".to_owned()]));
    // 正例：已寄出、买家未领取的邮件与恢复身份精确匹配，进入隔离而不是放行。
    assert_eq!(unclaimed_sent_match(&pending_identity, &["317632875"]), SentDetailMatch::Exact);
    // 反例：装备不同的邮件仍判资产不符，装备比较没有被跳过。
    assert_eq!(
        unclaimed_sent_match(&pending_identity, &["317632876"]),
        SentDetailMatch::AssetMismatch
    );
    assert_eq!(unclaimed_sent_match(&pending_identity, &[]), SentDetailMatch::AssetMismatch);

    let claimed_identity = expectation_of(&store, claimed).await;
    assert_eq!(claimed_identity.evidence, ExternalRecoverySendEvidence::RestoredPayload);
    assert_eq!(claimed_identity.fencing_version, 1);
    assert_eq!(
        claimed_identity.equipment_ids,
        Some(vec!["100".to_owned(), "30".to_owned(), "4".to_owned()]),
        "装备清单等于载荷值并按字节序排序"
    );
    assert_eq!(
        unclaimed_sent_match(&claimed_identity, &["100", "30", "4"]),
        SentDetailMatch::Exact
    );

    // 隔离事务内按同一语句重读身份：带装备的候选被接受，投递离开可领取状态。
    let observed = Timestamp::now();
    let outcomes = store
        .quarantine_external_sent_matches(
            Uuid::new_v4(),
            "ops".to_owned(),
            vec![ExternalRecoveryQuarantineMatch {
                delivery_id: claimed,
                fencing_version: claimed_identity.fencing_version,
                world_id: claimed_identity.world_id.clone(),
                external_mail_id: "900201".to_owned(),
                sent_at: observed,
                recipient: claimed_identity.recipient.clone(),
                subject: "Frozen subject".to_owned(),
                expected_credits: claimed_identity.credits,
                expected_cod: claimed_identity.cod,
                expected_equipment_ids: claimed_identity.equipment_ids.clone(),
                collected: false,
                observed_at: observed,
            }],
        )
        .await
        .expect("隔离");
    assert_eq!(outcomes[0].status, "quarantined", "{outcomes:?}");
    let status: String =
        scalar(pool, "SELECT status FROM public.deliveries WHERE id = $1", claimed, "投递状态")
            .await;
    assert_eq!(status, "manual_reconcile");

    // 同一 MID 在较早一次扫描里已证明另一条投递：本条不能跳过后仍可派发，按未决阻塞处理。
    mark_claimed(pool, pending).await;
    let outcomes = store
        .quarantine_external_sent_matches(
            Uuid::new_v4(),
            "ops".to_owned(),
            vec![ExternalRecoveryQuarantineMatch {
                delivery_id: pending,
                fencing_version: 1,
                world_id: pending_identity.world_id.clone(),
                external_mail_id: "900201".to_owned(),
                sent_at: observed,
                recipient: pending_identity.recipient.clone(),
                subject: "Frozen subject".to_owned(),
                expected_credits: pending_identity.credits,
                expected_cod: pending_identity.cod,
                expected_equipment_ids: pending_identity.equipment_ids.clone(),
                collected: false,
                observed_at: observed,
            }],
        )
        .await
        .expect("证据冲突时阻塞");
    assert_eq!(outcomes[0].status, "blocked", "{outcomes:?}");
}

#[tokio::test]
async fn postgres_external_recovery_identity_treats_malformed_round_equipment_as_unknown() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    // 含非字符串、非数组、JSON null、重复值、非数字文本：一律是“未知”，不是“无装备”。
    for malformed in [
        json!(["317632875", 4]),
        json!("317632875"),
        Value::Null,
        json!(["4", "4"]),
        json!(["not-an-id"]),
    ] {
        let delivery = insert_pending(pool, "settlement", &round_payload(malformed.clone())).await;
        let identity = expectation_of(&store, delivery).await;
        assert_eq!(identity.equipment_ids, None, "{malformed}");
        // 未知装备不参与比较：带装备的 Sent 邮件不会被判资产不符而放行。
        assert_eq!(
            unclaimed_sent_match(&identity, &["317632875"]),
            SentDetailMatch::Exact,
            "{malformed}"
        );
    }
    // 形状正确的空数组才是明确无装备。
    let empty = insert_pending(pool, "settlement", &round_payload(json!([]))).await;
    assert_eq!(expectation_of(&store, empty).await.equipment_ids, Some(Vec::new()));
}

#[tokio::test]
async fn postgres_external_recovery_identity_keeps_auction_and_notice_payload_branches() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    // 拍卖结算载荷没有 equipment_ids：无 refs 是明确无装备，refs 无法解析是未知。
    let cash = json!({
        "world": "main", "operation": "send", "template": "settlement_seller_payout",
        "credits": 300_000, "cod": 0,
    });
    let cash_delivery = insert_pending(pool, "settlement", &cash).await;
    assert_eq!(expectation_of(&store, cash_delivery).await.equipment_ids, Some(Vec::new()));
    let mut unresolved = cash.clone();
    unresolved["equipment_secret_refs"] =
        json!([{ "kind": "auction_equipment_key", "id": Uuid::new_v4().to_string() }]);
    let unresolved_delivery = insert_pending(pool, "settlement", &unresolved).await;
    assert_eq!(expectation_of(&store, unresolved_delivery).await.equipment_ids, None);
    // 非结算来源仍读 attachment_ids。
    let notice_id = Uuid::new_v4();
    let notice =
        frozen_notice("send", "main", &notice_id.to_string(), "auction_seller_summary", "summary");
    let notice_delivery = insert_pending(pool, "seller_summary", &notice).await;
    assert_eq!(expectation_of(&store, notice_delivery).await.equipment_ids, Some(Vec::new()));
}
