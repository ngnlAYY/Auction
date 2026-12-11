//! PG18 测试：Admin 订单 resolve 的动作闭集、退款类处置只经资金写端、相反付款拒绝，
//! 补寄只开新轮且上一轮须已明确封闭，recheck 只排持久工作，账本与处置表的数据库守卫，
//! 订单列表按订单态筛选时跨批扫描的分页与总数，以及订单持久行的权限、索引筛选与补齐重算。
//!
//! 只测核心规则：金额与资金（退款一次、相反付款零资金痕迹）、命令幂等（同 ID 重放、异请求冲突）、
//! 资产外写（补寄不自动开轮）、安全边界（失败关闭、数据库最后一道门）。

mod effects;
mod evidence;
mod fixture;
mod head_acl;
mod read_plans;
mod redispatch;
mod resolve;
mod schema;
mod state_heads;
mod state_scan;

pub(super) use fixture::{ADMIN, command, count, ledger_of, rejection, resolve_input, service};
