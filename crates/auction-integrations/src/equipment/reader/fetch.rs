//! 普通（非诊断）装备读取：与诊断读取走同一抓取路径，只把失败归类折叠为寄售录入错误。

use auction_application::admin::AdminIntakeError;
use auction_application::mail::MailEquipmentDiagnosticCategory;
use url::Url;

use super::EquipmentSourceAdapter;
use crate::mooglemail::MoogleMailWorld;

impl EquipmentSourceAdapter {
    pub(super) async fn fetch_document_for_world(
        &self,
        world: MoogleMailWorld,
        target: Url,
    ) -> Result<Vec<u8>, AdminIntakeError> {
        match self.fetch_document_for_world_observed(world, target).await {
            Ok(mut fetched) => Ok(std::mem::take(&mut fetched.body)),
            Err(failure) => Err(match failure.category {
                MailEquipmentDiagnosticCategory::RateLimited
                | MailEquipmentDiagnosticCategory::ServerError
                | MailEquipmentDiagnosticCategory::Timeout
                | MailEquipmentDiagnosticCategory::CredentialUnavailable
                | MailEquipmentDiagnosticCategory::Network
                | MailEquipmentDiagnosticCategory::SessionExpired => {
                    AdminIntakeError::SourceUnavailable
                }
                _ => AdminIntakeError::InvalidSource,
            }),
        }
    }
}
