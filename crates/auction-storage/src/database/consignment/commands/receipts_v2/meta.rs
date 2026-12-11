//! v2 回执的固定元数据方法：操作、首次状态码、成功处置与命令 UUID。

/// 在 `impl DepositReceipt for T` 内生成 `operation`、`status`、`disposition`、`command_id`。
///
/// 处置写成 `.字段` 时取 `self.字段`（处置随回执内容变化的类型）；其余写成常量表达式。
/// 回执必须有 `command_id` 字段；状态码与处置的取值由各调用点逐个声明，宏不推断。
macro_rules! receipt_meta {
    ($operation:expr, $status:expr, .$field:ident) => {
        fn operation(&self) -> auction_application::consignment::DepositOperation {
            $operation
        }

        fn status(&self) -> i16 {
            $status
        }

        fn disposition(&self) -> auction_application::consignment::ReceiptDisposition {
            self.$field
        }

        fn command_id(&self) -> auction_domain::CommandId {
            self.command_id
        }
    };
    ($operation:expr, $status:expr, $disposition:expr) => {
        fn operation(&self) -> auction_application::consignment::DepositOperation {
            $operation
        }

        fn status(&self) -> i16 {
            $status
        }

        fn disposition(&self) -> auction_application::consignment::ReceiptDisposition {
            $disposition
        }

        fn command_id(&self) -> auction_domain::CommandId {
            self.command_id
        }
    };
}

pub(crate) use receipt_meta;
