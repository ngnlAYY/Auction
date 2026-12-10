//! 论坛主题读取、固定楼层校验、身份解析和目录/系统日志刷新。
//!
//! - `scan`：单轮分页读取、回帖命令消费与系统日志投影。
//! - `refresh`：目录、续页与系统日志的渲染、发布和提交。
//! - `layout`：固定楼层身份校验与系统日志条目构造。
//! - `proof`：未知写入的只读证明与写前意图登记守卫。
//! - `schedule`：下一次扫描时刻与 Final 阶段读取节奏（含失败重试与重复领取的排期）。

mod layout;
mod proof;
mod refresh;
pub(super) mod scan;
pub(super) mod schedule;
