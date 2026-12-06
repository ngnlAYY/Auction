//! 寄售挂单备注编辑、买卖留言、砍价与双层开关 MoogleMail 通知偏好的应用层端口。

mod comments;
mod details;
mod notification;
mod offers;

pub use comments::*;
pub use details::*;
pub use notification::*;
pub use offers::*;
