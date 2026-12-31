//! 寄售派发轮的只读领取观察：按已绑定的 Sent MID 读那一封邮件的详情，判断收件人是否已领取全部资产
//! （main 原件 COD 的付款与原件、isekai 载体付款、原件交割、卖款或退款的 Credits）。
//!
//! 不变量 4、6、7：
//! - 本入口只读：取只读会话读 Sent 详情，不取写锁、不 POST、不 Take、不改 compose。
//! - 主题与“回执前的原正文摘要”须逐字等于起写冻结值（无回执块时为整页正文摘要），收件人只忽略 ASCII 大小写
//!   （玩家名大小写不敏感，Sent 页按账号的规范写法显示）；仍有剩余资产为“未领取”；
//!   读取失败、会话失效或身份不符一律“无法确定”，调用方照旧等待。
//! - 资产全空时还须有服务端回执块且逐项相符：装备回执条数等于冻结件数（带 EID 的须属冻结集合且不重复），
//!   Credits 回执恰一条且金额等于冻结 Credits（冻结无 Credits 则不得有），`CoD Paid` 等于冻结 COD（冻结无 COD 则不得有），
//!   正文含系统退回附言即不认；回执缺失或格式不符是“无法确定”，不猜测为已领取。
//! - 回执核对排除“空信”（先空后 RTS 等无回执形状），验证器版本已签收，
//!   由收款确领循环读取并推进。
//! - 证据摘要只含验证器版本、世界、Sent MID 与冻结请求的安全投影，不含观察时刻：同一领取事实重读得到同一摘要，
//!   证据写口据此判重放。收件人、主题只进入本次比对，日志只记世界与固定分类码。

use auction_application::delivery::DeliverySendCredentialBinding;
use auction_time::Timestamp;
use sha2::{Digest, Sha256};

use super::recheck::same_credential;
use super::{SentRequestParts, sent_request_digest};
use crate::clients::mooglemail::parser::parse_canonical_credits;
use crate::clients::mooglemail::transport::types::MoogleMailDeliveryTransport;
use crate::clients::mooglemail::{
    MoogleMailOperation, MoogleMailSentListEntry, MoogleMailSentObservation, MoogleMailSentReceipt,
    MoogleMailWorld,
};

/// 寄售派发领取观察的验证器版本。
pub const CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION: &str =
    "consignment_dispatch_collected_v2";

/// 一次观察的目标：已绑定的 Sent MID 与起写冻结的 Send 身份；`Debug` 只输出世界与 MID。
pub struct ConsignmentCollectionTarget {
    pub world: MoogleMailWorld,
    /// 已绑定的 Sent MID。
    pub sent_mid: String,
    /// 起写事务冻结的 `sending_at`（只用于构造详情读取的摘要，不参与判定）。
    pub sending_at: Timestamp,
    pub recipient: String,
    pub subject: String,
    /// 冻结正文的规范摘要。
    pub body_digest: [u8; 32],
    /// 冻结 Credits。
    pub credits: i64,
    pub cod: i64,
    /// 冻结附件（按文本升序）。
    pub equipment_ids: Vec<String>,
    /// 起写事务冻结的发信凭据绑定；只读观察前后，当前会话须是同一凭据的同一版本（不比较运行代次）。
    pub credential: Option<DeliverySendCredentialBinding>,
}

auction_domain::redacted_debug!(ConsignmentCollectionTarget { world, sent_mid, .. });

/// 观察结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsignmentCollection {
    /// 身份相符、资产已全部领取。
    Collected {
        /// 产出观察的验证器版本。
        validator_version: &'static str,
        /// 证据摘要（同一领取事实重读不变）。
        evidence_digest: [u8; 32],
    },
    /// 身份相符、仍有剩余资产。
    Pending,
    /// 当前会话凭据或账号归属与冻结发送绑定不符：未读取 Sent 详情，按待确认等待。
    CredentialMismatch,
    /// 读取失败、会话失效或身份不符：无法确定。
    Unavailable,
}

impl MoogleMailDeliveryTransport {
    /// 只读观察一封已绑定 Sent 的寄售派发是否已被领取（见模块说明）；绝不写入。
    pub async fn observe_consignment_collection(
        &self,
        target: &ConsignmentCollectionTarget,
    ) -> ConsignmentCollection {
        let world = target.world;
        let session =
            match self.credentials.begin_read(world, MoogleMailOperation::SentDetail).await {
                Ok(session) => session,
                Err(error) => {
                    tracing::warn!(
                        world = world.as_str(),
                        code = error.category.as_str(),
                        "寄售领取观察取读会话失败"
                    );
                    return ConsignmentCollection::Unavailable;
                }
            };
        // 与只读复核同一口径：重启后的运行代次不同不妨碍读取同一账号同一版 Cookie 的 Sent 详情。
        if !same_credential(
            session.observation_credential_binding().as_ref(),
            target.credential.as_ref(),
        ) {
            tracing::warn!(
                world = world.as_str(),
                code = "collection_credential_mismatch",
                "寄售领取观察当前会话凭据与冻结绑定不符，不读取 Sent 详情"
            );
            return ConsignmentCollection::CredentialMismatch;
        }
        let entry = MoogleMailSentListEntry {
            external_mail_id: target.sent_mid.clone(),
            recipient: target.recipient.clone(),
            subject: target.subject.clone(),
            sent_at: target.sending_at,
        };
        match self.sender.inspect_sent(session.cookie(), world, &entry, Timestamp::now()).await {
            Ok(observation) => match session.check_current().await {
                Ok(()) => {
                    if !same_credential(
                        session.observation_credential_binding().as_ref(),
                        target.credential.as_ref(),
                    ) {
                        tracing::warn!(
                            world = world.as_str(),
                            code = "collection_credential_mismatch",
                            "寄售领取观察完成后会话凭据已变化，不采信本次读取"
                        );
                        ConsignmentCollection::CredentialMismatch
                    } else {
                        classify(target, &observation)
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        world = world.as_str(),
                        code = error.category.as_str(),
                        "寄售领取观察会话已失效"
                    );
                    ConsignmentCollection::Unavailable
                }
            },
            Err(error) => {
                if error.is_session_expired()
                    && let Err(invalidate) = session.invalidate_current().await
                {
                    tracing::warn!(
                        world = world.as_str(),
                        code = invalidate.category.as_str(),
                        "寄售领取观察撤销过期会话失败"
                    );
                }
                tracing::warn!(
                    world = world.as_str(),
                    code = error.category.as_str(),
                    "寄售领取观察读取失败"
                );
                ConsignmentCollection::Unavailable
            }
        }
    }
}

/// 身份相符才判定；仍有剩余只有“整页摘要等于冻结摘要且无回执块”才是未领取；全空且回执逐项相符才是已领取
/// （不变量 6：任何不清即无法确定，只读）。
fn classify(
    target: &ConsignmentCollectionTarget,
    observation: &MoogleMailSentObservation,
) -> ConsignmentCollection {
    // 剩余资产非零却已有回执（任何形状）说明页面状态自相矛盾，不猜测；领取后正文末尾多出回执块，
    // 所以资产全零时身份比对用回执前的原正文摘要，没有回执块则用整页摘要。
    let original_digest = match (&observation.receipt, observation.collected) {
        (MoogleMailSentReceipt::None, _) => Some(observation.body_digest),
        (MoogleMailSentReceipt::Parsed { original_body_digest, .. }, true) => {
            Some(*original_body_digest)
        }
        _ => None,
    };
    if observation.external_mail_id != target.sent_mid
        || !observation.recipient.eq_ignore_ascii_case(&target.recipient)
        || observation.subject != target.subject
        || original_digest != Some(target.body_digest)
    {
        tracing::warn!(
            world = target.world.as_str(),
            code = "collection_identity_mismatch",
            "寄售领取观察的 Sent 身份与冻结值不符"
        );
        return ConsignmentCollection::Unavailable;
    }
    if !observation.collected {
        return ConsignmentCollection::Pending;
    }
    if observation.returned_notice || !receipt_matches_target(target, &observation.receipt) {
        tracing::warn!(
            world = target.world.as_str(),
            code = "collection_receipt_mismatch",
            "寄售领取观察的服务端回执与冻结值不符"
        );
        return ConsignmentCollection::Unavailable;
    }
    ConsignmentCollection::Collected {
        validator_version: CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION,
        evidence_digest: collected_digest(target),
    }
}

/// 回执逐项核对冻结资产：装备条数与 EID、Credits 恰一条且等额、`CoD Paid` 等于冻结 COD。
fn receipt_matches_target(
    target: &ConsignmentCollectionTarget,
    receipt: &MoogleMailSentReceipt,
) -> bool {
    receipt_matches_assets(target.credits, target.cod, &target.equipment_ids, receipt)
}

/// 回执逐项核对冻结资产：装备条数与 EID、Credits 恰一条且等额、`CoD Paid` 等于冻结 COD。
///
/// 派发复核与领取观察共用同一判据，避免两条读路径对“已领取”给出不同答案。
pub(super) fn receipt_matches_assets(
    credits_expected: i64,
    cod_expected: i64,
    equipment_ids: &[String],
    receipt: &MoogleMailSentReceipt,
) -> bool {
    let MoogleMailSentReceipt::Parsed { removed, cod_paid, .. } = receipt else {
        return false;
    };
    let mut credits = Vec::new();
    let mut equipment = Vec::new();
    for marker in removed {
        let Some(amount) = marker.name.strip_suffix(" Credits") else {
            equipment.push(marker);
            continue;
        };
        // 以 Credits 结尾却不是规范金额或带 EID：回执形状不清，失败关闭（不变量 6），不当作装备计数。
        match parse_canonical_credits(amount) {
            Some(amount) if marker.canonical_eid.is_none() => credits.push(amount),
            _ => return false,
        }
    }
    let credits_ok =
        if credits_expected > 0 { credits == [credits_expected] } else { credits.is_empty() };
    let cod_ok =
        if cod_expected > 0 { *cod_paid == Some(cod_expected) } else { cod_paid.is_none() };
    let eids_ok = equipment
        .iter()
        .all(|marker| marker.canonical_eid.as_ref().is_none_or(|eid| equipment_ids.contains(eid)));
    // 带 EID 的回执不得重复（无 EID 的同名回执在解析阶段已按整行去重）。
    let mut seen: Vec<&String> =
        equipment.iter().filter_map(|marker| marker.canonical_eid.as_ref()).collect();
    seen.sort_unstable();
    let unique = seen.windows(2).all(|pair| pair[0] != pair[1]);
    credits_ok && cod_ok && eids_ok && unique && equipment.len() == equipment_ids.len()
}

/// 证据摘要：版本、世界、Sent MID 与冻结请求的安全投影。
fn collected_digest(target: &ConsignmentCollectionTarget) -> [u8; 32] {
    let request = sent_request_digest(&SentRequestParts {
        recipient: &target.recipient,
        subject: &target.subject,
        body_digest: target.body_digest,
        credits: target.credits,
        cod: target.cod,
        equipment_ids: &target.equipment_ids,
    });
    let mut hasher = Sha256::new();
    hasher.update(b"auction.consignment.dispatch.collected.v1\0");
    hasher.update(CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION.as_bytes());
    hasher.update([0]);
    hasher.update(target.world.as_str().as_bytes());
    hasher.update([0]);
    hasher.update(target.sent_mid.as_bytes());
    hasher.update([0]);
    hasher.update(request);
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use auction_domain::consignment::RemovedMarker;
    use auction_time::Timestamp;

    use super::{
        CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION, ConsignmentCollection,
        ConsignmentCollectionTarget, classify,
    };
    use crate::clients::mooglemail::{
        MoogleMailSentObservation, MoogleMailSentReceipt, MoogleMailWorld,
    };

    /// 冻结目标：一封带 COD 与一件装备的假原件派发。
    fn target() -> ConsignmentCollectionTarget {
        ConsignmentCollectionTarget {
            world: MoogleMailWorld::Main,
            sent_mid: "9001".to_owned(),
            sending_at: Timestamp::parse_from_rfc3339("2026-01-01T00:00:00Z").expect("时刻"),
            recipient: "FakeBuyer".to_owned(),
            subject: "Fake subject".to_owned(),
            body_digest: [1; 32],
            credits: 0,
            cod: 100,
            equipment_ids: vec!["42".to_owned()],
            credential: None,
        }
    }

    /// 与冻结身份逐字相符的 Sent 详情；`collected` 时剩余资产全零，否则仍是冻结形状。
    fn observation(collected: bool) -> MoogleMailSentObservation {
        MoogleMailSentObservation {
            external_mail_id: "9001".to_owned(),
            recipient: "FakeBuyer".to_owned(),
            subject: "Fake subject".to_owned(),
            remaining_credits: 0,
            cod_pending: if collected { 0 } else { 100 },
            remaining_equipment_ids: if collected { Vec::new() } else { vec!["42".to_owned()] },
            collected,
            body_digest: [1; 32],
            receipt: MoogleMailSentReceipt::None,
            returned_notice: false,
        }
    }

    /// 已领取且带与冻结目标（COD 100、一件装备 42）逐项相符的回执；原正文摘要等于冻结摘要。
    fn receipted() -> MoogleMailSentObservation {
        let mut seen = observation(true);
        seen.body_digest = [9; 32];
        seen.receipt = MoogleMailSentReceipt::Parsed {
            original_body_digest: [1; 32],
            removed: vec![marker("Fake Shoes", Some("42"))],
            cod_paid: Some(100),
        };
        seen
    }

    fn marker(name: &str, eid: Option<&str>) -> RemovedMarker {
        RemovedMarker { name: name.to_owned(), canonical_eid: eid.map(str::to_owned) }
    }

    fn set_receipt(
        seen: &mut MoogleMailSentObservation,
        removed: Vec<RemovedMarker>,
        cod: Option<i64>,
    ) {
        seen.receipt =
            MoogleMailSentReceipt::Parsed { original_body_digest: [1; 32], removed, cod_paid: cod };
    }

    /// 身份任一项不符（Sent MID、收件人、主题、正文摘要）：即使已全部领取也无法确定，不产出证据摘要。
    #[test]
    fn identity_mismatch_is_unavailable_without_digest() {
        let mismatches: [fn(&mut MoogleMailSentObservation); 4] = [
            |seen| seen.external_mail_id = "9002".to_owned(),
            |seen| seen.recipient = "OtherBuyer".to_owned(),
            |seen| seen.subject = "Other subject".to_owned(),
            |seen| seen.body_digest = [2; 32],
        ];
        for mismatch in mismatches {
            let mut seen = observation(true);
            mismatch(&mut seen);
            assert_eq!(classify(&target(), &seen), ConsignmentCollection::Unavailable);
        }
    }

    /// 收件人仅大小写不同仍是同一玩家：照常判定，证据摘要只取冻结值，因此与原写法相同。
    #[test]
    fn recipient_case_does_not_change_the_conclusion() {
        let mut pending = observation(false);
        pending.recipient = "fakebuyer".to_owned();
        assert_eq!(classify(&target(), &pending), ConsignmentCollection::Pending);
        let mut collected = receipted();
        collected.recipient = "FAKEBUYER".to_owned();
        let outcome = classify(&target(), &collected);
        assert!(matches!(outcome, ConsignmentCollection::Collected { .. }));
        assert_eq!(outcome, classify(&target(), &receipted()));
    }

    /// 身份相符、仍有剩余资产且无回执：未领取；资产未清却已有回执（Parsed 或 Malformed）无法确定。
    #[test]
    fn remaining_assets_are_pending_only_without_receipt() {
        assert_eq!(classify(&target(), &observation(false)), ConsignmentCollection::Pending);
        let mut parsed = receipted();
        parsed.collected = false;
        let mut malformed = observation(false);
        malformed.receipt = MoogleMailSentReceipt::Malformed;
        for seen in [parsed, malformed] {
            assert_eq!(classify(&target(), &seen), ConsignmentCollection::Unavailable);
        }
    }

    /// 身份相符、全部领取：已领取，带本验证器版本；同一领取重读得到同一摘要。
    #[test]
    fn collected_twice_yields_the_same_digest() {
        let first = classify(&target(), &receipted());
        let ConsignmentCollection::Collected { validator_version, evidence_digest } = first else {
            panic!("全部领取应判为已领取");
        };
        assert_eq!(validator_version, CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION);
        assert_ne!(evidence_digest, [0; 32]);
        assert_eq!(classify(&target(), &receipted()), first);
    }

    /// 全空但没有回执（空信、先空后 RTS 等形状）、回执格式不符或带系统退回附言：无法确定，不产出证据。
    #[test]
    fn empty_without_valid_receipt_is_unavailable() {
        let mut malformed = observation(true);
        malformed.receipt = MoogleMailSentReceipt::Malformed;
        let mut returned = receipted();
        returned.returned_notice = true;
        for seen in [observation(true), malformed, returned] {
            assert_eq!(classify(&target(), &seen), ConsignmentCollection::Unavailable);
        }
    }

    /// 回执与冻结值逐项核对：装备条数或 EID 不符、COD 金额不符或缺失、Credits 多余、不等或金额格式不符、原正文摘要不符，都不认。
    #[test]
    fn receipt_items_must_match_the_frozen_target() {
        let cases: [(Vec<RemovedMarker>, Option<i64>); 8] = [
            (vec![], Some(100)),
            (vec![marker("Fake Shoes", Some("43"))], Some(100)),
            (vec![marker("Fake Shoes", Some("42")), marker("Fake Hat", None)], Some(100)),
            (vec![marker("Fake Shoes", Some("42"))], Some(99)),
            (vec![marker("Fake Shoes", Some("42"))], None),
            (vec![marker("Fake Shoes", Some("42")), marker("5 Credits", None)], Some(100)),
            (vec![marker("49,00 Credits", None)], Some(100)),
            (vec![marker("Fake Shoes", None)], Some(100)),
        ];
        let name_only_case = cases[7].clone();
        for (removed, cod) in cases.into_iter().take(7) {
            let mut seen = receipted();
            set_receipt(&mut seen, removed, cod);
            assert_eq!(classify(&target(), &seen), ConsignmentCollection::Unavailable);
        }
        // 无 EID 的名称回执按条数核对，等于冻结件数即认。
        let (removed, cod) = name_only_case;
        let mut name_only = receipted();
        set_receipt(&mut name_only, removed, cod);
        assert!(matches!(classify(&target(), &name_only), ConsignmentCollection::Collected { .. }));
        let mut digest = receipted();
        digest.receipt = MoogleMailSentReceipt::Parsed {
            original_body_digest: [2; 32],
            removed: vec![marker("Fake Shoes", Some("42"))],
            cod_paid: Some(100),
        };
        assert_eq!(classify(&target(), &digest), ConsignmentCollection::Unavailable);
    }

    /// 冻结带 Credits 时回执须恰一条且等额；冻结无 COD 时不得出现 CoD Paid。
    #[test]
    fn credits_and_cod_receipts_follow_the_frozen_amounts() {
        let mut credits_target = target();
        credits_target.cod = 0;
        credits_target.credits = 49_000;
        let mut seen = receipted();
        set_receipt(
            &mut seen,
            vec![marker("Fake Shoes", Some("42")), marker("49,000 Credits", None)],
            None,
        );
        assert!(matches!(
            classify(&credits_target, &seen),
            ConsignmentCollection::Collected { .. }
        ));
        set_receipt(
            &mut seen,
            vec![marker("Fake Shoes", Some("42")), marker("48,000 Credits", None)],
            None,
        );
        assert_eq!(classify(&credits_target, &seen), ConsignmentCollection::Unavailable);
        set_receipt(&mut seen, vec![marker("Fake Shoes", Some("42"))], None);
        assert_eq!(classify(&credits_target, &seen), ConsignmentCollection::Unavailable);
        set_receipt(
            &mut seen,
            vec![marker("Fake Shoes", Some("42")), marker("49,000 Credits", None)],
            Some(7),
        );
        assert_eq!(classify(&credits_target, &seen), ConsignmentCollection::Unavailable);
    }
}
