//! Recovery action 投递状态推进与结果观察的模块装配；pending → prepared → enqueued 的身份推进和
//! 终态证明由子模块负责，本模块只保留稳定出口。

pub(in crate::database::recovery::scheduler) mod activation;
pub(in crate::database::recovery::scheduler) mod observation;
pub(in crate::database::recovery::scheduler) mod prepare;
