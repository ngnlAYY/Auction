//! 卖家撤回意愿与 Admin 运营止售的 PostgreSQL 写入。

mod children;
mod stages;

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, CustodyControlStore, DepositActor, DepositOperation,
    OperationsHoldReceipt, ReleaseOperationsHoldCommand, SetOperationsHoldCommand,
    WithdrawDepositCommand, WithdrawDepositReceipt,
};
use auction_application::core::RequestHash;
use auction_domain::{CommandId, ConsignmentListingId};
use uuid::Uuid;

use super::repository::DepositRepository;
use super::transaction::deposit_command;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::DepositTarget;
use crate::database::consignment::listings::projection::pre_read_listing_identity;
use stages::{
    hold_children, hold_stage, release_children, release_stage, withdrawal_children,
    withdrawal_stage,
};

impl CustodyControlStore for DepositRepository {
    fn request_withdrawal(
        &self,
        command: WithdrawDepositCommand,
    ) -> ConsignmentFuture<'_, WithdrawDepositReceipt> {
        Box::pin(async move {
            if command.command_id.as_uuid().is_nil() {
                return Err(ConsignmentError::InvalidCommandId);
            }
            let identity = pre_read_listing_identity(self.store(), command.listing_id)
                .await
                .map_err(WriteError::into_application)?;
            let sellers: Vec<_> = identity.iter().map(|id| id.seller_user_id).collect();
            let equipment: Vec<_> = identity.iter().map(|id| id.equipment.clone()).collect();
            deposit_command!(
                self, command, sellers, equipment,
                actor: DepositActor::PublicUser(command.seller_user_id),
                op: DepositOperation::Withdraw,
                target: DepositTarget::Listing(command.listing_id),
                request_id: command.request_id.as_deref(),
                stage: |repository, writer| withdrawal_stage(repository, command, writer),
                children: withdrawal_children,
            )
        })
    }

    fn set_operations_hold(
        &self,
        command: SetOperationsHoldCommand,
    ) -> ConsignmentFuture<'_, OperationsHoldReceipt> {
        Box::pin(async move {
            if command.command_id.as_uuid().is_nil() {
                return Err(ConsignmentError::InvalidCommandId);
            }
            let identity = pre_read_listing_identity(self.store(), command.listing_id)
                .await
                .map_err(WriteError::into_application)?;
            let sellers: Vec<_> = identity.iter().map(|id| id.seller_user_id).collect();
            let equipment: Vec<_> = identity.iter().map(|id| id.equipment.clone()).collect();
            deposit_command!(
                self, command, sellers, equipment,
                actor: DepositActor::Admin(command.admin_actor.clone()),
                op: DepositOperation::AdminDelist,
                target: DepositTarget::Listing(command.listing_id),
                request_id: command.request_id.as_deref(),
                stage: |repository, writer| hold_stage(repository, command, writer),
                children: hold_children,
            )
        })
    }

    fn release_operations_hold(
        &self,
        command: ReleaseOperationsHoldCommand,
    ) -> ConsignmentFuture<'_, OperationsHoldReceipt> {
        Box::pin(async move {
            if command.command_id.as_uuid().is_nil() {
                return Err(ConsignmentError::InvalidCommandId);
            }
            let identity = pre_read_listing_identity(self.store(), command.listing_id)
                .await
                .map_err(WriteError::into_application)?;
            let sellers: Vec<_> = identity.iter().map(|id| id.seller_user_id).collect();
            let equipment: Vec<_> = identity.iter().map(|id| id.equipment.clone()).collect();
            deposit_command!(
                self, command, sellers, equipment,
                actor: DepositActor::Admin(command.admin_actor.clone()),
                op: DepositOperation::ReleaseOperationsHold,
                target: DepositTarget::Listing(command.listing_id),
                request_id: command.request_id.as_deref(),
                stage: |repository, writer| release_stage(repository, command, writer),
                children: release_children,
            )
        })
    }

    fn replay_set_operations_hold(
        &self,
        admin_actor: String,
        command_id: CommandId,
        listing_id: Uuid,
        request_hash: RequestHash,
    ) -> ConsignmentFuture<'_, Option<OperationsHoldReceipt>> {
        Box::pin(async move {
            if command_id.as_uuid().is_nil() {
                return Err(ConsignmentError::InvalidCommandId);
            }
            if listing_id.is_nil() {
                return Err(ConsignmentError::InvalidListingId);
            }
            super::replay::replay_set_operations_hold(
                self.store(),
                &admin_actor,
                command_id,
                ConsignmentListingId::from_uuid(listing_id),
                request_hash,
            )
            .await
        })
    }
}
