//! HentaiVerse MoogleMail 的受限读取与写入适配器；解析后返回 typed envelope，
//! 页面 token 只供受控写入使用，Cookie 与 token 不进入业务 DTO 或日志。
//! 应用层仍需自行完成邮件分类、幂等入库和业务命令编排。

use auction_application::core::diagnostics::{DiagnosticContext, diagnostic_world};

use crate::safe_diagnostics;

/// 在释放敏感缓冲前清零：volatile 写加编译器屏障，避免清零在 Drop 后被优化掉。
pub(crate) fn wipe_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: 每个 byte 都是可变借用的已初始化字节，且写入发生在释放缓冲区之前。
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

mod client;
mod diagnostics;
mod error;
mod forms;
mod gateway;
mod parser;
mod protocol;
mod scan_checkpoint;
mod sender;
mod transport;
mod writer;

pub(crate) use client::{EquipmentReadPermit, equipment_read_hold, is_hentaiverse_login_response};
pub use client::{MoogleMailClient, MoogleMailClientConfig};
pub use diagnostics::{
    MailDiagnosticPurgeOutcome, MailDiagnosticRetentionSnapshot, MoogleMailDiagnosticArchive,
    MoogleMailDiagnosticArchiveConfig, export_mooglemail_diagnostic,
    purge_ordinary_expired as mail_diagnostic_purge_ordinary,
    retention_snapshot as mail_diagnostic_retention_snapshot,
};
pub use error::{MoogleMailError, MoogleMailErrorCategory};
pub use forms::{MoogleMailForm, MoogleMailMessageFields};
pub use gateway::{
    BoundConsignmentObservation, ConsignmentReadOutcome, ConsignmentReadPending,
    MoogleMailConsignmentCandidate, MoogleMailCredentialSet, MoogleMailGateway,
    MoogleMailGatewayConfig, MoogleMailInboundRecoveryScan, MoogleMailPage, MoogleMailPageMessage,
    MoogleMailRuntimeCredential, MoogleMailSentLookupReport, MoogleMailSentLookupRequest,
    MoogleMailSentLookupStatus, MoogleMailSentRecoveryScan, PreparedConsignmentDisposition,
};
pub use parser::MoogleMailSentReceipt;
pub use parser::{
    CONSIGNMENT_PARSER_VERSION, ConsignmentAttachmentObservation, ConsignmentDetailObservation,
    ConsignmentListRow, FrozenMailAttachment, FrozenMailManifest, MoogleMailActionState,
    MoogleMailAttachment, MoogleMailBalanceSnapshot, MoogleMailInboxPage,
    MoogleMailInventorySnapshot, MoogleMailMessage, MoogleMailParser, MoogleMailSentPage,
    MoogleMailSentSnapshot, MoogleMailSentSummary, MoogleMailSummary, TakeReceiptObservation,
    observe_take_receipt, parse_consignment_detail, parse_consignment_list_row,
};
pub use protocol::MoogleMailInventoryCategory;
pub use protocol::{
    MoogleMailCookie, MoogleMailEquipmentKey, MoogleMailOperation, MoogleMailTarget,
    MoogleMailToken, MoogleMailWorld,
};
pub use sender::{
    MoogleMailComposeSnapshot, MoogleMailDiscardOutcome, MoogleMailSendOutcome,
    MoogleMailSendReceipt, MoogleMailSendRequest, MoogleMailSender, MoogleMailSentListEntry,
    MoogleMailSentObservation,
};
pub use transport::{
    CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION, CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION,
    ConsignmentCollection, ConsignmentCollectionTarget, ConsignmentDispatchMail,
    ConsignmentDispatchOutcome, ConsignmentDispatchRecheck, ConsignmentDispatchRecheckTarget,
    ConsignmentDispatchSent, DownstreamDispatchFacts, FirstDispatchFacts,
    PreparedConsignmentDispatch, RenderedDispatchMail, WithdrawalDispatchFacts,
    render_downstream_dispatch, render_first_dispatch, render_frozen_dispatch,
    render_withdrawal_dispatch,
};
pub use transport::{
    CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, DispositionAction, DispositionOutcome,
    DispositionProof, DispositionRequest, DispositionTarget, ExpectedAttachmentPayload,
    ExpectedMailManifestPayload, ExpectedReturn, MailDeliveryPayload, MailKeyPayload,
    MoogleMailDeliveryTransport, MoogleMailNotificationTemplates, NotSentReason, PlainNoticeMail,
    PlainNoticeOutcome, SentUnprovenReason, SignedProof, decode_consignment_disposition_request,
    execute_prepared_consignment_disposition, render_consignment_send,
};
pub use writer::{MoogleMailComposeState, MoogleMailSendResponseFailure};

/// 将已完成协议校验的 MoogleMail envelope 转换为应用业务 envelope。
/// 转换发生在 integrations crate 内部，因此装备 key 只在这里从 MoogleMail 不透明类型
/// 复制到领域 `EquipmentKey`；转换失败时不会把原始 key 或正文放入错误。
pub fn into_application_message(
    mut message: MoogleMailMessage,
    mailbox_key: String,
) -> Result<auction_application::mail::MailMessage, MoogleMailError> {
    // 与 `MailMessage::validate` 同口径：空值、分隔符 `/`（稳定命令 ID 的分隔符）和前导/
    // 尾随空白必须在这里就被拒绝，不能等到下游持久化门禁才发现。
    if !message.validate()
        || !auction_domain::valid_text(&mailbox_key, 256)
        || mailbox_key.contains('/')
    {
        message.clear_secrets();
        return Err(MoogleMailError::new(
            MoogleMailOperation::Detail,
            message.world,
            MoogleMailErrorCategory::ProtocolDrift,
            false,
        ));
    }
    let world_id = message.world.as_str().to_owned();
    let content_digest = message.content_digest();
    let attachments = std::mem::take(&mut message.attachments);
    let mut application_attachments = Vec::with_capacity(attachments.len());
    for mut attachment in attachments {
        let key = match auction_domain::EquipmentKey::new(attachment.key.expose()) {
            Ok(key) => key,
            Err(cause) => {
                attachment.key.clear();
                message.clear_secrets();
                safe_diagnostics::warn(
                    "mooglemail_read",
                    "map_attachment_key",
                    safe_diagnostics::project(&cause),
                    DiagnosticContext {
                        world: diagnostic_world(message.world.as_str()),
                        ..Default::default()
                    },
                );
                return Err(MoogleMailError::new(
                    MoogleMailOperation::Detail,
                    message.world,
                    MoogleMailErrorCategory::ProtocolDrift,
                    false,
                ));
            }
        };
        attachment.key.clear();
        application_attachments.push(auction_application::mail::MailEquipmentAttachment {
            external_equipment_id: attachment.equipment_id,
            key,
        });
    }
    Ok(auction_application::mail::MailMessage {
        mailbox_key,
        external_mail_id: message.external_mail_id,
        world_id,
        received_at: message.received_at,
        sender: message.sender,
        subject: message.subject,
        body: message.body,
        credits: message.credits,
        cod: message.cod,
        attachments: application_attachments,
        returnable: message.returnable,
        claimable: message.claimable,
        content_digest,
    })
}
