//! 预约签发与换发的 PostgreSQL 写入。
//!
//! 端口实现与只读预读在本模块；签发的锁内阶段及同事务子事实在同级 `issue`。

mod issue;

pub(super) use issue::{issue_children, issue_stage};

use std::collections::BTreeSet;

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, DepositActor, DepositOperation, IssueReservationCommand,
    ReservationReceipt, ReservationStore,
};
use auction_application::core::RequestHash;
use auction_domain::{CommandId, ConsignmentListingId, UserId, World};
use auction_time::Timestamp;
use uuid::Uuid;

use super::primitives::database_now;
use super::repository::DepositRepository;
use super::transaction::deposit_command;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::DepositTarget;
use crate::database::consignment::listings::projection::pre_read_listing_identity;

impl ReservationStore for DepositRepository {
    fn issue_reservation(
        &self,
        command: IssueReservationCommand,
    ) -> ConsignmentFuture<'_, ReservationReceipt> {
        Box::pin(self.run_issue(command, None))
    }

    fn replay_issue_reservation(
        &self,
        seller_user_id: UserId,
        command_id: CommandId,
        listing_id: Uuid,
        request_hash: RequestHash,
    ) -> ConsignmentFuture<'_, Option<ReservationReceipt>> {
        Box::pin(super::replay::replay_issue_reservation(
            self.store(),
            seller_user_id,
            command_id,
            ConsignmentListingId::from_uuid(listing_id),
            request_hash,
        ))
    }
}

impl DepositRepository {
    /// 签发预约。`at` 只由测试固定锁后时刻；生产入口传 `None`，取数据库时钟。
    pub(super) async fn run_issue(
        &self,
        command: IssueReservationCommand,
        at: Option<Timestamp>,
    ) -> Result<ReservationReceipt, ConsignmentError> {
        if command.command_id.as_uuid().is_nil() {
            return Err(ConsignmentError::InvalidCommandId);
        }
        if command.listing_id.is_nil() {
            return Err(ConsignmentError::InvalidListingId);
        }
        let identity = pre_read_listing_identity(self.store(), command.listing_id)
            .await
            .map_err(WriteError::into_application)?;
        let mut sellers = BTreeSet::from([command.seller_user_id.as_uuid()]);
        if let Some(identity) = &identity {
            sellers.insert(identity.seller_user_id);
        }
        let sellers: Vec<_> = sellers.into_iter().collect();
        let equipment: Vec<_> =
            identity.iter().map(|identity| identity.equipment.clone()).collect();
        deposit_command!(
            self, command, sellers, equipment,
            actor: DepositActor::PublicUser(command.seller_user_id),
            op: DepositOperation::IssueReservation,
            target: DepositTarget::Listing(command.listing_id),
            request_id: command.request_id.as_deref(),
            stage: |repository, mut writer| {
                let now = match at {
                    Some(at) => at,
                    None => database_now(writer.connection()).await?,
                };
                issue_stage(repository, command, writer, now)
            },
            children: issue_children,
        )
    }
}

fn parse_world(value: &str) -> Result<World, WriteError> {
    World::from_name(value).ok_or_else(|| WriteError::invariant("consignment_reservation_world"))
}
