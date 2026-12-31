//! 寄件装备补证：逐件读装备页确认可交易性，全部可交易时把装备 key 封装为受保护引用。
//!
//! 首次决定与隔离重检共用。本模块只做外部读取与封装，不持有数据库事务；调用方负责先判断
//! 是否值得读取，并把结果与观察同事务持久化。

use std::sync::Arc;
use std::time::Instant;

use auction_domain::consignment::OriginalMailKey;
use auction_domain::consignment::deposit::EnvelopeObservation;
use uuid::Uuid;

use crate::errors::ApplicationError;
use crate::ports::admin::AdminIntakeError;
use crate::ports::consignment::{
    ConsignmentEquipmentReader, ConsignmentEvidenceSealer, MailEquipmentTradeStatus,
    SealedMailEvidence,
};
use crate::ports::mail::MailEquipmentAttachment;

/// 信封 ID 的派生域。
const ENVELOPE_ID_DOMAIN: &str = "auction/consignment/evidence-envelope/v1";

/// 一次补证的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsignmentEvidenceOutcome {
    /// 逐件页面结论已写进观察；全部可交易时附带逐件信封，否则信封为空。
    Collected(Vec<SealedMailEvidence>),
    /// 确定读不出结论：页面无效、无交易状态标记、附件对不上或无法封装。观察保持原样。
    Unproven,
    /// 暂时读不到；观察保持原样，稍后整封重读。
    Transient,
}

/// 装备页读取与凭证封装的组合。
pub struct ConsignmentEvidenceCollector {
    reader: Arc<dyn ConsignmentEquipmentReader>,
    sealer: Arc<dyn ConsignmentEvidenceSealer>,
}

impl ConsignmentEvidenceCollector {
    pub fn new(
        reader: Arc<dyn ConsignmentEquipmentReader>,
        sealer: Arc<dyn ConsignmentEvidenceSealer>,
    ) -> Self {
        Self { reader, sealer }
    }

    /// 逐件顺序读取。任一件暂时读不到或读不出结论即结束，不留下部分事实（不变量 6）。
    /// 给出 `deadline` 时整封读取不越过它，时限用尽按暂时读不到处理。
    pub async fn collect(
        &self,
        key: &OriginalMailKey,
        observation: &mut EnvelopeObservation,
        attachments: &[MailEquipmentAttachment],
        deadline: Option<Instant>,
    ) -> ConsignmentEvidenceOutcome {
        let mut read = Vec::with_capacity(observation.items.len());
        for item in &observation.items {
            let Some(eid) = item.canonical_eid.as_deref() else {
                return ConsignmentEvidenceOutcome::Unproven;
            };
            let Some(attachment) = attachment_for(attachments, eid) else {
                return ConsignmentEvidenceOutcome::Unproven;
            };
            let status =
                self.reader.read_trade_status(key.world(), eid, &attachment.key, deadline).await;
            let tradeable = match status {
                Ok(MailEquipmentTradeStatus::Tradeable) => true,
                Ok(MailEquipmentTradeStatus::Soulbound) => false,
                Ok(MailEquipmentTradeStatus::Unspecified) => {
                    tracing::warn!(equipment_id = eid, "装备页没有交易状态标记");
                    return ConsignmentEvidenceOutcome::Unproven;
                }
                Err(ApplicationError::AdminIntake(AdminIntakeError::SourceUnavailable)) => {
                    return ConsignmentEvidenceOutcome::Transient;
                }
                Err(error) => {
                    tracing::warn!(equipment_id = eid, error = %error, "装备页读不出结论");
                    return ConsignmentEvidenceOutcome::Unproven;
                }
            };
            read.push((eid.to_owned(), tradeable, attachment));
        }
        let mut envelopes = Vec::new();
        // 只有整封可能被接受时才保存装备 key。
        if read.iter().all(|(_, tradeable, _)| *tradeable) {
            for (eid, _, attachment) in &read {
                let owner = format!(
                    "{}/{}/{}/{eid}",
                    key.authenticated_bot_uid(),
                    key.world().as_str(),
                    key.external_mid(),
                );
                match self.sealer.seal_equipment_key(envelope_id(&owner), &owner, &attachment.key) {
                    Ok(envelope) => envelopes.push(envelope),
                    Err(error) => {
                        tracing::error!(equipment_id = %eid, error = %error, "寄件装备凭证封装失败");
                        return ConsignmentEvidenceOutcome::Unproven;
                    }
                }
            }
        }
        for (index, item) in observation.items.iter_mut().enumerate() {
            item.tradeable = read.get(index).is_some_and(|(_, tradeable, _)| *tradeable);
            item.protected_ref = envelopes.get(index).map(|envelope| envelope.id);
        }
        ConsignmentEvidenceOutcome::Collected(envelopes)
    }
}

/// 同一原信的同一装备总是得到同一引用，重试不改变命令摘要。
fn envelope_id(owner: &str) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("{ENVELOPE_ID_DOMAIN}/{owner}").as_bytes())
}

/// 按规范 EID 找唯一附件。
fn attachment_for<'a>(
    attachments: &'a [MailEquipmentAttachment],
    canonical_eid: &str,
) -> Option<&'a MailEquipmentAttachment> {
    let mut matched = attachments.iter().filter(|attachment| {
        attachment.external_equipment_id.trim_start_matches('0') == canonical_eid
    });
    let first = matched.next()?;
    matched.next().is_none().then_some(first)
}

/// 隔离重读带回的附件与装备 key。
///
/// 相等只比较装备 ID；key 不参与比较，也不输出。
#[derive(Clone, Default)]
pub struct ReobservedAttachments(Arc<Vec<MailEquipmentAttachment>>);

impl ReobservedAttachments {
    pub fn new(attachments: Vec<MailEquipmentAttachment>) -> Self {
        Self(Arc::new(attachments))
    }

    pub fn as_slice(&self) -> &[MailEquipmentAttachment] {
        &self.0
    }
}

impl PartialEq for ReobservedAttachments {
    fn eq(&self, other: &Self) -> bool {
        self.0
            .iter()
            .map(|attachment| &attachment.external_equipment_id)
            .eq(other.0.iter().map(|attachment| &attachment.external_equipment_id))
    }
}

impl Eq for ReobservedAttachments {}

auction_domain::redacted_debug!(ReobservedAttachments |v| {
    "count" => v.0.len(),
});
