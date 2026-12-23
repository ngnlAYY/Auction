//! PostgreSQL 18 集成测试入口；由 `test-db` feature 控制。
//! 这里的 crate 级 `cfg` 已覆盖全部子模块，子模块不再重复声明。

// 集成测试目标只含测试代码，断言直接解包。
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(feature = "test-db")]

mod consignment;
mod perf;
mod public_lots;
mod support;

mod admin_auctions;
mod admin_runtime_commands;
mod alert_entry_equivalence;
mod alert_plans;
mod asset_locks;
mod asset_reconciliation;
mod auction_write_queue;
mod audit_list_plans;
mod bid_cross_lot;
mod bid_log_proxies;
mod bidder_identity_name_conflict;
mod bidder_name_release;
mod collection_cod;
mod collection_wait;
mod credential_commands;
mod delivery;
mod disposition_reads;
mod event_replay;
mod feedback;
mod fixed_post_write_intent;
mod forum_reply_targets;
mod forum_sync_preview;
mod fulfillment;
mod funds_preview;
mod key_rotation;
mod lookup_indexes;
mod lot_watch;
mod mail_intake_resale;
mod mail_templates;
mod mailbox_sweep;
mod maintenance_evidence;
mod migration_compatibility;
mod migration_integrity;
mod operations_alert;
mod payment_default;
mod poll_lease_fence;
mod poll_operator_skips;
mod realtime_relay;
mod realtime_sequence;
mod recovery_confirm;
mod recovery_return_intake;
mod recovery_returns;
mod reply_command_closure;
mod retention_dry_run;
mod retention_purge;
mod runtime_privileges;
mod runtime_switches;
mod schedule_rounds;
mod settlement;
mod settlement_fulfillment_codes;
mod settlement_returns;
mod shutdown_window;
mod site_documents;
mod snapshot_timezone;
mod status_closed_sets;
mod storage;
