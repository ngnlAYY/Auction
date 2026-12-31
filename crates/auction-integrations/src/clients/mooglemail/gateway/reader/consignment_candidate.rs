//! 收件详情的旧信/寄售候选分流，以及同一详情文档上的会话绑定。
//!
//! 门控关闭时本模块不参与任何判定；打开后仍先按列表投影挑选候选，并在详情完整主题上
//! 排除既有拍卖可识别的系统结算退件，避免寄售接管旧 owner 的邮件。

use std::collections::HashSet;
use std::time::Instant;

use auction_application::mail::MAIL_POLL_SUBJECT_DIGEST_PREFIX;
use auction_application::settlement::{
    InternalEvidenceError, system_returned_settlement_obligation_id,
};
use auction_domain::consignment::{is_consign_subject, is_system_rts};
use auction_time::Timestamp;

use super::super::MoogleMailCredentialSession;
use super::MoogleMailGateway;
use super::consignment::{
    BoundConsignmentObservation, ConsignmentReadPending, remote_observation_id,
};
use super::operator_skip::{LiveListIdentities, warn_page_aborted};
use crate::clients::mooglemail::error::{MoogleMailError, MoogleMailErrorCategory};
use crate::clients::mooglemail::gateway::model::MoogleMailConsignmentCandidate;
use crate::clients::mooglemail::parser::{
    ConsignmentListRow, MoogleMailSummary, parse_consignment_detail,
};
use crate::clients::mooglemail::protocol::{MoogleMailOperation, MoogleMailWorld};

/// 详情文档应走的解析路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailRoute {
    /// 既有通用解析；门控关闭时恒为该值。
    Legacy,
    /// 候选观察，同时保留通用解析结果供本段透传。
    Consignment,
}

/// 列表投影是否为寄售候选。
pub(crate) fn list_is_candidate(sender: &str, subject: &str) -> bool {
    is_consign_subject(subject)
        || (is_system_rts(sender, subject)
            && system_returned_settlement_obligation_id(sender, subject).is_none())
}

/// 把列表投影转成寄售绑定观察所需的原始行；不读取详情。
pub(crate) fn row_from_summary(summary: &MoogleMailSummary) -> ConsignmentListRow {
    ConsignmentListRow {
        external_mail_id: summary.external_mail_id.clone(),
        world: summary.world,
        world_marker: summary.world_marker,
        sender: summary.sender.clone(),
        subject: summary.subject.clone(),
        received_minute_raw: summary.received_minute_raw.clone(),
        received_at: summary.received_at,
    }
}

/// 待读行主题只存摘要；寄售分流与列表/详情一致性判定必须使用本轮列表行的原主题。
pub(crate) fn with_live_subject(
    mut summary: MoogleMailSummary,
    live: &LiveListIdentities,
) -> MoogleMailSummary {
    if summary.subject.starts_with(MAIL_POLL_SUBJECT_DIGEST_PREFIX)
        && let Some((_, subject)) = live.get(&summary.external_mail_id)
    {
        summary.subject.clone_from(subject);
    }
    summary
}

/// 本轮两表都没有待读行时只能靠详情主题判断形状。不变量 6：寄售形状的邮件缺少列表证据时
/// 保持 pending，绝不落到旧路径（旧路径会把带资产的未知来信直接退回）。
pub(crate) fn ensure_not_unlisted_candidate(
    world: MoogleMailWorld,
    consignment_candidates: bool,
    summary: &MoogleMailSummary,
    sender: &str,
    subject: &str,
) -> Result<(), MoogleMailError> {
    if summary.subject.starts_with(MAIL_POLL_SUBJECT_DIGEST_PREFIX)
        && detail_route(sender, subject, consignment_candidates) == DetailRoute::Consignment
    {
        let error = pending_error(world, ConsignmentReadPending::TransientReadUnavailable);
        warn_page_aborted(world, &summary.external_mail_id, error.category);
        return Err(error);
    }
    Ok(())
}

/// 旧版待读行没有列表字段。门控打开且候选无法从本轮列表补证时失败关闭为 pending，
/// 下一轮仍会先读列表，找到同一行后即可原样恢复。
pub(crate) fn ensure_legacy_candidates_listed<'a>(
    world: MoogleMailWorld,
    missing: &HashSet<String>,
    window: impl IntoIterator<Item = &'a MoogleMailSummary>,
) -> Result<(), MoogleMailError> {
    if window.into_iter().any(|summary| {
        missing.contains(&summary.external_mail_id)
            && list_is_candidate(&summary.sender, &summary.subject)
    }) {
        return Err(pending_error(world, ConsignmentReadPending::TransientReadUnavailable));
    }
    Ok(())
}

/// 详情完整主题的最终分流；可识别的旧结算退件始终走旧解析。
pub(crate) fn detail_route(
    sender: &str,
    subject: &str,
    consignment_candidates: bool,
) -> DetailRoute {
    if !consignment_candidates {
        return DetailRoute::Legacy;
    }
    if system_returned_settlement_obligation_id(sender, subject).is_some() {
        return DetailRoute::Legacy;
    }
    if is_consign_subject(subject) || is_system_rts(sender, subject) {
        DetailRoute::Consignment
    } else {
        DetailRoute::Legacy
    }
}

/// 在同一详情文档上建立认证会话绑定；不重复 GET，也不写任何持久事实。
pub(crate) async fn bind_candidate(
    gateway: &MoogleMailGateway,
    session: &MoogleMailCredentialSession,
    world: MoogleMailWorld,
    deadline: tokio::time::Instant,
    row: &ConsignmentListRow,
    document: &[u8],
) -> Result<BoundConsignmentObservation, ConsignmentReadPending> {
    let standard_deadline: Instant = deadline.into_std();
    let binding = gateway
        .read_identity_in_session(session, world, standard_deadline)
        .await
        .map_err(map_identity_error)?;
    let observation = parse_consignment_detail(document, world, row);
    if !observation.sender.is_empty() && !gateway.allowed_sender(&observation.sender) {
        return Err(ConsignmentReadPending::AllowlistDenied);
    }
    session.check_internal_current(standard_deadline).await.map_err(map_identity_error)?;
    let observed_at = Timestamp::now();
    let remote_observation_id = remote_observation_id(&binding, &observation);
    Ok(BoundConsignmentObservation { observation, binding, remote_observation_id, observed_at })
}

/// 严格通用解析失败的候选形状邮件：改以宽容解析落成待隔离观察，不让整页读取失败。
///
/// 不变量 6：只接受“详情页世界标记可证实”的协议漂移（页面确为本世界邮件详情）；其余失败
/// 原样返回，临时失败与认证问题仍保留 pending。详情完整发件人读得出时白名单与旧 owner 分流
/// 同 [`bind_candidate`]（旧 owner 仍返回原严格错误）；读不出发件人时不授权、不判旧 owner，
/// 观察的列表/详情一致性为假，由寄售决定进隔离。
pub(crate) async fn bind_unparsed_candidate(
    gateway: &MoogleMailGateway,
    session: &MoogleMailCredentialSession,
    world: MoogleMailWorld,
    deadline: tokio::time::Instant,
    row: &ConsignmentListRow,
    document: &[u8],
    strict_error: MoogleMailError,
) -> Result<MoogleMailConsignmentCandidate, MoogleMailError> {
    if strict_error.category != MoogleMailErrorCategory::ProtocolDrift {
        return Err(strict_error);
    }
    let probe = parse_consignment_detail(document, world, row);
    let owned_by_legacy = !probe.sender.is_empty()
        && detail_route(&probe.sender, &probe.subject, true) == DetailRoute::Legacy;
    if probe.world_marker != Some(world) || owned_by_legacy {
        return Err(strict_error);
    }
    let bound = bind_candidate(gateway, session, world, deadline, row, document)
        .await
        .map_err(|reason| pending_error(world, reason))?;
    Ok(MoogleMailConsignmentCandidate { row: row.clone(), bound })
}

/// 把读取 pending 映射为可重试或失败关闭的 gateway 错误；不携带远端原文。
pub(crate) fn pending_error(
    world: MoogleMailWorld,
    reason: ConsignmentReadPending,
) -> MoogleMailError {
    let (category, temporary) = match reason {
        ConsignmentReadPending::RateLimited => (MoogleMailErrorCategory::RateLimited, true),
        ConsignmentReadPending::AccountBusy => (MoogleMailErrorCategory::AccountBusy, true),
        ConsignmentReadPending::AllowlistDenied => (MoogleMailErrorCategory::Configuration, false),
        ConsignmentReadPending::AuthenticatedUidUnavailable => {
            (MoogleMailErrorCategory::IdentityUnproven, false)
        }
        ConsignmentReadPending::TransientReadUnavailable => {
            (MoogleMailErrorCategory::CredentialUnavailable, true)
        }
    };
    MoogleMailError::new(MoogleMailOperation::Detail, world, category, temporary)
}

fn map_identity_error(error: InternalEvidenceError) -> ConsignmentReadPending {
    match error {
        InternalEvidenceError::Unavailable
        | InternalEvidenceError::Expired
        | InternalEvidenceError::Revoked => ConsignmentReadPending::TransientReadUnavailable,
        InternalEvidenceError::Unsupported
        | InternalEvidenceError::Unproven
        | InternalEvidenceError::InvalidRequest => {
            ConsignmentReadPending::AuthenticatedUidUnavailable
        }
    }
}

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;

    use super::DetailRoute;
    use super::detail_route;
    use super::list_is_candidate;
    use crate::clients::mooglemail::MoogleMailWorld;
    use crate::clients::mooglemail::parser::{ConsignmentListRow, parse_consignment_detail};

    const CONSIGN_DETAIL: &str =
        include_str!("../../../../../tests/fixtures/mooglemail/consign-detail-main-single.html");

    #[test]
    fn disabled_gate_never_marks_a_candidate() {
        let settlement = "[RTS] Auction buyer refund [5b1c2a9e-1f0d-4c6b-9a7e-3d2f1e0c9b8a]";
        for (sender, subject) in [
            ("FixtureSeller", "consign"),
            ("MoogleMail", "[RTS] consign"),
            ("MoogleMail", settlement),
        ] {
            assert_eq!(detail_route(sender, subject, false), DetailRoute::Legacy);
        }
    }

    #[test]
    fn settlement_return_is_never_taken_from_the_legacy_owner() {
        let obligation = "5b1c2a9e-1f0d-4c6b-9a7e-3d2f1e0c9b8a";
        let settlement = format!("[RTS] Auction buyer refund [{obligation}]");
        assert!(!list_is_candidate("MoogleMail", &settlement));
        assert_eq!(detail_route("MoogleMail", &settlement, true), DetailRoute::Legacy);
        assert_eq!(
            detail_route("MoogleMail", "[RTS] Auction payment overdue", true),
            DetailRoute::Consignment
        );
        assert_eq!(detail_route("FixtureSeller", "consign", true), DetailRoute::Consignment);
        assert_eq!(detail_route("FixtureSeller", "hello", true), DetailRoute::Legacy);
        let row = ConsignmentListRow {
            external_mail_id: "900001".to_owned(),
            world: MoogleMailWorld::Main,
            world_marker: Some(MoogleMailWorld::Main),
            sender: "FixtureSeller".to_owned(),
            subject: "consign".to_owned(),
            received_minute_raw: "2026-11-02 03:45".to_owned(),
            received_at: Timestamp::UNIX_EPOCH,
        };
        let observation = parse_consignment_detail(CONSIGN_DETAIL.as_bytes(), row.world, &row);
        assert!(observation.subject_is_consign());
        assert!(!observation.duplicate_raw_eid);
    }
}
