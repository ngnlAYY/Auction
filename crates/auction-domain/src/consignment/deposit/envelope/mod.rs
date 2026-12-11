//! 寄售原信的整封决定：类型闭集、纯函数与测试。

mod decision;
mod limits;
mod types;

pub use decision::*;
pub use limits::*;
pub use types::*;

#[cfg(test)]
mod tests;
