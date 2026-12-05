//! 通过真实 Axum 路由验证寄售 HTTP 契约，应用用例接进程内假端口。

mod direct;
mod fixtures;
mod input;
mod mutations;
mod reads;
pub(in crate::public::consignment) mod sessions;
mod tracing;
