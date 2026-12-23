//! 退件接管的 PG18 测试：按 K 接管、Take 起写的唯一许可与 fence 顺序、消费与资金回补。
//!
//! 只测核心规则：资产外写（起写许可只发一次）、金额与资金（回补同事务）、命令幂等、并发与原子性、
//! 安全边界；夹具复用现金退款存量。

mod acquire;
mod consume;
mod fence;
pub mod fixture;
mod intake_effects;
mod poll_origin;
mod release;
mod release_reads;
mod rt1_subject_digest;
pub(in crate::consignment) mod rt2;
mod season_take;
mod stock_probe;
mod take_work;
