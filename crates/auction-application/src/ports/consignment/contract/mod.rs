//! 寄售合同义务图的写入端口；实现归存储适配器。

mod graph;
#[cfg(test)]
mod memory;

pub use graph::{ConsignmentGraphStore, StoredConsignmentGraph};
