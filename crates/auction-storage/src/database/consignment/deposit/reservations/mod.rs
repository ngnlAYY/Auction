//! 预约签发、换发与退休的 PostgreSQL 写入。
//!
//! 端口实现与只读预读在本模块；签发与退休的锁内阶段及同事务子事实在同级 `issue`、`expire`。

mod expire;
mod issue;

pub(super) use expire::{expire_children, expire_stage};
pub(super) use issue::{issue_children, issue_stage};

use std::collections::BTreeSet;

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, DepositActor, DepositOperation, ExpireReservationCommand,
    IssueReservationCommand, ReservationReceipt, ReservationRetired, ReservationStore,
};
use auction_application::core::RequestHash;
use auction_domain::CommandId;
use auction_domain::SettlementWorld;
use auction_domain::UserId;
use auction_domain::consignment::ListingEquipmentIdentity;
use sqlx::Row;
use uuid::Uuid;

use super::outcome::{FirstOutcome, PortOutcome, replay};
use super::primitives::{database_now, pre_read_identity};
use super::repository::DepositRepository;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::{DepositArbitration, DepositTarget};
use crate::database::consignment::commands::session::{LockKeys, with_deposit_transaction};
use crate::database::consignment::listings::projection::ListingLockIdentity;

impl ReservationStore for DepositRepository {
    fn issue_reservation(
        &self,
        command: IssueReservationCommand,
    ) -> ConsignmentFuture<'_, ReservationReceipt> {
        Box::pin(async move {
            if command.command_id.as_uuid().is_nil() {
                return Err(ConsignmentError::InvalidCommandId);
            }
            if command.listing_id.is_nil() {
                return Err(ConsignmentError::InvalidListingId);
            }
            let identity = pre_read_identity(self.store(), command.listing_id)
                .await
                .map_err(WriteError::into_application)?;
            let mut sellers = BTreeSet::from([command.seller_user_id.as_uuid()]);
            if let Some(identity) = &identity {
                sellers.insert(identity.seller_user_id);
            }
            let sellers: Vec<_> = sellers.into_iter().collect();
            let equipment: Vec<_> =
                identity.iter().map(|identity| identity.equipment.clone()).collect();
            let input = (self, command, sellers, equipment);
            let keys = LockKeys {
                command_id: input.1.command_id.as_uuid(),
                sellers: &input.2,
                equipment: &input.3,
            };
            with_deposit_transaction(
                self.store(),
                keys,
                &[],
                &input,
                |(repository, command, sellers, equipment), tx| {
                    Box::pin(async move {
                        tx.ensure_lock_set(sellers, equipment, &[])?;
                        match tx
                            .arbitrate(
                                DepositActor::PublicUser(command.seller_user_id),
                                DepositOperation::IssueReservation,
                                DepositTarget::Listing(command.listing_id),
                                command.request_hash,
                                command.request_id.as_deref(),
                            )
                            .await?
                        {
                            DepositArbitration::Replay(stored) => replay(&stored),
                            DepositArbitration::First(mut writer) => {
                                let now = database_now(writer.connection()).await?;
                                match issue_stage(repository, command, writer, now).await? {
                                    FirstOutcome::Rejected(rejection) => {
                                        Ok(PortOutcome::Rejected(rejection))
                                    }
                                    FirstOutcome::Accepted { receipt, children } => {
                                        issue_children(tx.connection(), children).await?;
                                        Ok(PortOutcome::Accepted(receipt))
                                    }
                                }
                            }
                        }
                    })
                },
            )
            .await
            .map_err(WriteError::into_application)?
            .into_result()
        })
    }

    fn expire_reservation(
        &self,
        command: ExpireReservationCommand,
    ) -> ConsignmentFuture<'_, ReservationRetired> {
        Box::pin(async move {
            if command.command_id.as_uuid().is_nil() {
                return Err(ConsignmentError::InvalidCommandId);
            }
            let identity = pre_read_reservation(self.store(), command.reservation_id)
                .await
                .map_err(WriteError::into_application)?;
            let sellers: Vec<_> =
                identity.iter().map(|(_, identity)| identity.seller_user_id).collect();
            let equipment: Vec<_> =
                identity.iter().map(|(_, identity)| identity.equipment.clone()).collect();
            let input = (self, command, sellers, equipment);
            let keys = LockKeys {
                command_id: input.1.command_id.as_uuid(),
                sellers: &input.2,
                equipment: &input.3,
            };
            with_deposit_transaction(
                self.store(),
                keys,
                &[],
                &input,
                |(repository, command, sellers, equipment), tx| {
                    Box::pin(async move {
                        tx.ensure_lock_set(sellers, equipment, &[])?;
                        match tx
                            .arbitrate(
                                DepositActor::Worker,
                                DepositOperation::ExpireReservation,
                                DepositTarget::Reservation(command.reservation_id),
                                command.request_hash,
                                None,
                            )
                            .await?
                        {
                            DepositArbitration::Replay(stored) => replay(&stored),
                            DepositArbitration::First(mut writer) => {
                                let now = database_now(writer.connection()).await?;
                                match expire_stage(repository, command, writer, now).await? {
                                    FirstOutcome::Rejected(rejection) => {
                                        Ok(PortOutcome::Rejected(rejection))
                                    }
                                    FirstOutcome::Accepted { receipt, children } => {
                                        expire_children(tx.connection(), children).await?;
                                        Ok(PortOutcome::Accepted(receipt))
                                    }
                                }
                            }
                        }
                    })
                },
            )
            .await
            .map_err(WriteError::into_application)?
            .into_result()
        })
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
            command_id.as_uuid(),
            listing_id,
            request_hash,
        ))
    }
}

pub(super) async fn pre_read_reservation(
    store: &crate::database::DatabaseStore,
    reservation_id: Uuid,
) -> Result<Option<(Uuid, ListingLockIdentity)>, WriteError> {
    let row = sqlx::query(
        "SELECT r.listing_id, l.seller_user_id, l.world_id, l.external_equipment_id
         FROM public.consignment_deposit_reservations r
         JOIN public.consignment_listings l ON l.id = r.listing_id
         WHERE r.id = $1",
    )
    .bind(reservation_id)
    .fetch_optional(store.pool())
    .await?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some((
        row.try_get("listing_id")?,
        ListingLockIdentity {
            // 预约只属于寄售挂单，卖家必然是本站账户。
            seller_user_id: row.try_get("seller_user_id")?,
            seller_game_name: None,
            equipment: ListingEquipmentIdentity::new(
                row.try_get("world_id")?,
                row.try_get("external_equipment_id")?,
            )?,
        },
    )))
}

fn parse_world(value: &str) -> Result<SettlementWorld, WriteError> {
    auction_domain::consignment::parse_settlement_world(value)
        .ok_or_else(|| WriteError::invariant("consignment_reservation_world"))
}
