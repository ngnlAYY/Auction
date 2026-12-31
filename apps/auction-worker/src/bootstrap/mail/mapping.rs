//! MoogleMail 远端消息到 Worker poll envelope 的安全字段映射。

use auction_application::mail::MailDisplaySnapshot;
use auction_application::settlement::SYSTEM_RETURN_SENDER;
use auction_domain::World;
use auction_integrations::mooglemail::{
    MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation, MoogleMailPageMessage,
    MoogleMailWorld, into_application_message,
};
use auction_jobs::{MailPollConsignmentCandidate, MailPollFetchedMessage, MailPollQuarantine};
use auction_time::Timestamp;
use uuid::Uuid;

pub(super) fn map_mooglemail_message(
    page_message: MoogleMailPageMessage,
    mailbox_key: String,
) -> Result<MailPollFetchedMessage, auction_integrations::mooglemail::MoogleMailError> {
    // 人工跳过没有详情，也没有业务 envelope：先于 into_parts 单独映射为隔离消息。
    if let MoogleMailPageMessage::OperatorSkipped(summary) = &page_message {
        let digest = page_message.operator_skip_digest().ok_or_else(|| {
            MoogleMailError::protocol_drift(MoogleMailOperation::Detail, summary.world)
        })?;
        let identity = EnvelopeSummary {
            external_mail_id: summary.external_mail_id.clone(),
            world: summary.world,
            received_at: summary.received_at,
            content_digest: digest,
            attachment_count: 0,
        };
        return identity.quarantine_as(MailPollQuarantine::OperatorSkipped);
    }
    let world = page_message.world();
    let (message, consignment_candidate) = page_message.into_parts();
    let Some(message) = message else {
        // 严格通用解析失败的候选：只有宽容观察，没有业务 envelope。
        let candidate = consignment_candidate.ok_or_else(|| {
            auction_integrations::mooglemail::MoogleMailError::protocol_drift(
                auction_integrations::mooglemail::MoogleMailOperation::Detail,
                world,
            )
        })?;
        return map_unparsed_candidate(candidate);
    };
    let list_subject =
        consignment_candidate.as_ref().map(|candidate| candidate.row.subject.clone());
    let consignment_candidate = consignment_candidate.map(map_consignment_candidate).transpose()?;
    let external_mail_id = message.external_mail_id.clone();
    let world_id = message.world.as_str().to_owned();
    let received_at = message.received_at;
    let subject = message.subject.clone();
    let content_digest = message.content_digest();
    let attachment_count = u32::try_from(message.attachments.len()).map_err(|_| {
        auction_integrations::mooglemail::MoogleMailError::protocol_drift(
            auction_integrations::mooglemail::MoogleMailOperation::Detail,
            message.world,
        )
    })?;
    let credits = message.credits;
    let cod = message.cod;
    let returnable = message.returnable;
    let claimable = message.claimable;
    // 系统发件人的来信可能是结算退件，隔离会静默吞掉资产事实；转换失败仍整页失败关闭（不变量 6）。
    let system_sender = message.sender == SYSTEM_RETURN_SENDER;
    // 转换失败前冻结身份摘要；正文、发件人与附件 key 不进入隔离记录。
    let summary = EnvelopeSummary {
        external_mail_id: external_mail_id.clone(),
        world: message.world,
        received_at,
        content_digest,
        attachment_count,
    };
    let business = match into_application_message(message, mailbox_key) {
        Ok(business) => business,
        Err(error)
            if !error.temporary
                && error.category == MoogleMailErrorCategory::ProtocolDrift
                && !system_sender =>
        {
            // 来信不可变，整页失败会逐轮原样重复。有寄售观察时不以隔离记录替换候选证据，
            // 只交出候选由寄售事务单封落决定（不变量 4、6）。
            return isolate_unconvertible(
                summary,
                consignment_candidate,
                list_subject.unwrap_or_default(),
            );
        }
        Err(error) => return Err(error),
    };
    let headers_present = !business.sender.is_empty() && !business.subject.is_empty();
    let sender = headers_present.then(|| business.sender.clone());
    let message_display =
        headers_present.then(|| MailDisplaySnapshot::from_message(&business)).flatten();
    Ok(MailPollFetchedMessage {
        external_mail_id,
        world_id,
        received_at,
        sender,
        subject,
        message_display,
        content_digest,
        attachment_count,
        credits,
        cod,
        returnable,
        claimable,
        consignment_candidate,
        quarantine: None,
        business: Some(business),
    })
}

/// 单封无法转换的玩家来信：有寄售观察时交候选，否则只交身份隔离。
fn isolate_unconvertible(
    summary: EnvelopeSummary,
    candidate: Option<MailPollConsignmentCandidate>,
    list_subject: String,
) -> Result<MailPollFetchedMessage, MoogleMailError> {
    match candidate {
        Some(candidate) => Ok(candidate_only(candidate, list_subject)),
        None => summary.quarantine(),
    }
}

/// 转换失败前可安全持久化的最小身份摘要；不含正文、发件人或附件 key。
struct EnvelopeSummary {
    external_mail_id: String,
    world: MoogleMailWorld,
    received_at: Timestamp,
    content_digest: [u8; 32],
    attachment_count: u32,
}

impl EnvelopeSummary {
    /// 仅当身份、世界、时间与非零摘要都能满足入站持久化边界时才转成隔离邮件；
    /// 否则维持整页协议失败，绝不越过无法可靠持久化的游标。
    fn quarantine(self) -> Result<MailPollFetchedMessage, MoogleMailError> {
        self.quarantine_as(MailPollQuarantine::EnvelopeProtocolDrift)
    }

    fn quarantine_as(
        self,
        reason: MailPollQuarantine,
    ) -> Result<MailPollFetchedMessage, MoogleMailError> {
        let world_id = self.world.as_str();
        if !auction_domain::valid_text(&self.external_mail_id, 256)
            || !World::is_code(world_id)
            || self.received_at.timestamp_nanos_opt().is_none()
            || self.content_digest == [0; 32]
        {
            return Err(MoogleMailError::protocol_drift(MoogleMailOperation::Detail, self.world));
        }
        Ok(MailPollFetchedMessage {
            external_mail_id: self.external_mail_id,
            world_id: world_id.to_owned(),
            received_at: self.received_at,
            sender: None,
            subject: String::new(),
            message_display: None,
            content_digest: self.content_digest,
            attachment_count: self.attachment_count.min(1000),
            credits: 0,
            cod: 0,
            returnable: false,
            claimable: false,
            consignment_candidate: None,
            quarantine: Some(reason),
            business: None,
        })
    }
}

/// 无通用解析结果的候选：摘要字段取自宽容观察；业务 envelope 缺席，下游只能走寄售事务。
fn map_unparsed_candidate(
    candidate: auction_integrations::mooglemail::MoogleMailConsignmentCandidate,
) -> Result<MailPollFetchedMessage, auction_integrations::mooglemail::MoogleMailError> {
    let list_subject = candidate.row.subject.clone();
    Ok(candidate_only(map_consignment_candidate(candidate)?, list_subject))
}

/// 只带寄售候选、没有业务 envelope 的轮询消息。
fn candidate_only(
    mut mapped: MailPollConsignmentCandidate,
    list_subject: String,
) -> MailPollFetchedMessage {
    // 详情主题读不出时回落到列表投影，仅供分类判据；发件人不回落，空发件人交隔离。
    if mapped.subject.is_empty() {
        mapped.subject = list_subject;
    }
    MailPollFetchedMessage {
        external_mail_id: mapped.external_mail_id.clone(),
        world_id: mapped.world_id.clone(),
        received_at: mapped.received_at,
        sender: (!mapped.sender.is_empty()).then(|| mapped.sender.clone()),
        subject: mapped.subject.clone(),
        message_display: None,
        content_digest: mapped.body_digest,
        attachment_count: mapped.raw_count.unwrap_or(0),
        credits: 0,
        cod: 0,
        returnable: false,
        claimable: false,
        consignment_candidate: Some(mapped),
        quarantine: None,
        business: None,
    }
}

fn map_consignment_candidate(
    candidate: auction_integrations::mooglemail::MoogleMailConsignmentCandidate,
) -> Result<MailPollConsignmentCandidate, auction_integrations::mooglemail::MoogleMailError> {
    let binding = candidate.bound.binding().clone();
    let row = candidate.row;
    let observation_id = Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!(
            "auction/consignment/observation-row/v1/{}/{}/{}/{}",
            binding.authenticated_uid,
            row.world.as_str(),
            row.external_mail_id,
            candidate.bound.remote_observation_id()
        )
        .as_bytes(),
    );
    let observation = candidate.bound.to_envelope_observation(observation_id, None, None);
    let observation_details = candidate.bound.observation();
    Ok(MailPollConsignmentCandidate {
        world_id: row.world.as_str().to_owned(),
        external_mail_id: row.external_mail_id.clone(),
        world_marker: row.world_marker.map(|world| world.as_str().to_owned()),
        sender: observation_details.sender.clone(),
        subject: observation_details.subject.clone(),
        received_minute_raw: row.received_minute_raw.clone(),
        received_at: row.received_at,
        observation,
        binding,
        remote_observation_id: candidate.bound.remote_observation_id(),
        observed_at: candidate.bound.observed_at(),
        subject_digest: observation_details.subject_digest,
        body_digest: observation_details.body_digest,
        raw_count: observation_details.reported_attachment_count,
        legacy_evidence: observation_details.legacy_return_evidence(),
        // 观察行只追加：空串违反 recipient 的 CHECK，读不出时记为 None。
        recipient: Some(observation_details.recipient.trim())
            .filter(|recipient| !recipient.is_empty())
            .map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use auction_application::settlement::{MailAccountEvidenceBinding, MailRuntimeBinding};
    use auction_domain::World;
    use auction_domain::consignment::deposit::{
        EnvelopeObservation, LegacyReturnEvidence, SenderIdentity,
    };
    use auction_integrations::mooglemail::{
        MoogleMailMessage, MoogleMailPageMessage, MoogleMailSummary, MoogleMailWorld,
    };
    use auction_jobs::{MailPollConsignmentCandidate, MailPollQuarantine};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{EnvelopeSummary, isolate_unconvertible, map_mooglemail_message};

    fn envelope(external_mail_id: &str) -> MoogleMailMessage {
        MoogleMailMessage {
            external_mail_id: external_mail_id.to_owned(),
            world: MoogleMailWorld::Main,
            received_at: Timestamp::from_timestamp(1_800_000_000, 0).unwrap(),
            sender: "Player".to_owned(),
            subject: "auction".to_owned(),
            body: "body".to_owned(),
            credits: 0,
            cod: 0,
            attachments: Vec::new(),
            other_assets: Vec::new(),
            returnable: true,
            claimable: true,
        }
    }

    #[test]
    fn unmappable_envelope_becomes_quarantine_instead_of_failing_page() {
        // COD 邮件没有任何资产会在 envelope 校验中失败，但身份、时间与摘要仍然可用。
        let message = MoogleMailMessage { cod: 5, ..envelope("1001") };
        let expected_digest = message.content_digest();
        let mapped = map_mooglemail_message(
            MoogleMailPageMessage::Legacy(message),
            "mailbox-main".to_owned(),
        )
        .expect("可用身份必须转为隔离消息，而不是丢弃整页");
        assert_eq!(mapped.quarantine, Some(MailPollQuarantine::EnvelopeProtocolDrift));
        assert!(mapped.business.is_none());
        assert_eq!(mapped.external_mail_id, "1001");
        assert_eq!(mapped.world_id, "main");
        assert_eq!(mapped.content_digest, expected_digest);
        assert!(mapped.sender.is_none() && mapped.subject.is_empty());
        assert!(mapped.consignment_candidate.is_none());
    }

    #[test]
    fn unmappable_envelope_with_invalid_identity_still_fails_page() {
        let message = MoogleMailMessage { cod: 5, ..envelope("") };
        assert!(
            map_mooglemail_message(
                MoogleMailPageMessage::Legacy(message),
                "mailbox-main".to_owned()
            )
            .is_err(),
            "不可持久化的身份不能被隔离越过"
        );
    }

    /// 空主题、超过 64 KiB 的正文、首尾空白主题与控制字符都只隔离这一封；系统发件人的同样来信可能是
    /// 结算退件，仍整页失败关闭（不变量 6）。
    #[test]
    fn irregular_player_text_is_quarantined_but_system_mail_fails_closed() {
        for (subject, body) in [
            ("", "body".to_owned()),
            ("auction", "a".repeat(64 * 1024 + 1)),
            ("\u{3000}auction\u{a0}", "body".to_owned()),
            ("auction", "bo\u{1}dy".to_owned()),
        ] {
            let map = |sender: &str| {
                let message = MoogleMailMessage {
                    sender: sender.to_owned(),
                    subject: subject.to_owned(),
                    body: body.clone(),
                    ..envelope("1004")
                };
                map_mooglemail_message(
                    MoogleMailPageMessage::Legacy(message),
                    "mailbox-main".to_owned(),
                )
            };
            let mapped = map("Player").expect("不合规玩家文本只隔离单封");
            assert_eq!(mapped.quarantine, Some(MailPollQuarantine::EnvelopeProtocolDrift));
            assert!(mapped.business.is_none() && mapped.subject.is_empty());
            assert!(map("MoogleMail").is_err(), "{subject:?}");
        }
    }

    /// 寄售形状的玩家来信转换失败时交出候选单封处理，不带业务 envelope，也不改记隔离。
    #[test]
    fn unconvertible_consignment_mail_keeps_the_candidate_instead_of_failing_page() {
        let received_at = Timestamp::from_timestamp(1_800_000_000, 0).unwrap();
        let summary = EnvelopeSummary {
            external_mail_id: "1005".to_owned(),
            world: MoogleMailWorld::Main,
            received_at,
            content_digest: [1; 32],
            attachment_count: 0,
        };
        let candidate = MailPollConsignmentCandidate {
            world_id: "main".to_owned(),
            external_mail_id: "1005".to_owned(),
            world_marker: None,
            sender: "Player".to_owned(),
            subject: String::new(),
            received_minute_raw: "2027-01-15 08:00".to_owned(),
            received_at,
            observation: EnvelopeObservation {
                observation_id: Uuid::from_u128(1),
                session_binding_digest: [1; 32],
                manifest_digest: [1; 32],
                parser_version: "test-parser".to_owned(),
                subject_is_consign: true,
                sender_identity: SenderIdentity::Verified,
                list_detail_consistent: true,
                asset_count: Some(0),
                duplicate_raw_eid: false,
                canonical_alias_ambiguous: false,
                unknown_attachment: false,
                credits: Some(0),
                cod: Some(0),
                returnable: true,
                takeable: Some(true),
                system_rts: false,
                legacy_auction_owner: None,
                body_codes: None,
                items: Vec::new(),
            },
            binding: MailAccountEvidenceBinding {
                credential_id: Uuid::from_u128(2),
                credential_version: 1,
                runtime: MailRuntimeBinding { generation: 1 },
                authenticated_uid: "12345".to_owned(),
                player_name: "FakeBot".to_owned(),
                world: World::Main,
                observed_at: received_at,
                protocol_version: "",
                digest: [1; 32],
            },
            remote_observation_id: Uuid::from_u128(3),
            observed_at: received_at,
            subject_digest: [1; 32],
            body_digest: [2; 32],
            raw_count: Some(0),
            legacy_evidence: LegacyReturnEvidence::default(),
            recipient: None,
        };
        let mapped = isolate_unconvertible(summary, Some(candidate), "consign".to_owned()).unwrap();
        assert!(mapped.business.is_none() && mapped.quarantine.is_none());
        assert_eq!(mapped.subject, "consign");
        assert_eq!(mapped.content_digest, [2; 32]);
        assert!(mapped.consignment_candidate.is_some());
    }

    /// 不变量 4：人工跳过只产生隔离消息，没有业务 envelope、候选或发件人，摘要非零且确定。
    #[test]
    fn operator_skipped_mail_maps_to_identity_only_quarantine() {
        let summary = || MoogleMailSummary {
            external_mail_id: "1003".to_owned(),
            world: MoogleMailWorld::Main,
            sender: "Player".to_owned(),
            subject: "hello".to_owned(),
            received_at: Timestamp::from_timestamp(1_800_000_000, 0).unwrap(),
            received_minute_raw: "2027-01-15 08:00".to_owned(),
            world_marker: None,
        };
        let map = || {
            map_mooglemail_message(
                MoogleMailPageMessage::OperatorSkipped(Box::new(summary())),
                "mailbox-main".to_owned(),
            )
            .expect("人工跳过必须映射为隔离消息")
        };
        let mapped = map();
        assert_eq!(mapped.quarantine, Some(MailPollQuarantine::OperatorSkipped));
        assert!(mapped.business.is_none() && mapped.consignment_candidate.is_none());
        assert!(mapped.sender.is_none() && mapped.subject.is_empty());
        assert_ne!(mapped.content_digest, [0; 32]);
        assert_eq!(mapped.content_digest, map().content_digest);
    }

    #[test]
    fn valid_envelope_keeps_normal_mapping() {
        let mapped = map_mooglemail_message(
            MoogleMailPageMessage::Legacy(envelope("1002")),
            "mailbox-main".to_owned(),
        )
        .unwrap();
        assert!(mapped.quarantine.is_none());
        assert!(mapped.business.is_some());
        assert_eq!(mapped.external_mail_id, "1002");
    }
}
