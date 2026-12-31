//! 寄售收件与代管的 PostgreSQL 适配器。
//!
//! 预约、整封接受、取得后挂牌、代管控制与季任务都在 4K 的同一顶层事务里写业务 SQL；
//! 隔离/外写端口复用 `accept_items_in_tx` 与 `apply_take_custody_in_tx`。

mod controls;
pub(crate) mod crypto;
mod items;
pub(crate) mod outcome;
pub(crate) mod poll;
mod poll_prefix;
pub(crate) mod primitives;
pub(crate) mod replay;
pub(crate) mod repository;
mod reservations;
mod residual_close;
mod season_end;
mod season_task;
mod seasons;
mod take_season_close;
#[cfg(feature = "test-db")]
pub mod test_access;
mod transaction;

pub(crate) use crate::database::consignment::custody::apply_take_custody_in_tx;
pub use auction_application::consignment::{
    ReservationSecretAad, ReservationSecretCrypto, ReservationSecretCryptoError,
    SealedReservationSecret,
};
pub(crate) use items::accept_items_in_tx;
pub use repository::{DepositRepository, DepositSettings};
