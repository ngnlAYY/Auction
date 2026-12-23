//! 卖方货款经生产端口寄出与被系统退回的共用步骤：无账户时直接过发送围栏，已有账户时经现金门
//! 预留并外发；Sent 证明收口后收件人尚未领取，履约仍是 enqueued。

use std::assert_matches;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use auction_application::delivery::{
    DeliveryFenceOutcome, DeliveryPreparedExpectation, DeliverySendExpectation, DeliverySendResult,
    DeliveryWorkStore,
};
use auction_application::recovery::RecoveryWorkStore;
use auction_application::settlement::{
    InternalEvidencePurpose, canonical_settlement_fulfillment_subject,
};
use auction_domain::{SettlementId, SettlementObligationKind};
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use serde_json::json;
use uuid::Uuid;

use super::{
    CASH, Env, Mode, SELLER_AMOUNT, binding, claim_delivery, collect_with_account, dispatch_seller,
    evidence, seed_sale, send_payment,
};
use crate::recovery_returns::CodSale;
use crate::settlement_returns::insert_inbound;

/// 货款投递经生产端口寄出，并以 Sent 证明收口。`funded` 为真时经现金门（strict 账户的同 session
/// 余额证据）预留并支出该义务的 `seller` 分配。
async fn send_seller(
    store: &DatabaseStore,
    env: &Env,
    sale: &CodSale,
    delivery: Uuid,
    funded: bool,
) {
    let claim = claim_delivery(store, delivery).await;
    let expectation = Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient: claim.recipient.clone(),
        subject: canonical_settlement_fulfillment_subject(
            SettlementObligationKind::SellerPayout,
            SettlementId::from_uuid(sale.seller_obligation),
        )
        .expect("货款主题"),
        body_digest: [0x5b; 32],
        credits: SELLER_AMOUNT,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: Some(binding(env)),
    });
    let prepared = DeliveryPreparedExpectation::Send(Arc::clone(&expectation));
    let outcome = if funded {
        let snapshot = evidence(
            env,
            claim.command_id,
            InternalEvidencePurpose::DeliveryClaim {
                delivery_id: claim.delivery_id,
                claim_token: claim.lease_token,
                claim_fencing: claim.fencing_version,
                request_hash: claim.request_hash,
            },
            Some(CASH),
            None,
        );
        store
            .start_sending_authorized_until(
                claim.clone(),
                Timestamp::now(),
                &snapshot,
                Instant::now() + StdDuration::from_secs(30),
                Some(&prepared),
            )
            .await
            .expect("现金门必须确定完成")
    } else {
        store
            .start_sending_authorized(claim.clone(), Timestamp::now(), Some(&prepared))
            .await
            .expect("货款投递发送围栏")
    };
    assert_matches!(outcome, DeliveryFenceOutcome::Sending, "货款投递进入 sending");
    let result = DeliverySendResult {
        external_reference: format!("mooglemail:main:send:89{}", sale.external_equipment_id),
        result_metadata: json!({
            "operation": "send",
            "template": claim.payload["template"],
            "external_reference_proven": true,
            "sent_verified": true,
            "proof": "sent_exact_payload_v1",
            "settlement_obligation_id": sale.seller_obligation.to_string(),
            "send_expectation": serde_json::to_value(expectation.as_ref()).expect("冻结身份"),
            "sending_fencing_version": claim.fencing_version,
        }),
    };
    store.succeed(claim, result, Timestamp::now()).await.expect("Sent 证明收口");
}

/// 没有资金账户时货款经生产端口寄出，并以 Sent 证明收口；收件人尚未领取，履约仍是 enqueued。
pub(super) async fn send_seller_without_account(
    store: &DatabaseStore,
    env: &Env,
    sale: &CodSale,
    delivery: Uuid,
) {
    send_seller(store, env, sale, delivery, false).await;
}

/// 已有 strict 账户时的一笔成交：收款注资后货款经现金门寄出，`seller` 分配为 spent 并绑定该投递。
pub(super) async fn funded_sent_payout(store: &DatabaseStore, env: &Env, sequence: i64) -> CodSale {
    let sale = seed_sale(store.postgres_pool(), sequence).await;
    send_payment(store, env, &sale).await;
    collect_with_account(store, env, &sale, Mode::Strict).await;
    let delivery = dispatch_seller(store, &sale).await;
    send_seller(store, env, &sale, delivery, true).await;
    sale
}

/// 义务当前派发的现金被系统退回：写入系统退件并经消费方建立退件案件，返回案件 ID。
pub(super) async fn open_return_case(
    store: &DatabaseStore,
    subject: &str,
    obligation: Uuid,
    credits: i64,
    (mid, received_at): (&str, Timestamp),
) -> Uuid {
    let case = insert_inbound(
        store.postgres_pool(),
        mid,
        received_at,
        Some(("MoogleMail", format!("[RTS] {subject} [{obligation}]"))),
        crate::settlement_returns::evidence(obligation, credits, &[]),
    )
    .await;
    let consumed = store
        .consume_due_settlement_return(Timestamp::now())
        .await
        .expect("消费退件")
        .expect("必须领取到退件");
    assert_eq!(consumed.return_mail_id, case);
    case
}
