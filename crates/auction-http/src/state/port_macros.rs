//! Public/Admin state 共用的端口访问器与注入器宏，只展开成与手写完全相同的方法。

/// 生成 `Option<&端口>` 访问器：端口缺失时返回 `None`，由 handler 映射为依赖不可用。
macro_rules! port_accessors {
    ($($name:ident: $($field:ident).+ => $port:ty;)+) => {$(
        pub(crate) fn $name(&self) -> Option<&$port> {
            self.$($field).+.as_deref()
        }
    )+};
}

/// 生成把 `Arc<端口>` 存入 `Some` 字段的 `with_*` 注入器，文档注释随条目透传。
macro_rules! port_injectors {
    ($($(#[$doc:meta])* $name:ident => $field:ident: $port:ty;)+) => {$(
        $(#[$doc])*
        pub fn $name(mut self, port: Arc<$port>) -> Self {
            self.$field = Some(port);
            self
        }
    )+};
}
