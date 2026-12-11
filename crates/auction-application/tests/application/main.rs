//! auction-application 的集成测试入口：各子模块按主题划分，共用一个测试二进制，只链接一次。

// 集成测试目标只含测试代码，断言直接解包。
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod admin_forum_preview;
mod claim_consistency;
mod cod_receipt;
mod competition_service;
mod delivery_admin_guard;
mod equipment_conflict;
mod forum_colors;
mod identity_vectors;
mod mail_notice_budget;
mod mail_projection;
mod notification_catalog;
mod operations_alert_console;
mod operations_alert_model;
mod outbid_notice;
mod runtime_fingerprint;
mod runtime_worker_rules;
mod sent_admission;
mod settlement_return_routing;
mod settlement_returns;
mod support;
