//! 论坛主题读取、固定楼层校验、身份解析和目录/系统日志刷新。
//!
//! 子模块：`scan`（分页读取、回帖命令消费）、`refresh`（目录与系统日志发布）、`layout`（固定楼层校验）、
//! `proof`（未知写入的只读证明与写前意图守卫）、`schedule`（下一次扫描时刻与 Final 阶段节奏）、
//! `unexecuted`（不会执行的命令在账本里的收口）。

mod layout;
mod proof;
mod refresh;
pub(super) mod scan;
pub(super) mod schedule;
mod unexecuted;
