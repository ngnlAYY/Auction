//! 寄售收件与代管用例。

mod commands;
pub mod encoding;
mod inputs;

pub use commands::DepositCommandService;
pub use inputs::{
    AppendQuarantineObservationInput, ApplyMailProofInput, ReleaseQuarantineAdminInput,
    StartDispositionWriteInput,
};

#[cfg(test)]
mod tests;
