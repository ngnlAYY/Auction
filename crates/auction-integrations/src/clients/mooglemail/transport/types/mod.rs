//! MoogleMail delivery 的 payload、模板和 transport 状态模型。

mod delivery;
mod settlement;
mod templates;
mod transport;

/// 通用投递（通知与结算）的冻结载荷版本。
pub(crate) const MAIL_DELIVERY_SCHEMA_VERSION: u8 = 1;

pub(crate) use delivery::{ActionExpectation, MailDeliveryPayload};
pub(crate) use settlement::{
    SettlementDeliveryPayload, SettlementEquipmentSecretReference, SettlementReturnWirePayload,
    SettlementSendWirePayload,
};
pub use templates::MoogleMailNotificationTemplates;
pub use transport::MoogleMailDeliveryTransport;
