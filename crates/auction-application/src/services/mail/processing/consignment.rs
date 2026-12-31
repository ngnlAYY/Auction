//! 寄售来信分类：在既有拍卖路由之后、`process_unknown` 的资产分支之前运行。
//!
//! 本模块只接受已被拍卖路由判定为“旧 owner 无法归属”的入站信和适配器的绑定观察。它先检查
//! 可识别的旧拍卖直达（投稿续办、可识别退款、原 owner 证据），再调用领域整封决定；只有寄售
//! 自己的决定才经 `DepositCommandService::prepare_decide_envelope` 生成规范摘要与系统 UUIDv5，
//! 由 [`PollEnvelopeStore`](crate::ports::consignment::deposit::PollEnvelopeStore) 在同一事务内写入终局。

use auction_domain::UserId;
use auction_domain::consignment::deposit::{
    EnvelopeObservation, EnvelopeRoute, EquipmentEvidence, LockedEnvelopeFacts, PendingReason,
    SenderIdentity, SystemRtsFirstDecision, TrustedConsignmentRts, decide_envelope_with_origin,
};
use auction_domain::consignment::{
    EnvelopeCapabilities, LegacyAuctionOwner, OriginalMailKey, ReservationBinding,
    is_consign_subject, is_system_rts,
};
use auction_time::Timestamp;

use crate::ports::consignment::{ConsignmentError, DecideEnvelopeCommand, EnvelopeReceipt};
use crate::ports::mail::MailMessage;
use crate::ports::settlement::system_returned_settlement_obligation_id;
use crate::services::consignment::DepositCommandService;

/// 非寄售输入的安全分类；调用方必须继续原有路由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsignmentNotApplicable {
    /// 主题既不是 `consign`，也不是待判的系统 RTS。
    NotConsignmentSubject,
    /// 观察已带旧拍卖 owner；原 owner 必须继续处理。
    LegacyAuctionOwner(LegacyAuctionOwner),
    /// 系统发件人与规范主题已足以归入旧拍卖退款/卖款案件。
    IdentifiableLegacySettlementReturn,
}

/// 纯分类计划：不打开事务、不写观察或决定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsignmentMailPlan {
    /// 与寄售无关，或已明确属于旧拍卖直达。
    NotApplicable(ConsignmentNotApplicable),
    /// 保留原定位稍后重读，不写终局。
    Pending(PendingReason),
    /// 已有最终决定，调用方只推进前缀并恢复原动作。
    Recovered(EnvelopeReceipt),
    /// 首次寄售决定；存储须在同一事务内写观察、决定与前缀。
    First(Box<DecideEnvelopeCommand>),
}

/// 分类入口的全部输入。
///
/// `observation` 是适配器绑定观察经 poll 编排补齐卖家、历史，以及读装备页后的可交易性与受保护
/// 凭证引用后的领域观察；`reservations` 是调用方在锁内预读的预约集合。存储仍须在 `decide_envelope` 的
/// Serializable 事务内重新锁定并核对同一集合。
pub struct ConsignmentMailInput<'a> {
    /// 已通过既有 MoogleMail 边界校验的入站信；本模块只读取主题、发件人与世界。
    pub message: &'a MailMessage,
    /// 认证 Bot UID、世界与规范 MID；无法建立认证 UID 时为空。
    pub mail_key: Option<OriginalMailKey>,
    /// 适配器绑定的原始观察，`observation_id` 必须是本次真实观察身份。
    pub observation: EnvelopeObservation,
    pub reservations: Vec<ReservationBinding>,
    /// 发件人对应的唯一卖家。
    pub envelope_seller_user_id: Option<UserId>,
    /// 当前世界已签收的收件能力；取得验证器未签收时为 false。
    pub capabilities: EnvelopeCapabilities,
    /// 临时限流、战斗或读不到详情。
    pub read_failure: bool,
    /// 已已读回的首次决定；存在时只恢复，不写第二份。
    pub existing_decision: Option<EnvelopeReceipt>,
    /// 锁外预读时钟；存储会在锁内重算。
    pub now: Timestamp,
    /// 装备页证据的读取结论；随命令交给存储锁内复判。
    pub equipment_evidence: EquipmentEvidence,
}

/// 寄售来信分类用例：纯规划，不持有端口。
pub struct ConsignmentMailService;

impl ConsignmentMailService {
    /// 纯分类实例；poll 的首次决定由
    /// [`PollEnvelopeStore`](crate::ports::consignment::deposit::PollEnvelopeStore) 在同一事务内提交。
    pub const fn planner() -> Self {
        Self
    }

    /// 带寄售来源的纯分类：`origin` 是 poll 预读按 RTS 线索定位的原轮
    /// （[`EnvelopePreflight::consignment_rts`](crate::ports::consignment::EnvelopePreflight::consignment_rts)）。
    ///
    /// 来源只用于定位：只有领域判为“疑似系统 RTS”隔离、且系统退件首判策略允许时才改交退件接管，
    /// 接管写端在锁内按持久派发事实复判，复判不成立仍整封隔离（不变量 6）。当前策略
    /// （[`SystemRtsFirstDecision::CURRENT`]）下首判一律隔离，接管只经 Admin 隔离解除。
    /// 旧拍卖直达不产生寄售命令；已有决定只恢复，不另定处置。
    pub async fn plan_with_origin(
        &self,
        input: ConsignmentMailInput<'_>,
        origin: Option<TrustedConsignmentRts>,
    ) -> Result<ConsignmentMailPlan, ConsignmentError> {
        // 与存储锁内复判传同一个领域常量；两处不一致会让拟定与复判不符。
        Self::plan_under(input, origin, SystemRtsFirstDecision::CURRENT)
    }

    fn plan_under(
        input: ConsignmentMailInput<'_>,
        origin: Option<TrustedConsignmentRts>,
        policy: SystemRtsFirstDecision,
    ) -> Result<ConsignmentMailPlan, ConsignmentError> {
        let ConsignmentMailInput {
            message,
            mail_key,
            mut observation,
            reservations,
            envelope_seller_user_id,
            capabilities,
            read_failure,
            existing_decision,
            now,
            equipment_evidence,
        } = input;
        if message.validate().is_err() {
            return Err(ConsignmentError::InvalidDepositRequest);
        }
        // 先按 K 恢复已有决定；已有最终决定只恢复原动作，不因重读另定处置。
        if let Some(receipt) = existing_decision {
            if receipt.validate_shape().is_err() {
                return Err(ConsignmentError::Unavailable);
            }
            return Ok(ConsignmentMailPlan::Recovered(receipt));
        }

        // 旧拍卖直达不以共享原信键为前提。可识别的原 owner 与规范结算退件主题
        // 必须先返回“不适用”，不能因为寄售入口而写任何寄售命令。
        if let Some(owner) = observation.legacy_auction_owner {
            return Ok(ConsignmentMailPlan::NotApplicable(
                ConsignmentNotApplicable::LegacyAuctionOwner(owner),
            ));
        }
        if system_returned_settlement_obligation_id(&message.sender, &message.subject).is_some() {
            return Ok(ConsignmentMailPlan::NotApplicable(
                ConsignmentNotApplicable::IdentifiableLegacySettlementReturn,
            ));
        }
        let suspected_rts =
            observation.system_rts || is_system_rts(&message.sender, &message.subject);
        if suspected_rts {
            // 不变量 6：列表主题与详情不一致时也只进共享隔离，不降级成普通寄件决定。
            observation.system_rts = true;
        }
        if !is_consign_subject(&message.subject)
            && !observation.subject_is_consign
            && !suspected_rts
        {
            return Ok(ConsignmentMailPlan::NotApplicable(
                ConsignmentNotApplicable::NotConsignmentSubject,
            ));
        }
        if let Some(key) = mail_key.as_ref()
            && key.world().as_str() != message.world_id
        {
            // 认证世界与入站邮箱世界不符时不能把“空信”或“接受”写进错误世界；
            // 保守地按身份未证进入隔离，仍由拍卖路由先行完成。
            observation.sender_identity = SenderIdentity::Unverified;
        }

        let facts = LockedEnvelopeFacts {
            mail_key,
            observation,
            reservations,
            envelope_seller_user_id,
            capabilities,
            read_failure,
            already_decided: false,
            now,
            equipment_evidence,
        };
        match decide_envelope_with_origin(&facts, origin, policy) {
            EnvelopeRoute::LegacyAuction(owner) => Ok(ConsignmentMailPlan::NotApplicable(
                ConsignmentNotApplicable::LegacyAuctionOwner(owner),
            )),
            EnvelopeRoute::Pending(reason) => Ok(ConsignmentMailPlan::Pending(reason)),
            EnvelopeRoute::Consignment(decision) => {
                let command = DepositCommandService::prepare_decide_envelope(facts, decision)?;
                Ok(ConsignmentMailPlan::First(Box::new(command)))
            }
        }
    }
}

#[cfg(test)]
mod tests {

    use auction_domain::UserId;
    use auction_domain::World;
    use auction_domain::consignment::deposit::{
        EnvelopeCapabilities, EnvelopeDecision, EnvelopeItemKind, EnvelopeItemObservation,
        EnvelopeObservation, EquipmentEvidence, PendingReason, QuarantineReason,
        ReservationBinding, ReservationState, SystemRtsFirstDecision, TrustedConsignmentRts,
    };
    use auction_domain::consignment::{
        LegacyAuctionOwner, ListingEquipmentIdentity, ListingVersion, OriginalMailKey,
    };
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        ConsignmentMailInput, ConsignmentMailPlan, ConsignmentMailService, ConsignmentNotApplicable,
    };
    use crate::ports::consignment::{DecideEnvelopeCommand, EnvelopeDisposition, EnvelopeReceipt};
    use crate::ports::mail::MailMessage;
    use crate::ports::test_support::block_on;
    use crate::services::mail::observation_fixture::{body_codes, code_digest};

    const SELLER_UUID: u128 = 7;

    fn now() -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn seller() -> UserId {
        UserId::from_uuid(Uuid::from_u128(SELLER_UUID))
    }

    fn message(world: World, subject: &str, sender: &str) -> MailMessage {
        MailMessage {
            mailbox_key: format!("{}-mailbox", world.as_str()),
            external_mail_id: "100".to_owned(),
            world_id: world.as_str().to_owned(),
            received_at: now(),
            sender: sender.to_owned(),
            subject: subject.to_owned(),
            body: "test body".to_owned(),
            credits: 0,
            cod: 0,
            attachments: Vec::new(),
            other_asset_count: 0,
            returnable: true,
            claimable: true,
            content_digest: [7; 32],
        }
    }

    fn key(world: World, mid: &str) -> OriginalMailKey {
        OriginalMailKey::new("42", world, mid).expect("测试原信键")
    }

    fn observation() -> EnvelopeObservation {
        EnvelopeObservation {
            observation_id: Uuid::from_u128(90),
            parser_version: "consignment-test-parser".to_owned(),
            ..crate::services::mail::observation_fixture::observation()
        }
    }

    /// 一件装备的整封观察。
    fn holding(world: World, eid: &str) -> EnvelopeObservation {
        EnvelopeObservation {
            asset_count: Some(1),
            body_codes: body_codes(&[1]),
            items: vec![EnvelopeItemObservation {
                ordinal: 1,
                kind: EnvelopeItemKind::Equipment,
                display_name: Some(format!("Fake Gear {eid}")),
                raw_eid: Some(eid.to_owned()),
                canonical_eid: Some(eid.to_owned()),
                amount: None,
                world: Some(world),
                seller_user_id: Some(seller()),
                tradeable: true,
                history_ok: true,
                protected_ref: Some(Uuid::from_u128(1_001)),
            }],
            ..observation()
        }
    }

    fn binding(world: World, eid: &str) -> ReservationBinding {
        ReservationBinding {
            reservation_id: Uuid::from_u128(500),
            generation: 7,
            listing_id: Uuid::from_u128(1),
            listing_version: ListingVersion::new(1).expect("测试版本"),
            seller_user_id: seller(),
            equipment: ListingEquipmentIdentity::new(world.as_str(), eid).expect("测试装备身份"),
            expires_at: now() + auction_time::Duration::hours(1),
            state: ReservationState::Active,
            token_digest: code_digest(1),
        }
    }

    fn input<'a>(
        message: &'a MailMessage,
        mail_key: Option<OriginalMailKey>,
        observation: EnvelopeObservation,
    ) -> ConsignmentMailInput<'a> {
        ConsignmentMailInput {
            message,
            mail_key,
            observation,
            reservations: Vec::new(),
            envelope_seller_user_id: Some(seller()),
            capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready: true },
            read_failure: false,
            existing_decision: None,
            now: now(),
            equipment_evidence: EquipmentEvidence::Read,
        }
    }

    fn plan(input: ConsignmentMailInput<'_>) -> ConsignmentMailPlan {
        block_on(ConsignmentMailService::planner().plan_with_origin(input, None)).expect("规划")
    }

    fn first(plan: ConsignmentMailPlan) -> DecideEnvelopeCommand {
        let ConsignmentMailPlan::First(command) = plan else {
            panic!("应首次寄售决定：{plan:?}");
        };
        *command
    }

    #[test]
    fn two_world_observations_plan_accept_return_archive_quarantine_and_pending() {
        for world in [World::Main, World::Isekai] {
            let mail = message(world, "consign", "Seller");
            let accepted = first(plan(ConsignmentMailInput {
                reservations: vec![binding(world, "42")],
                ..input(&mail, Some(key(world, "100")), holding(world, "42"))
            }));
            assert_eq!(accepted.mail_key, key(world, "100"));
            let EnvelopeDecision::Accept(items) = accepted.decision else {
                panic!("{world:?} 应整封接受：{:?}", accepted.decision);
            };
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].reservation_id, binding(world, "42").reservation_id);

            let returned = first(plan(input(&mail, Some(key(world, "101")), holding(world, "99"))));
            assert!(
                matches!(returned.decision, EnvelopeDecision::Return(_)),
                "{world:?} 无预约的装备应整封退回：{:?}",
                returned.decision
            );
            let empty = first(plan(input(&mail, Some(key(world, "102")), observation())));
            assert_eq!(empty.decision, EnvelopeDecision::ArchiveEmpty, "{world:?}");
            let duplicated =
                EnvelopeObservation { duplicate_raw_eid: true, ..holding(world, "44") };
            let quarantined = first(plan(input(&mail, Some(key(world, "103")), duplicated)));
            assert_eq!(
                quarantined.decision,
                EnvelopeDecision::Quarantine(QuarantineReason::DuplicateRawEid),
                "{world:?}"
            );

            let unreadable = plan(ConsignmentMailInput {
                read_failure: true,
                ..input(&mail, Some(key(world, "104")), observation())
            });
            assert_eq!(
                unreadable,
                ConsignmentMailPlan::Pending(PendingReason::TransientReadFailure)
            );
            let unauthenticated = plan(input(&mail, None, observation()));
            assert_eq!(
                unauthenticated,
                ConsignmentMailPlan::Pending(PendingReason::MissingAuthenticatedUid)
            );
        }
    }

    /// 不变量 6：旧拍卖直达（投稿续办、可识别旧退款、观察上的原 owner）只返回“不适用”，不产生任何
    /// 寄售命令；原 owner 先于“可识别旧退款”。
    #[test]
    fn legacy_direct_mail_is_not_applicable_and_creates_no_command() {
        let world = World::Main;
        let refund = format!("[RTS] Auction buyer refund [{}]", Uuid::from_u128(77));
        let buyer_refund = EnvelopeObservation {
            legacy_auction_owner: Some(LegacyAuctionOwner::BuyerRefund),
            ..observation()
        };
        let cases = [
            (
                "投稿续办",
                message(world, "auction", "Seller"),
                None,
                EnvelopeObservation { subject_is_consign: false, ..observation() },
                ConsignmentNotApplicable::NotConsignmentSubject,
            ),
            (
                // 旧退款即使无法唯一映射 Bot UID，也不得进入寄售入口。
                "可识别旧退款",
                message(world, &refund, "MoogleMail"),
                None,
                EnvelopeObservation {
                    subject_is_consign: false,
                    system_rts: true,
                    ..observation()
                },
                ConsignmentNotApplicable::IdentifiableLegacySettlementReturn,
            ),
            (
                "原 owner",
                message(world, "consign", "Seller"),
                Some(key(world, "106")),
                buyer_refund.clone(),
                ConsignmentNotApplicable::LegacyAuctionOwner(LegacyAuctionOwner::BuyerRefund),
            ),
            (
                "原 owner 先于可识别旧退款",
                message(world, &refund, "MoogleMail"),
                Some(key(world, "110")),
                buyer_refund,
                ConsignmentNotApplicable::LegacyAuctionOwner(LegacyAuctionOwner::BuyerRefund),
            ),
        ];
        for (label, mail, mail_key, observed, expected) in cases {
            assert_eq!(
                plan(input(&mail, mail_key, observed)),
                ConsignmentMailPlan::NotApplicable(expected),
                "{label}"
            );
        }
    }

    /// 不变量 6：疑似系统 RTS 只进共享隔离；预读定位到寄售原轮时才改交退件接管。
    #[test]
    fn suspected_rts_quarantines_and_a_located_origin_hands_over_to_return_acquisition() {
        let world = World::Main;
        for (subject, observation_system_rts) in [
            ("[RTS] unknown system subject", false),
            ("[rts] unknown system subject", false),
            ("[RTS] unknown system subject", true),
        ] {
            let mail = message(world, subject, "MoogleMail");
            let observed = EnvelopeObservation {
                subject_is_consign: false,
                system_rts: observation_system_rts,
                ..observation()
            };
            let command = first(plan(input(&mail, Some(key(world, "107")), observed)));
            assert_eq!(
                command.decision,
                EnvelopeDecision::Quarantine(QuarantineReason::SuspectedSystemRts),
                "{subject} / {observation_system_rts}"
            );
        }

        let mail = message(world, "[RTS] unknown system subject", "MoogleMail");
        let origin = TrustedConsignmentRts { obligation_id: Uuid::from_u128(2), original_round: 1 };
        let observed = EnvelopeObservation { subject_is_consign: false, ..observation() };
        // 策略允许首判接管时，定位到来源的系统退件改交退件接管。
        let located = ConsignmentMailService::plan_under(
            input(&mail, Some(key(world, "107")), observed.clone()),
            Some(origin),
            SystemRtsFirstDecision::Acquire,
        )
        .expect("规划");
        assert_eq!(first(located).decision, EnvelopeDecision::AcquireReturn(origin));
        // 当前生效的策略（人工触发）：定位到来源也仍隔离为疑似系统 RTS，接管只经 Admin 隔离解除。
        let manual = block_on(
            ConsignmentMailService::planner()
                .plan_with_origin(input(&mail, Some(key(world, "107")), observed), Some(origin)),
        )
        .expect("规划");
        assert_eq!(
            first(manual).decision,
            EnvelopeDecision::Quarantine(QuarantineReason::SuspectedSystemRts)
        );
    }

    #[test]
    fn accept_requires_signed_take_readiness() {
        let world = World::Main;
        let mail = message(world, "consign", "Seller");
        for (takeable, take_ready) in [(Some(true), false), (Some(false), true), (None, true)] {
            let command = first(plan(ConsignmentMailInput {
                reservations: vec![binding(world, "42")],
                capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready },
                ..input(
                    &mail,
                    Some(key(world, "108")),
                    EnvelopeObservation { takeable, ..holding(world, "42") },
                )
            }));
            assert_eq!(
                command.decision,
                EnvelopeDecision::Quarantine(QuarantineReason::TakeUnproven),
                "{takeable:?} / {take_ready}"
            );
        }
    }

    /// 正文预约码不匹配或未证明时，整封规划为 Return。
    #[test]
    fn wrong_body_code_plans_a_whole_return() {
        let world = World::Main;
        let mail = message(world, "consign", "Seller");
        for body_codes in [body_codes(&[2]), None] {
            let command = first(plan(ConsignmentMailInput {
                reservations: vec![binding(world, "42")],
                ..input(
                    &mail,
                    Some(key(world, "107")),
                    EnvelopeObservation { body_codes, ..holding(world, "42") },
                )
            }));
            assert!(
                matches!(command.decision, EnvelopeDecision::Return(_)),
                "{:?}",
                command.decision
            );
        }
    }

    /// 不变量 1：同一 K 的命令 ID 只由 K 派生，同一事实得到同一摘要（存储账本重放原回执），新证据只改
    /// 摘要（同 ID 冲突，不写第二份终局）；已有决定只恢复，不另定处置。
    #[test]
    fn same_key_keeps_one_command_id_and_an_existing_decision_only_recovers() {
        let world = World::Main;
        let mail = message(world, "consign", "Seller");
        let quarantined = EnvelopeObservation { unknown_attachment: true, ..holding(world, "42") };
        let original = first(plan(input(&mail, Some(key(world, "109")), quarantined.clone())));
        assert_eq!(first(plan(input(&mail, Some(key(world, "109")), quarantined))), original);

        let changed = first(plan(input(&mail, Some(key(world, "109")), holding(world, "42"))));
        assert_eq!(changed.command_id, original.command_id);
        assert_ne!(changed.request_hash, original.request_hash);

        let receipt = EnvelopeReceipt::new(
            original.command_id,
            EnvelopeDisposition::ReturnDecided,
            Uuid::from_u128(600),
        );
        let recovered = plan(ConsignmentMailInput {
            existing_decision: Some(receipt.clone()),
            ..input(&mail, Some(key(world, "109")), holding(world, "42"))
        });
        assert_eq!(recovered, ConsignmentMailPlan::Recovered(receipt));
    }
}
