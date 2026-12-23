//! 退件接管：按 RTS 的 K 建唯一 intake 的判定。

use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use super::leg::ReturnLeg;
use crate::consignment::dispatch::AttemptKey;
use crate::delivery::OriginalMailKey;
use crate::{World, legacy_natural_key_uuid};

const RETURN_INTAKE_NAMESPACE: &str = "consignment.return-intake.v1";

/// 接管 ID：按 RTS 的 K 全来源唯一（`k UNIQUE`）；字节冻结。
pub fn return_intake_id(k: &OriginalMailKey) -> Uuid {
    legacy_natural_key_uuid(
        RETURN_INTAKE_NAMESPACE,
        &[
            k.authenticated_bot_uid().as_bytes(),
            k.world().as_str().as_bytes(),
            k.external_mid().as_bytes(),
        ],
    )
}

/// 一次接管绑定的全部事实；与原信最终处置、唯一 Take work、返回事实同事务写入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnIntakeFacts {
    /// RTS 的稳定原信键。
    pub k: OriginalMailKey,
    pub contract_id: Uuid,
    pub obligation_id: Uuid,
    pub original_round: u32,
    /// 原发送 attempt 与 fence。
    pub original_attempt: AttemptKey,
    /// 原发送的 Sent MID。
    pub sent_mid: String,
    /// 可信 RTS 的观察 ID。
    pub rts_observation_id: Uuid,
    /// RTS 发生时间。
    pub rts_returned_at: Timestamp,
    pub leg: ReturnLeg,
    /// 冻结的退件清单摘要。
    pub frozen_manifest_digest: [u8; 32],
    pub session_id: Uuid,
}

/// 由原发送身份得出的 RTS 来源；不明时为空，只能隔离。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtsOrigin {
    pub contract_id: Uuid,
    pub obligation_id: Uuid,
    pub original_round: u32,
    /// 原发送 attempt 与 fence。
    pub original_attempt: AttemptKey,
    /// 原发送的认证 Bot UID。
    pub bot_uid: String,
    pub world: World,
    /// 原发送的 Sent MID。
    pub sent_mid: String,
    pub sent_at: Timestamp,
    pub leg: ReturnLeg,
    /// 原发送冻结的退件清单摘要。
    pub frozen_manifest_digest: [u8; 32],
    pub session_id: Uuid,
    /// 存储逐项比对持久事实得出的来源证明；哪些必须为真由领域决定。
    pub source_proof: RtsSourceProof,
}

/// “这封 RTS 就是本轮寄出的那一封”的逐项内容证明。
///
/// 每一项都是存储在接管事务内、对持久事实做相等比较的结果；任一事实读不出即为假。
/// 保护不变量 6：证明强度不低于拍卖结算退件（派发引用、原收件人、原正文、主题），另加
/// “收件人就是本世界 Bot”与“观察满足 Take 的页面前提”，使一开始就不符的信停在隔离，
/// 而不是成为没有重排出口的 Take 工作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtsSourceProof {
    /// 正文末行的派发引用存在、是规范 UUID 文本且等于该轮的轮 ID。
    pub reference_matches: bool,
    /// 退回后缀写明的原收件人等于发送尝试冻结的收件人。
    pub recipient_matches: bool,
    /// 原正文摘要等于该轮冻结的正文摘要。
    pub body_matches: bool,
    /// 主题摘要等于“系统退件前缀 + 该轮冻结主题”的摘要。
    pub subject_matches: bool,
    /// 观察的收件人等于该观察所属证据会话的 Bot 显示名。
    pub recipient_is_bot: bool,
    /// 观察明确可 Take，列表与详情一致，且没有未知、重复或有歧义的附件。
    pub observation_takeable: bool,
}

impl RtsSourceProof {
    /// 全部证明项成立。
    pub fn all(&self) -> bool {
        self.reference_matches
            && self.recipient_matches
            && self.body_matches
            && self.subject_matches
            && self.recipient_is_bot
            && self.observation_takeable
    }
}

/// 同一 K 已存在的接管。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingIntake {
    pub contract_id: Uuid,
    pub obligation_id: Uuid,
    pub original_round: u32,
    /// 原发送 attempt 与 fence。
    pub original_attempt: AttemptKey,
    /// 原发送的 Sent MID。
    pub sent_mid: String,
    pub leg: ReturnLeg,
    /// 冻结的退件清单摘要。
    pub frozen_manifest_digest: [u8; 32],
}

/// 该 K 在原信最终处置槽里已有的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KFinalDisposition {
    None,
    /// 已是 `acquire_return`。
    AcquireReturn,
    /// 已是其他或相反的处置。
    Other,
}

/// `acquire_return` 锁内输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedAcquireFacts {
    /// RTS 的稳定原信键。
    pub k: OriginalMailKey,
    /// RTS 观察 ID。
    pub rts_observation_id: Uuid,
    /// RTS 发生时间。
    pub rts_returned_at: Timestamp,
    /// 已识别寄售来源且 RTS 可信。
    pub trusted_rts: bool,
    /// 由原发送身份得出的来源；不明为空。
    pub origin: Option<RtsOrigin>,
    /// RTS 观察到的退件清单摘要；读不出为空。
    pub observed_manifest_digest: Option<[u8; 32]>,
    /// 同 K 已有接管。
    pub existing_for_k: Option<ExistingIntake>,
    /// 同 K 的终局状态。
    pub k_final: KFinalDisposition,
    /// 同轮同腿已接了另一个 K。
    pub same_leg_other_k: Option<OriginalMailKey>,
}

/// 只隔离、不接管的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquireQuarantine {
    /// 不是可信的寄售 RTS。
    UntrustedRts,
    /// 原身份或轮不明。
    OriginUnknown,
    /// 来源事实互相矛盾。
    OriginContradiction,
    /// 清单摘要与冻结值不符或读不出。
    ManifestMismatch,
}

/// 进入冲突案的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquireConflict {
    /// 另一封不同 MID 的信主张已被接管的同一轮同一腿。
    SameLegSecondMid,
    /// 同 K 重复到达但事实不同。
    IntakeFactsDiffer,
    /// K 已有相反或不同的最终处置。
    OppositeDisposition,
    /// 终局槽与 intake 的存在性互相矛盾（有 intake 无终局，或有终局无 intake）。
    InconsistentFinal,
}

/// 接管判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquirePlan {
    /// 同事务建 intake、Take work、终局与返回事实。
    Acquire(Box<ReturnIntakeFacts>),
    /// 同 K 同事实重放，不新增任何行。
    Replay,
    /// 只隔离，零资产动作。
    Quarantine(AcquireQuarantine),
    /// 冲突案，零资产动作。
    Conflict(AcquireConflict),
}

/// 判定一封 RTS 是否可由寄售接管。
///
/// 保护不变量 4、6：只有事实全部一致才 `Acquire`；任何矛盾都不接管，也不静默修正。
/// 顺序：终局与 intake 自洽 → 同 K 重放 → 可信性 → 来源已知 → MID 等于原 Sent MID →
/// 来源自洽（含逐项内容证明）→ 清单 → 同腿唯一。
/// MoogleMail 退回时沿用原邮件的 MID，所以 MID 不同的信在任何情况下都不接管：同腿已被别的 K
/// 接管时记冲突案，否则只隔离。
/// 重放比对合同、义务、轮、attempt、Sent MID、腿与冻结清单摘要；RTS 观察 ID 每次到达都可能
/// 不同，不属于“同一接管”的事实，不参与比对。
pub fn decide_acquire_return(facts: &LockedAcquireFacts) -> AcquirePlan {
    match (&facts.existing_for_k, facts.k_final) {
        (_, KFinalDisposition::Other) => {
            return AcquirePlan::Conflict(AcquireConflict::OppositeDisposition);
        }
        // 终局是 acquire_return 却没有 intake，或有 intake 却没有终局：矛盾事实，失败关闭。
        (None, KFinalDisposition::AcquireReturn) | (Some(_), KFinalDisposition::None) => {
            return AcquirePlan::Conflict(AcquireConflict::InconsistentFinal);
        }
        _ => {}
    }
    if let Some(existing) = &facts.existing_for_k {
        let same = facts.origin.as_ref().is_some_and(|origin| {
            origin.contract_id == existing.contract_id
                && origin.obligation_id == existing.obligation_id
                && origin.original_round == existing.original_round
                && origin.original_attempt == existing.original_attempt
                && origin.sent_mid == existing.sent_mid
                && origin.leg == existing.leg
                && origin.frozen_manifest_digest == existing.frozen_manifest_digest
        });
        if !same {
            return AcquirePlan::Conflict(AcquireConflict::IntakeFactsDiffer);
        }
        // 重放不新建任何事实，但本次到达的 RTS 仍是新的观察：必须与接管时同样可信、
        // 来源自洽且清单匹配，不能把矛盾观察静默当成成功重放。
        if !facts.trusted_rts {
            return AcquirePlan::Quarantine(AcquireQuarantine::UntrustedRts);
        }
        let Some(origin) = &facts.origin else {
            return AcquirePlan::Quarantine(AcquireQuarantine::OriginUnknown);
        };
        if !origin_self_consistent(origin, &facts.k, facts.rts_returned_at) {
            return AcquirePlan::Quarantine(AcquireQuarantine::OriginContradiction);
        }
        if facts.observed_manifest_digest != Some(origin.frozen_manifest_digest) {
            return AcquirePlan::Quarantine(AcquireQuarantine::ManifestMismatch);
        }
        return AcquirePlan::Replay;
    }
    if !facts.trusted_rts {
        return AcquirePlan::Quarantine(AcquireQuarantine::UntrustedRts);
    }
    let Some(origin) = &facts.origin else {
        return AcquirePlan::Quarantine(AcquireQuarantine::OriginUnknown);
    };
    let leg_taken_by_other_k =
        facts.same_leg_other_k.as_ref().is_some_and(|other| other != &facts.k);
    if origin.sent_mid != facts.k.external_mid() {
        // 不是原发送那一封：永不接管。同腿已有接管时留下冲突案供核对，否则只隔离。
        return if leg_taken_by_other_k {
            AcquirePlan::Conflict(AcquireConflict::SameLegSecondMid)
        } else {
            AcquirePlan::Quarantine(AcquireQuarantine::OriginContradiction)
        };
    }
    if !origin_self_consistent(origin, &facts.k, facts.rts_returned_at) {
        return AcquirePlan::Quarantine(AcquireQuarantine::OriginContradiction);
    }
    if facts.observed_manifest_digest != Some(origin.frozen_manifest_digest) {
        return AcquirePlan::Quarantine(AcquireQuarantine::ManifestMismatch);
    }
    // 同 MID 之下同腿仍被别的 K 占用只可能来自矛盾存量；防御性失败关闭（库里由同腿唯一键兜底）。
    if leg_taken_by_other_k {
        return AcquirePlan::Conflict(AcquireConflict::SameLegSecondMid);
    }
    AcquirePlan::Acquire(Box::new(ReturnIntakeFacts {
        k: facts.k.clone(),
        contract_id: origin.contract_id,
        obligation_id: origin.obligation_id,
        original_round: origin.original_round,
        original_attempt: origin.original_attempt,
        sent_mid: origin.sent_mid.clone(),
        rts_observation_id: facts.rts_observation_id,
        rts_returned_at: facts.rts_returned_at,
        leg: origin.leg,
        frozen_manifest_digest: origin.frozen_manifest_digest,
        session_id: origin.session_id,
    }))
}

/// 被接管的 K 必须就是原发送那一封：MoogleMail 退回时沿用原邮件的 MID，所以 K 的 MID 等于
/// 本轮唯一 Sent 绑定的 MID；世界、Bot 与时间先后必须自洽，内容证明逐项成立。
///
/// 保护不变量 4、6：任何一项不成立都不接管，也不静默修正。
///
/// 列表时间仅精确到 UTC 分钟，同一分钟内发送后即时触发的系统 `[RTS]` 会携带该分钟起点，
/// 因此把 `origin.sent_at` 向下对齐到分钟起点后再比较（与 Sent 列表匹配围栏同口径）。
fn origin_self_consistent(origin: &RtsOrigin, k: &OriginalMailKey, returned_at: Timestamp) -> bool {
    let sent_minute = origin.sent_at.duration_trunc(Duration::minutes(1)).unwrap_or(origin.sent_at);
    origin.original_round != 0
        && origin.sent_mid == k.external_mid()
        && origin.world == k.world()
        && origin.bot_uid == k.authenticated_bot_uid()
        && returned_at >= sent_minute
        && origin.source_proof.all()
}

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        AcquireConflict, AcquirePlan, AcquireQuarantine, AttemptKey, ExistingIntake,
        KFinalDisposition, LockedAcquireFacts, OriginalMailKey, ReturnLeg, RtsOrigin,
        RtsSourceProof, World, decide_acquire_return,
    };

    const PROVEN: RtsSourceProof = RtsSourceProof {
        reference_matches: true,
        recipient_matches: true,
        body_matches: true,
        subject_matches: true,
        recipient_is_bot: true,
        observation_takeable: true,
    };

    fn key(mid: &str) -> OriginalMailKey {
        OriginalMailKey::new("12345", World::Main, mid).expect("规范原信键")
    }

    fn locked(k_final: KFinalDisposition, existing: Option<ExistingIntake>) -> LockedAcquireFacts {
        LockedAcquireFacts {
            k: key("600"),
            rts_observation_id: Uuid::from_u128(1),
            rts_returned_at: Timestamp::UNIX_EPOCH,
            trusted_rts: true,
            origin: None,
            observed_manifest_digest: None,
            existing_for_k: existing,
            k_final,
            same_leg_other_k: None,
        }
    }

    /// K 已有其他终局：无论有无 intake、来源是否可信，都是 `OppositeDisposition`，不接管、不隔离。
    #[test]
    fn a_k_with_another_final_disposition_conflicts() {
        let existing = ExistingIntake {
            contract_id: Uuid::from_u128(2),
            obligation_id: Uuid::from_u128(3),
            original_round: 1,
            original_attempt: AttemptKey { delivery_id: Uuid::from_u128(4), fence: 1 },
            sent_mid: "900".to_owned(),
            leg: ReturnLeg::CashRefund,
            frozen_manifest_digest: [7; 32],
        };
        for existing in [None, Some(existing)] {
            assert_eq!(
                decide_acquire_return(&locked(KFinalDisposition::Other, existing)),
                AcquirePlan::Conflict(AcquireConflict::OppositeDisposition)
            );
        }
    }

    /// 终局与 intake 的存在性互相矛盾失败关闭，没有终局的 K 才继续往下判。
    #[test]
    fn final_slot_and_intake_must_agree() {
        assert_eq!(
            decide_acquire_return(&locked(KFinalDisposition::AcquireReturn, None)),
            AcquirePlan::Conflict(AcquireConflict::InconsistentFinal)
        );
        assert_eq!(
            decide_acquire_return(&locked(KFinalDisposition::None, None)),
            AcquirePlan::Quarantine(AcquireQuarantine::OriginUnknown)
        );
    }

    /// 同分钟即时 `[RTS]`：列表退件时间精确到分钟起点，不能因发送发生在同一分钟的后续秒而被误判早于原信。
    #[test]
    fn same_minute_immediate_rts_is_accepted() {
        let mut facts = locked(KFinalDisposition::None, None);
        let returned_at = Timestamp::from_ymd_hms(2026, 11, 4, 12, 34, 0).expect("分钟起点");
        let sent_at = Timestamp::from_ymd_hms(2026, 11, 4, 12, 34, 45).expect("同分钟后续秒");
        let digest = [0x55; 32];
        facts.rts_returned_at = returned_at;
        facts.observed_manifest_digest = Some(digest);
        facts.origin = Some(RtsOrigin {
            contract_id: Uuid::from_u128(10),
            obligation_id: Uuid::from_u128(11),
            original_round: 1,
            original_attempt: AttemptKey { delivery_id: Uuid::from_u128(12), fence: 1 },
            bot_uid: "12345".to_owned(),
            world: World::Main,
            sent_mid: "600".to_owned(),
            sent_at,
            leg: ReturnLeg::CashRefund,
            frozen_manifest_digest: digest,
            session_id: Uuid::from_u128(13),
            source_proof: PROVEN,
        });
        assert!(matches!(decide_acquire_return(&facts), AcquirePlan::Acquire(_)));

        // 严格早于发送所在分钟的退件仍必须拒绝为 OriginContradiction。
        let earlier = Timestamp::from_ymd_hms(2026, 11, 4, 12, 33, 0).expect("前一分钟");
        facts.rts_returned_at = earlier;
        assert_eq!(
            decide_acquire_return(&facts),
            AcquirePlan::Quarantine(AcquireQuarantine::OriginContradiction)
        );
    }
    fn proven_facts() -> LockedAcquireFacts {
        let mut facts = locked(KFinalDisposition::None, None);
        let digest = [0x55; 32];
        facts.observed_manifest_digest = Some(digest);
        facts.origin = Some(RtsOrigin {
            contract_id: Uuid::from_u128(10),
            obligation_id: Uuid::from_u128(11),
            original_round: 1,
            original_attempt: AttemptKey { delivery_id: Uuid::from_u128(12), fence: 1 },
            bot_uid: "12345".to_owned(),
            world: World::Main,
            sent_mid: "600".to_owned(),
            sent_at: Timestamp::UNIX_EPOCH,
            leg: ReturnLeg::Original,
            frozen_manifest_digest: digest,
            session_id: Uuid::from_u128(13),
            source_proof: PROVEN,
        });
        facts
    }

    /// 同 MID 且六项来源证明全真才接管；逐项置假都只隔离为来源矛盾。
    #[test]
    fn same_mid_with_every_source_proof_acquires_and_each_missing_proof_quarantines() {
        let AcquirePlan::Acquire(intake) = decide_acquire_return(&proven_facts()) else {
            panic!("同 MID 且证明全真应接管");
        };
        assert_eq!((intake.k.external_mid(), intake.sent_mid.as_str()), ("600", "600"));
        let weaken: [fn(&mut RtsSourceProof); 6] = [
            |proof| proof.reference_matches = false,
            |proof| proof.recipient_matches = false,
            |proof| proof.body_matches = false,
            |proof| proof.subject_matches = false,
            |proof| proof.recipient_is_bot = false,
            |proof| proof.observation_takeable = false,
        ];
        for weaken in weaken {
            let mut facts = proven_facts();
            if let Some(origin) = &mut facts.origin {
                weaken(&mut origin.source_proof);
            }
            assert_eq!(
                decide_acquire_return(&facts),
                AcquirePlan::Quarantine(AcquireQuarantine::OriginContradiction)
            );
        }
    }

    /// 不同 MID 的信永不接管：同腿已被别的 K 接管时记冲突案，否则只隔离。
    #[test]
    fn a_different_mid_never_acquires() {
        let mut facts = proven_facts();
        facts.k = key("601");
        assert_eq!(
            decide_acquire_return(&facts),
            AcquirePlan::Quarantine(AcquireQuarantine::OriginContradiction)
        );
        facts.same_leg_other_k = Some(key("600"));
        assert_eq!(
            decide_acquire_return(&facts),
            AcquirePlan::Conflict(AcquireConflict::SameLegSecondMid)
        );
        // 防御分支：同 MID、其余全真，但同腿被别的 K 占着。
        let mut defended = proven_facts();
        defended.same_leg_other_k = Some(key("601"));
        assert_eq!(
            decide_acquire_return(&defended),
            AcquirePlan::Conflict(AcquireConflict::SameLegSecondMid)
        );
    }

    /// 同 K 重放：事实相同为重放；事实不同冲突；清单不符或观察不可 Take 只隔离、不动既有行。
    #[test]
    fn same_k_replay_still_checks_the_new_observation() {
        let mut facts = proven_facts();
        let origin = facts.origin.clone().expect("来源");
        facts.k_final = KFinalDisposition::AcquireReturn;
        facts.existing_for_k = Some(ExistingIntake {
            contract_id: origin.contract_id,
            obligation_id: origin.obligation_id,
            original_round: origin.original_round,
            original_attempt: origin.original_attempt,
            sent_mid: origin.sent_mid.clone(),
            leg: origin.leg,
            frozen_manifest_digest: origin.frozen_manifest_digest,
        });
        assert_eq!(decide_acquire_return(&facts), AcquirePlan::Replay);

        let mut differs = facts.clone();
        if let Some(origin) = &mut differs.origin {
            origin.leg = ReturnLeg::CashRefund;
        }
        assert_eq!(
            decide_acquire_return(&differs),
            AcquirePlan::Conflict(AcquireConflict::IntakeFactsDiffer)
        );

        let mut manifest = facts.clone();
        manifest.observed_manifest_digest = None;
        assert_eq!(
            decide_acquire_return(&manifest),
            AcquirePlan::Quarantine(AcquireQuarantine::ManifestMismatch)
        );

        let mut taken = facts;
        if let Some(origin) = &mut taken.origin {
            origin.source_proof.observation_takeable = false;
        }
        assert_eq!(
            decide_acquire_return(&taken),
            AcquirePlan::Quarantine(AcquireQuarantine::OriginContradiction)
        );
    }
}
