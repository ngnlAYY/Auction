//! 寄售派发的只读 Sent 复核：按原 attempt 冻结的 Send 身份，在 `sending_at` 之后的 Sent 列表里找那一封
//! 邮件，供订单复核经既有证据写口补记 Sent 绑定。
//!
//! 不变量 4、6、7：本入口只读——取只读会话、扫描 Sent 摘要并读详情，不取写锁、不 POST、不改 compose；
//! 只有恰好一封详情的收件人等于冻结值（玩家名忽略 ASCII 大小写，Sent 页按账号的规范写法显示）、主题与
//! 正文摘要逐字等于冻结值、资产（Credits、COD 与附件）为冻结形状或已全部领取时才算找到；
//! 列表未覆盖到 `sending_at`、候选过多或多封相符一律“无法确定”，不补记。收件人、主题只进入本次比对，
//! 日志只记世界与固定分类码。
//!
//! Sent 列表从最新页读到早于 `sending_at` 所在分钟的行或真实末页（页数与时间预算内），
//! 不读取也不推进邮箱维护的扫描水位与检查点。

use auction_application::delivery::DeliverySendCredentialBinding;
use auction_application::mail::mail_recipient_is_list_projection;
use auction_time::Timestamp;

use super::{
    CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION, ConsignmentDispatchSent, SentRequestParts,
    evidence_digest, sent_request_digest,
};
use crate::clients::mooglemail::parser::subject_is_list_projection;
use crate::clients::mooglemail::transport::types::MoogleMailDeliveryTransport;
use crate::clients::mooglemail::{
    MoogleMailCookie, MoogleMailError, MoogleMailOperation, MoogleMailSentObservation,
    MoogleMailSentReceipt, MoogleMailWorld,
};

/// 单次复核最多读取的候选详情数；超出时不猜测，按无法确定处理。
const MAXIMUM_CANDIDATES: usize = 16;

/// 一次复核的核对目标：原 attempt 冻结的 Send 身份；`Debug` 只输出世界与时刻。
pub struct ConsignmentDispatchRecheckTarget {
    pub world: MoogleMailWorld,
    /// 起写事务冻结的 `sending_at`；只在它所在分钟及之后查找。
    pub sending_at: Timestamp,
    pub recipient: String,
    pub subject: String,
    /// 冻结正文的规范摘要。
    pub body_digest: [u8; 32],
    /// 冻结 Credits（现金轮的载体 1、卖款 S、退款 P；原件轮为 0）。
    pub credits: i64,
    pub cod: i64,
    /// 冻结附件（按文本升序）。
    pub equipment_ids: Vec<String>,
    /// 起写事务冻结的发信凭据绑定；只读复核前后，当前会话须是同一凭据的同一版本（见本模块的 `same_credential`）。
    pub credential: Option<DeliverySendCredentialBinding>,
}

auction_domain::redacted_debug!(ConsignmentDispatchRecheckTarget { world, sending_at, .. });

/// 只读观察（Sent 列表与 Sent 详情）的凭据口径：当前会话与冻结发送绑定是同一条持久凭据的同一版本，
/// 即同一个账号的同一版 Cookie；任一侧没有持久凭据身份即不符（不变量 6：失败关闭，不读）。
///
/// 不比较 `runtime_generation`：运行代次在 Worker 每次取得邮件所有权时加一，只对发送许可有意义；
/// 把它算进来，重启前起写的邮件在重启后就永远查不到、也观察不到领取。邮箱巡检的恢复门
/// （存储侧 `mailbox_sweep/recovery.rs` 的 `lock_observation`）是同一口径。起写路径的全等比较不走这里。
pub(super) fn same_credential(
    observed: Option<&DeliverySendCredentialBinding>,
    frozen: Option<&DeliverySendCredentialBinding>,
) -> bool {
    match (observed, frozen) {
        (Some(observed), Some(frozen)) => {
            observed.credential_id == frozen.credential_id
                && observed.credential_version == frozen.credential_version
        }
        _ => false,
    }
}

/// 复核结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsignmentDispatchRecheck {
    /// 恰好一封 Sent 邮件与冻结身份相符。
    Found(ConsignmentDispatchSent),
    /// 列表已覆盖到 `sending_at`，没有相符的邮件。
    NotFound,
    /// 当前会话凭据或账号归属与冻结发送绑定不符：未读取 Sent 箱，交待确认处理。
    CredentialMismatch,
    /// 读取失败、列表未覆盖、候选过多或多封相符：无法确定。
    Unavailable,
}

impl MoogleMailDeliveryTransport {
    /// 只读复核一封寄售派发是否已在 Sent 里（见模块说明）；绝不写入。
    pub async fn recheck_consignment_dispatch(
        &self,
        target: &ConsignmentDispatchRecheckTarget,
    ) -> ConsignmentDispatchRecheck {
        let world = target.world;
        let session = match self.credentials.begin_read(world, MoogleMailOperation::Sent).await {
            Ok(session) => session,
            Err(error) => {
                tracing::warn!(
                    world = world.as_str(),
                    code = error.category.as_str(),
                    "寄售派发复核取读会话失败"
                );
                return ConsignmentDispatchRecheck::Unavailable;
            }
        };
        if !same_credential(
            session.observation_credential_binding().as_ref(),
            target.credential.as_ref(),
        ) {
            tracing::warn!(
                world = world.as_str(),
                code = "recheck_credential_mismatch",
                "寄售派发复核当前会话凭据与冻结绑定不符，不读取 Sent 箱"
            );
            return ConsignmentDispatchRecheck::CredentialMismatch;
        }
        match self.find_dispatch_sent(session.cookie(), target).await {
            Ok(outcome) => match session.check_current().await {
                Ok(()) => {
                    if !same_credential(
                        session.observation_credential_binding().as_ref(),
                        target.credential.as_ref(),
                    ) {
                        tracing::warn!(
                            world = world.as_str(),
                            code = "recheck_credential_mismatch",
                            "寄售派发复核完成后会话凭据已变化，不采信本次读取"
                        );
                        ConsignmentDispatchRecheck::CredentialMismatch
                    } else {
                        outcome
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        world = world.as_str(),
                        code = error.category.as_str(),
                        "寄售派发复核会话已失效"
                    );
                    ConsignmentDispatchRecheck::Unavailable
                }
            },
            Err(error) => {
                if error.is_session_expired()
                    && let Err(invalidate) = session.invalidate_current().await
                {
                    tracing::warn!(
                        world = world.as_str(),
                        code = invalidate.category.as_str(),
                        "寄售派发复核撤销过期会话失败"
                    );
                }
                tracing::warn!(
                    world = world.as_str(),
                    code = error.category.as_str(),
                    "寄售派发复核读取失败"
                );
                ConsignmentDispatchRecheck::Unavailable
            }
        }
    }

    async fn find_dispatch_sent(
        &self,
        cookie: &MoogleMailCookie,
        target: &ConsignmentDispatchRecheckTarget,
    ) -> Result<ConsignmentDispatchRecheck, MoogleMailError> {
        let world = target.world;
        // 列表只有分钟精度：从 `sending_at` 所在分钟起读取与比较，保留整个重叠分钟。
        let floor = target.sending_at.trunc_to_minute();
        // 用独立的按时间下界读取，不用邮箱维护的水位扫描：水位会被之后的每次发信与巡检推进到
        // `sending_at` 之后，届时增量扫描不再覆盖这封信；本读取也不推进水位，不影响巡检的覆盖。
        let scanned = self.sender.read_sent_since(cookie, world, floor).await?;
        // 与应用层 `covers` 同口径：只有覆盖到 sending_at 所在分钟才能证明存在或缺失。
        let covered = scanned.complete && scanned.covered_from.is_none_or(|from| floor >= from);
        let candidates: Vec<_> = scanned
            .summaries
            .iter()
            .filter(|entry| {
                entry.sent_at >= floor
                    && subject_is_list_projection(&entry.subject, &target.subject)
                    && mail_recipient_is_list_projection(&entry.recipient, &target.recipient)
            })
            .collect();
        if candidates.len() > MAXIMUM_CANDIDATES {
            return Ok(ConsignmentDispatchRecheck::Unavailable);
        }
        let mut found = Vec::new();
        for entry in candidates {
            let observation =
                self.sender.inspect_sent(cookie, world, entry, Timestamp::now()).await?;
            if matches_target(&observation, target) {
                found.push(observation.external_mail_id);
            }
        }
        Ok(conclude(target, &found, covered))
    }
}

/// 由相符的 Sent MID 与列表覆盖情况得出结论：只有列表已覆盖到 `sending_at` 所在分钟、且恰好一封相符时
/// 才算找到；覆盖到且零封为找不到；未覆盖（即使已见到一封）或多封相符一律无法确定，不补记（不变量 4、6）。
fn conclude(
    target: &ConsignmentDispatchRecheckTarget,
    found: &[String],
    covered: bool,
) -> ConsignmentDispatchRecheck {
    if !covered {
        return ConsignmentDispatchRecheck::Unavailable;
    }
    match found {
        [sent_mid] => {
            let request = sent_request_digest(&SentRequestParts {
                recipient: &target.recipient,
                subject: &target.subject,
                body_digest: target.body_digest,
                credits: target.credits,
                cod: target.cod,
                equipment_ids: &target.equipment_ids,
            });
            ConsignmentDispatchRecheck::Found(ConsignmentDispatchSent {
                sent_mid: sent_mid.clone(),
                validator_version: CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION,
                evidence_digest: evidence_digest(target.world, sent_mid, &request),
            })
        }
        [] => ConsignmentDispatchRecheck::NotFound,
        _ => ConsignmentDispatchRecheck::Unavailable,
    }
}

/// 详情相符：主题与正文摘要逐字相同，收件人只忽略 ASCII 大小写（玩家名大小写不敏感，仅大小写不同仍是
/// 同一账号）；资产（剩余 Credits、待付 COD 与附件）仍是冻结形状，或已全部领取且回执逐项证明被领取的
/// 正是冻结金额与 EID。
fn matches_target(
    observation: &MoogleMailSentObservation,
    target: &ConsignmentDispatchRecheckTarget,
) -> bool {
    if observation.returned_notice {
        return false;
    }
    let intact = observation.remaining_credits == target.credits
        && observation.cod_pending == target.cod
        && observation.remaining_equipment_ids == target.equipment_ids;
    // 已领取时只凭回执行证明：原正文摘要、被移除的 Credits / 装备与 COD 必须逐项等于冻结值。
    let collected = observation.collected && receipt_matches_target(observation, target);
    let digest_matches = observation.body_digest == target.body_digest || collected;
    observation.recipient.eq_ignore_ascii_case(&target.recipient)
        && observation.subject == target.subject
        && digest_matches
        && (intact || collected)
}

/// 已领取邮件的回执必须覆盖冻结资产：原正文摘要一致、未被系统退回，且 Credits / COD / 附件
/// 逐项等于冻结值；不能只看剩余资产为零。
fn receipt_matches_target(
    observation: &MoogleMailSentObservation,
    target: &ConsignmentDispatchRecheckTarget,
) -> bool {
    let MoogleMailSentReceipt::Parsed { original_body_digest, .. } = &observation.receipt else {
        return false;
    };
    *original_body_digest == target.body_digest
        && super::collected::receipt_matches_assets(
            target.credits,
            target.cod,
            &target.equipment_ids,
            &observation.receipt,
        )
}

#[cfg(test)]
mod tests {
    use auction_application::delivery::DeliverySendCredentialBinding;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        ConsignmentDispatchRecheck, ConsignmentDispatchRecheckTarget, conclude, matches_target,
        same_credential,
    };
    use crate::clients::mooglemail::{
        MoogleMailSentObservation, MoogleMailSentReceipt, MoogleMailWorld,
    };

    fn binding(id: u128, version: i64, generation: i64) -> DeliverySendCredentialBinding {
        DeliverySendCredentialBinding {
            credential_id: Uuid::from_u128(id),
            credential_version: version,
            runtime_generation: generation,
        }
    }

    /// 正例：仅运行代次不同（冻结 10、重启后 11）仍是同一凭据。反例：凭据 ID 或版本不同、
    /// 任一侧没有持久凭据身份都不符——读后会话换了凭据版本同样落在这一支。
    #[test]
    fn read_only_credential_match_ignores_the_runtime_generation_only() {
        let frozen = binding(0xa1, 2, 10);
        assert!(same_credential(Some(&binding(0xa1, 2, 10)), Some(&frozen)));
        assert!(same_credential(Some(&binding(0xa1, 2, 11)), Some(&frozen)));
        assert!(!same_credential(Some(&binding(0xa2, 2, 10)), Some(&frozen)));
        assert!(!same_credential(Some(&binding(0xa1, 3, 10)), Some(&frozen)));
        assert!(!same_credential(None, Some(&frozen)));
        assert!(!same_credential(Some(&frozen), None));
        assert!(!same_credential(None, None));
    }

    fn target() -> ConsignmentDispatchRecheckTarget {
        ConsignmentDispatchRecheckTarget {
            world: MoogleMailWorld::Main,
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

    /// Sent 页可能按账号的规范大小写显示收件人：仅大小写不同仍是同一封；其他玩家或主题大小写不同不算。
    #[test]
    fn recipient_case_is_ignored_but_other_identity_fields_stay_exact() {
        let seen = |recipient: &str, subject: &str| MoogleMailSentObservation {
            external_mail_id: "9001".to_owned(),
            recipient: recipient.to_owned(),
            subject: subject.to_owned(),
            remaining_credits: 0,
            cod_pending: 100,
            remaining_equipment_ids: vec!["42".to_owned()],
            collected: false,
            body_digest: [1; 32],
            receipt: MoogleMailSentReceipt::None,
            returned_notice: false,
        };
        assert!(matches_target(&seen("FakeBuyer", "Fake subject"), &target()));
        assert!(matches_target(&seen("fakebuyer", "Fake subject"), &target()));
        assert!(!matches_target(&seen("OtherBuyer", "Fake subject"), &target()));
        assert!(!matches_target(&seen("FakeBuyer", "fake subject"), &target()));
    }

    /// 已覆盖时恰好一封才找到；多封相符无法确定，不能挑一封补记。
    #[test]
    fn only_a_single_match_on_a_covered_list_is_found() {
        let one = ["9001".to_owned()];
        assert!(matches!(conclude(&target(), &one, true), ConsignmentDispatchRecheck::Found(_)));
        let two = ["9001".to_owned(), "9002".to_owned()];
        assert_eq!(conclude(&target(), &two, true), ConsignmentDispatchRecheck::Unavailable);
    }

    /// 列表未覆盖到 `sending_at` 时，即使已见到一封相符也无法确定。
    #[test]
    fn an_uncovered_list_is_never_found() {
        let one = ["9001".to_owned()];
        assert_eq!(conclude(&target(), &one, false), ConsignmentDispatchRecheck::Unavailable);
        assert_eq!(conclude(&target(), &[], false), ConsignmentDispatchRecheck::Unavailable);
    }
}
