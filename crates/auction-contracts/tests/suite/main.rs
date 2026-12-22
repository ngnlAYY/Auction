//! wire 契约的集成测试：共用夹具往返、严格性、脱敏与字段白名单。

// 集成测试目标只含测试代码，断言直接解包。
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[macro_use]
mod support;

mod admin_pagination;
mod consignment;
mod consignment_v2;
mod interaction_v2;
mod listing_v2_reads;
mod orders_v2;
mod rights_wire;
