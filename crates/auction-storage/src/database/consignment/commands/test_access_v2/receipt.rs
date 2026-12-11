//! 测试回执包装对 v2 回执 trait 的委托。

use auction_application::consignment::{DepositOperation, ListingStateChange, ReceiptDisposition};
use auction_domain::CommandId;
use serde_json::Value;

use super::TestDepositReceipt;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::receipts_v2::DepositReceipt;

/// 对 12 种回执变体逐一展开同一表达式，`$inner` 绑定到内层回执。
macro_rules! each_receipt {
    ($value:expr, $inner:ident => $body:expr) => {
        match $value {
            TestDepositReceipt::Reservation($inner) => $body,
            TestDepositReceipt::ReservationRetired($inner) => $body,
            TestDepositReceipt::Envelope($inner) => $body,
            TestDepositReceipt::Observation($inner) => $body,
            TestDepositReceipt::Recheck($inner) => $body,
            TestDepositReceipt::Release($inner) => $body,
            TestDepositReceipt::Start($inner) => $body,
            TestDepositReceipt::Proof($inner) => $body,
            TestDepositReceipt::Withdraw($inner) => $body,
            TestDepositReceipt::OperationsHold($inner) => $body,
            TestDepositReceipt::SeasonNotice($inner) => $body,
            TestDepositReceipt::SeasonClose($inner) => $body,
        }
    };
}

impl DepositReceipt for TestDepositReceipt {
    fn operation(&self) -> DepositOperation {
        each_receipt!(self, receipt => receipt.operation())
    }

    fn status(&self) -> i16 {
        each_receipt!(self, receipt => receipt.status())
    }

    fn disposition(&self) -> ReceiptDisposition {
        each_receipt!(self, receipt => receipt.disposition())
    }

    fn command_id(&self) -> CommandId {
        each_receipt!(self, receipt => receipt.command_id())
    }

    fn body(&self) -> Value {
        each_receipt!(self, receipt => receipt.body())
    }

    fn listing_changes(&self) -> Vec<ListingStateChange> {
        each_receipt!(self, receipt => receipt.listing_changes())
    }

    fn decode(stored: &StoredReceipt) -> Result<Self, WriteError> {
        Self::decode_stored(stored)
    }
}
