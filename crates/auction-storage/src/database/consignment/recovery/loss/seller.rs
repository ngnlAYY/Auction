//! 卖家本人损失回执读端口的存储实现。
//!
//! 只读、不取锁、不写任何表；按卖家过滤，非本人与不存在同为 `None`（不变量 7）。记录本身不含私有
//! 说明、证据或金额。

use auction_application::consignment::{
    ConsignmentFuture, SellerLossCaseRead, SellerLossCaseRecord,
};
use auction_domain::{ConsignmentPositionId, UserId};
use uuid::Uuid;

use super::reads::seller_loss_case;
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;

impl SellerLossCaseRead for DatabaseStore {
    fn seller_loss_case(
        &self,
        seller_user_id: UserId,
        position_id: Uuid,
    ) -> ConsignmentFuture<'_, Option<SellerLossCaseRecord>> {
        Box::pin(async move {
            let position_id = ConsignmentPositionId::from_uuid(position_id);
            seller_loss_case(self.pool(), seller_user_id, position_id)
                .await
                .map_err(WriteError::into_application)
        })
    }
}
