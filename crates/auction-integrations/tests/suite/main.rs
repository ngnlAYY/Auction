//! MoogleMail 与论坛适配器的回环替身与离线页面回归。

// 测试夹具的固定值失败即测试失败；不对测试装配伪造回退。
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod consignment_envelope;
mod consignment_settlement_templates;
mod forum_double;
mod mooglemail_double;
mod rt2_rts_shape;
