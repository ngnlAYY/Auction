//! Delivery outbox 的领取、外部发送、租约续期和终态落库；
//! 外部结果未知时保留安全失败语义并进入持久化对账，不能凭本地超时推断远端未写入。
//!
//! 子模块：`cycle`（轮次领取与在途编排）、`dispatch`（单个 claim 发送）、`handoff`（只读准备 / fence /
//! 未开始释放）、`report`（批次计量与本轮领取排除集），以及租约、通知指标和提交后唤醒适配。

pub(super) mod cycle;
mod dispatch;
mod handoff;
mod lease;
mod notification;
mod report;
mod wakeup;

pub(super) use wakeup::run as run_delivery_wakeup;

#[cfg(test)]
mod cash_holds;
#[cfg(test)]
mod dispatch_tests;
#[cfg(test)]
mod tests;
