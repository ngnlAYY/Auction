//! MoogleMail 回环替身加真实投递 transport 的外部时序回归。单独成一个目标：退件领取用例依赖
//! 客户端超时与远端延迟的先后，不与其他解析用例同进程并行。

// 测试夹具的固定值失败即测试失败；不对测试装配伪造回退。
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod returned_take_timing;
mod sent_recall;
mod support;
