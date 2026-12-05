//! 预约退休：锁内阶段与令牌、实物占用的同事务释放。

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, ExpireReservationCommand, ReservationInvalidation,
    ReservationRetired,
};
use auction_domain::consignment::{ListingEquipmentIdentity, ListingState};
use sqlx::Row;
use uuid::Uuid;

use super::super::outcome::{FirstOutcome, reject};
use super::super::primitives::{current_snapshot, next_version, service_control};
use super::super::repository::DepositRepository;
use crate::database::consignment::commands::DepositWriter;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::eligibility::claims::release_reservation;

pub(crate) struct ExpireChildren {
    reservation_id: Uuid,
    reason: &'static str,
    command_id: Uuid,
    retired_at: auction_time::Timestamp,
    identity: ListingEquipmentIdentity,
}

pub(crate) async fn expire_stage(
    _repository: &DepositRepository,
    command: &ExpireReservationCommand,
    mut writer: DepositWriter<'_, '_, '_>,
    now: auction_time::Timestamp,
) -> Result<FirstOutcome<ReservationRetired, ExpireChildren>, WriteError> {
    let row = sqlx::query(
        "SELECT listing_id, generation, expires_at, state
         FROM public.consignment_deposit_reservations WHERE id = $1 FOR UPDATE",
    )
    .bind(command.reservation_id)
    .fetch_optional(writer.connection())
    .await?;
    let Some(row) = row else {
        return reject(writer, DepositBusinessRejection::ListingNotActive, now).await;
    };
    let listing_id: Uuid = row.try_get("listing_id")?;
    let generation: i64 = row.try_get("generation")?;
    let state: String = row.try_get("state")?;
    let expires_at: auction_time::Timestamp = row.try_get("expires_at")?;
    if u64::try_from(generation).ok() != Some(command.generation) {
        return reject(writer, DepositBusinessRejection::StaleVersion, now).await;
    }
    if state != "active" {
        return reject(writer, DepositBusinessRejection::ListingNotActive, now).await;
    }
    match command.invalidation {
        ReservationInvalidation::Cancelled { .. } => {
            // 裁定：cancel 只能作为 withdraw/admin_delist 的随附事实，expire 不能单独声明。
            return reject(writer, DepositBusinessRejection::ActionNotAllowed, now).await;
        }
        ReservationInvalidation::Expired { expires_at: provided } => {
            if provided != expires_at || now < expires_at {
                return reject(writer, DepositBusinessRejection::ActionNotAllowed, now).await;
            }
        }
        ReservationInvalidation::ServiceDisabled { service_epoch } => {
            let Some(control) = service_control(writer.connection()).await? else {
                return Err(ConsignmentError::Unavailable.into());
            };
            if control.admitting || u64::try_from(control.enabled_epoch).ok() != Some(service_epoch)
            {
                return reject(writer, DepositBusinessRejection::ActionNotAllowed, now).await;
            }
        }
        // 裁定：000134 没有独立的身份失效事实表，`fact_id` 只是调用方给的 UUID，无法证明
        // 身份真的失效，任意 UUID 不能退休仍然有效的预约。身份失效须由 `admin_delist` 等
        // 挂单命令随附退休（P4M.fix3）；`expire_reservation` 单独声明时失败关闭。
        ReservationInvalidation::IdentityLost { .. } => {
            return reject(writer, DepositBusinessRejection::ActionNotAllowed, now).await;
        }
    }
    let Some(current) =
        super::super::primitives::lock_listing(writer.connection(), listing_id).await?
    else {
        return reject(writer, DepositBusinessRejection::ListingNotActive, now).await;
    };
    // 季末关闭或挂单到期可先于 Worker 退休到期预约；终态或已过期的挂单不再伪造版本或事件
    // （不变量 2、6；[ST-P1-17b]）。
    if current.snapshot.state == ListingState::AwaitingDeposit && now < current.snapshot.expires_at
    {
        let projection = next_version(current_snapshot(&current))?;
        writer
            .stage_listing_update(
                &current,
                projection,
                current.current_snapshot_id,
                "reservation_retired",
                None,
                now,
            )
            .await?;
    }
    let receipt = ReservationRetired::new(command.command_id, command.reservation_id);
    writer.finish(receipt.clone(), now).await?;
    Ok(FirstOutcome::Accepted {
        receipt,
        children: ExpireChildren {
            reservation_id: command.reservation_id,
            reason: command.invalidation.kind(),
            command_id: command.command_id.as_uuid(),
            retired_at: now,
            identity: current.identity.equipment,
        },
    })
}

pub(crate) async fn expire_children(
    connection: &mut sqlx::PgConnection,
    children: ExpireChildren,
) -> Result<(), WriteError> {
    sqlx::query(
        "UPDATE public.consignment_deposit_reservations
         SET state = 'retired', retired_at = $2, reason = $3, last_command_id = $4
         WHERE id = $1 AND state = 'active'",
    )
    .bind(children.reservation_id)
    .bind(children.retired_at)
    .bind(children.reason)
    .bind(children.command_id)
    .execute(&mut *connection)
    .await?;
    // 不变量 2、7：退休预约的令牌不再可解封，正文只留在受控外写记录之外。
    sqlx::query(
        "UPDATE public.consignment_reservation_secrets
         SET ciphertext = NULL, nonce = NULL, encryption_key_id = NULL, fingerprint = NULL,
             retired_at = $2, updated_at = $2
         WHERE reservation_id = $1 AND retired_at IS NULL",
    )
    .bind(children.reservation_id)
    .bind(children.retired_at)
    .execute(&mut *connection)
    .await?;
    release_reservation(
        connection,
        &children.identity,
        children.reservation_id,
        children.retired_at,
    )
    .await
}
