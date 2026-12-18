//! 按限界上下文的自然模块层级。

pub mod admin;
pub mod auction;
pub mod consignment;
pub mod core;
pub mod delivery;
pub mod external_accounts;
pub mod feedback;
pub mod forum;
pub mod lot_watch;
pub mod mail;
pub mod mail_templates;
pub mod observability;
pub mod operations;
pub mod player_notifications;
pub mod public;
pub mod realtime;
pub mod reconciliation;
pub mod recovery;
pub mod runtime_switches;
pub mod scheduling;
pub mod settlement;
#[cfg(test)]
pub(crate) mod test_support;
