//! RT2 回归：寄售派发邮件被系统退回后，经真实解析路径能取回退件接管逐项比对所需的事实。
//!
//! 页面是派生件（基页 consign-detail-main-single 换发件人、主题与正文），不是真实退件样本；
//! 它只证明“若退件形状与拍卖结算退件一致”，持久观察里就有足够的事实与冻结轮逐项比对。

use std::collections::BTreeMap;

use auction_application::consignment::{ConsignmentSendFacts, build_consignment_send_intent};
use auction_application::settlement::{
    ConsignmentSubjectKind, SYSTEM_RETURN_SENDER, returned_mail_body_digest,
    system_returned_consignment_obligation_id,
};
use auction_domain::{ConsignmentContractId, SettlementAmount, SettlementId};
use auction_integrations::mooglemail::{
    MoogleMailWorld, parse_consignment_detail, parse_consignment_list_row, render_consignment_send,
};
use auction_test_support::mooglemail::consign_fixture;
use auction_time::Timestamp;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const DETAIL_SINGLE: &str = include_str!("../fixtures/mooglemail/consign-detail-main-single.html");

fn facts(kind: ConsignmentSubjectKind) -> ConsignmentSendFacts<'static> {
    let money = !matches!(
        kind,
        ConsignmentSubjectKind::EquipmentHandoff | ConsignmentSubjectKind::EquipmentWithdrawal
    );
    let deadline = matches!(
        kind,
        ConsignmentSubjectKind::EquipmentCod
            | ConsignmentSubjectKind::PaymentCarrier
            | ConsignmentSubjectKind::PaymentReminder
    );
    ConsignmentSendFacts {
        kind,
        obligation_id: SettlementId::from_uuid(Uuid::from_u128(0x11)),
        contract_id: ConsignmentContractId::from_uuid(Uuid::from_u128(0x22)),
        dispatch_round_id: Uuid::from_u128(0x33),
        item_name: "Radiant Phase Shoes",
        amount: money.then(|| SettlementAmount::new(1_000).unwrap()),
        payment_deadline: deadline
            .then(|| Timestamp::parse_from_rfc3339("2026-11-10T12:00:00Z").unwrap()),
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// 三种装备腿模板：退件观察里的主题摘要、原正文摘要、原收件人与轮引用都与发送时冻结的值逐项相等，
/// COD 为 0、装备可冻结。
#[test]
fn rt2_equipment_rts_observation_carries_frozen_round_facts() {
    for kind in [
        ConsignmentSubjectKind::EquipmentCod,
        ConsignmentSubjectKind::EquipmentHandoff,
        ConsignmentSubjectKind::EquipmentWithdrawal,
    ] {
        let intent = build_consignment_send_intent(&facts(kind)).unwrap();
        let variables = intent
            .variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect::<BTreeMap<_, _>>();
        let (subject, body) = render_consignment_send(intent.template, &variables).unwrap();
        let rts_subject = format!("[RTS] {subject}");
        let returned = format!("{body}\n\nThis message was returned from FixtureBuyer, kupo!");
        let page = DETAIL_SINGLE
            .replace(r#"value="FixtureSeller""#, r#"value="MoogleMail""#)
            .replace(r#"value="consign""#, &format!(r#"value="{}""#, escape(&rts_subject)))
            .replace(
                "C1-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n</textarea>",
                &format!("{}</textarea>", escape(&returned)),
            );
        assert!(page.contains("returned from FixtureBuyer"), "{kind:?}: 正文已替换");

        let mut row = parse_consignment_list_row(
            consign_fixture("consign-list-main").as_bytes(),
            MoogleMailWorld::Main,
            "900001",
        )
        .unwrap()
        .unwrap();
        row.sender = SYSTEM_RETURN_SENDER.to_owned();
        row.subject = rts_subject.clone();
        let observation = parse_consignment_detail(page.as_bytes(), MoogleMailWorld::Main, &row);

        assert!(observation.system_rts(), "{kind:?}");
        assert!(observation.list_detail_consistent, "{kind:?}");
        assert_eq!(observation.cod, Some(0), "{kind:?}");
        assert_eq!(observation.credits, Some(0), "{kind:?}");
        assert!(observation.frozen_manifest().is_some(), "{kind:?}: 装备可冻结");
        let expected_subject: [u8; 32] = Sha256::digest(rts_subject.as_bytes()).into();
        assert_eq!(observation.subject_digest, expected_subject, "{kind:?}: 主题摘要");
        assert_eq!(
            system_returned_consignment_obligation_id(&observation.sender, &observation.subject),
            Some((kind, Uuid::from_u128(0x11))),
        );
        let evidence = observation.legacy_return_evidence();
        assert_eq!(evidence.obligation_id, None, "{kind:?}: 拍卖识别不认寄售主题");
        assert_eq!(evidence.returned_from.as_deref(), Some("FixtureBuyer"), "{kind:?}");
        assert_eq!(evidence.body_digest, Some(returned_mail_body_digest(&body)), "{kind:?}");
        assert_eq!(
            evidence.dispatch_reference.as_deref(),
            Some(intent.variables["dispatch_ref"].as_str()),
            "{kind:?}"
        );
        assert_eq!(
            evidence.dispatch_reference.as_deref(),
            Some(Uuid::from_u128(0x33).to_string().as_str())
        );
    }
}
