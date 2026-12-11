//! PG18 测试：Sale 已占代 g 后的撤回（追加 g+1 撤回代）、重列（g+1 重列代）与第二位买家购买、退款调用
//! （资金写端）与 committed -> in_custody 回库边。
//!
//! 夹具：先走真实写端取得并上架 main 件，再用一条事务写入“Sale 已占代 1、position committed、挂单
//! 止售为 held_off_market”的存量——该状态的挂单 sale_pending -> held_off_market 数据库边尚无 owner，
//! 只能这样构造；构造不关触发器、不删约束。

mod fixture;
mod recall_edge;
pub(in crate::consignment) mod refund_call;
mod relist;
mod unknown_dispatch;
mod withdrawal;

pub(super) use fixture::{
    BUYER_3, Closure, HOLD, PRICE, World, closure_sql, command_id, database_time, id, seller,
    unknown_refund_sql,
};
