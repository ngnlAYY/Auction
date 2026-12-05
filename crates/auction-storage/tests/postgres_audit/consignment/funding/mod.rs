//! 镜像 postgres 目标 `funding` 目录的资金夹具，以及 `[ST-P1-19]` 资金审计故障测试。

mod audit_failure;
// 镜像 postgres 目标的同名夹具（符号链接）；其余条目只由原目标的测试使用。
#[allow(dead_code)]
pub(super) mod fixture;
