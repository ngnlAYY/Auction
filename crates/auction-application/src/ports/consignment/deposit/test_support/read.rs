//! 内存假实现的读取端口：状态、本人指引与 Admin 隔离详情都没有用例经过，只返回不可用。

use std::future;

use uuid::Uuid;

use super::FakeDepositStore;
use crate::ports::consignment::deposit::{
    AdminDepositDetail, AdminDepositQuery, DepositRead, DepositStatus, OwnedDepositInstructions,
};
use crate::ports::consignment::{ConsignmentError, ConsignmentFuture};

impl DepositRead for FakeDepositStore {
    fn status(&self) -> ConsignmentFuture<'_, DepositStatus> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }

    fn instructions(
        &self,
        _seller: auction_domain::UserId,
        _listing_id: Uuid,
    ) -> ConsignmentFuture<'_, Option<OwnedDepositInstructions>> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }

    fn quarantine(
        &self,
        _query: AdminDepositQuery,
    ) -> ConsignmentFuture<'_, Option<AdminDepositDetail>> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }
}
