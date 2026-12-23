//! 投递 outbox、载荷列、发送类别投影、Admin 列表的缺省与扩展投影、出站分类开关、玩家通知预检
//! 退役、资产冲突排除（含结算正文变量形状）、发送围栏收口、现金围栏对证据拒绝原因的分类、围栏结论
//! 经真实 Worker 运行时收口的贯通用例、邮件投稿 take 与回执并存时的闭合用例、提交后唤醒与
//! 投递台对不存在投递的 NotFound 分类、投递台人工动作在恢复与领取边界上的守卫，以及冻结资金账户上
//! 人工 Sent 确认（含租约过期的结果未知与寄出证明自检）的 PostgreSQL 18 用例。

mod account_notices;
mod admin_not_found;
mod admin_projection;
mod category_projection;
mod disposition;
mod disposition_work;
mod evidence_rejections;
mod expired_metrics;
mod fence;
mod guard_recovery;
mod intake_closure;
mod mail_commit_wakeup;
mod notice_conflicts;
mod payload_columns;
mod recipient_renames;
mod send_classes;
mod sent_confirmation_frozen;
mod settlement_shapes;
mod worker_fence;
mod world_ready_claim;
