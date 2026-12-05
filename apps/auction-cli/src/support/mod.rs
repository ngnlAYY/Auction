//! 命令共用的文件安全、摘要、子进程与输入校验工具；不承载业务规则。

pub(crate) mod digest;
pub(crate) mod files;
pub(crate) mod process;
#[cfg(test)]
pub(crate) mod temp_root;
pub(crate) mod text;
