//! 寄售合同义务图的存储适配：单事务图写入与来源加载。
//!
//! 与拍卖义务共用 `settlement_obligations` 与履约表，但来源是 `consignment_contracts`；通用拍卖
//! 领取只认 `contract_id IS NULL`，寄售义务由 `consignment::dispatch` 领取。

pub(crate) mod graph;
mod policy;
mod source;

pub(super) use source::{SourceLoadError, load_obligation};
