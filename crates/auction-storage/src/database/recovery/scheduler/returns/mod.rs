//! Recovery 退回履约记录与下一步 action 建立；子模块承载编排、证据、校验、幂等写入和行映射，
//! record_return_postgres 仍是唯一事务入口，外部副作用由后续 delivery owner 负责。

mod action;
mod handoff;
mod mapping;
mod model;
pub(in crate::database::recovery::scheduler) mod record;
mod validation;

pub(crate) use handoff::{RecoveryHandoff, RecoveryHandoffError, handoff_recovery_return_in_tx};
