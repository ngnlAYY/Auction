//! 寄售状态出口的 PG18 集成测试：sale_pending 的退款、季末与灭失出口，季末取消预约，以及邮件工作与
//! 隔离解除的收口路径。各文件按出口划分，夹具复用既有目录的真实写序。

mod carrier_unpaid;
mod cash_proof;
mod disposition_recovery;
mod late_take;
mod quarantine_identity_flip;
mod quarantine_release;
mod refund_exits;
pub(in crate::consignment) mod refund_gate;
mod reservation_release;
mod return_take_retry;
mod schema_edges;
mod season_residual;
mod unsent_handoff_exits;
