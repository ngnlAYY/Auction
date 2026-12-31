//! 寄件装备补证的装配：本进程唯一的装备页来源与凭据域封装器。

use std::sync::Arc;

use auction_application::mail::ConsignmentEvidenceCollector;
use auction_integrations::{ConsignmentSecretSealer, EquipmentSourceAdapter, Keyring};

/// 首次收件与隔离重检共用同一组合；装备 key 按凭据域密钥封装。
pub(in crate::bootstrap) fn consignment_evidence_collector(
    equipment: Arc<EquipmentSourceAdapter>,
    keyring: &Keyring,
) -> Arc<ConsignmentEvidenceCollector> {
    Arc::new(ConsignmentEvidenceCollector::new(
        equipment,
        Arc::new(ConsignmentSecretSealer::from_keyring(keyring)),
    ))
}
