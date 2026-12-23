//! RT2（退件接管的两道门与退件 Take 写前失败的去向）的 PG18 回归。
//!
//! - `production_shape`：按线上真实退件形状核对接管门的正反例、并发与库层约束；
//! - `take_settle`：写前准备失败的两条持久化出口（放回重试、转人工核对）；
//! - `loss_path`：两条出口各自对灭失链的影响；
//! - `order_exits`：从购买到接管之后分流的端到端（多轮补寄、未付款不退款、已付款退款一次）。

mod loss_path;
pub(in crate::consignment) mod order_exits;
mod production_shape;
mod take_settle;
