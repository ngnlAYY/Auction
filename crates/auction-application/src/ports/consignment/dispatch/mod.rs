//! 寄售派发轮次与尝试的窄端口：授权轮次、登记尝试、起写与追加证据。
//!
//! 命令只带业务键与摘要；轮 / 尝试 ID 与推进规则由 `auction_domain::consignment::dispatch` 给出，
//! 存储实现在同一事务内落实，应用层不直接取锁。

mod collection;
mod commands;
mod content;
mod store;
mod work;

pub use collection::{
    CertifyCodFacts, CollectedEvidence, CollectionCursor, CollectionLeg, CollectionPage,
    PendingCollection,
};
pub use commands::{
    AttemptReceipt, AuthorizeDispatch, COMPOSE_DISCARD_VOID_GRACE_SECONDS, DispatchOperation,
    EvidenceReceipt, HandoffReceipt, MarkWriteStarted, ProveHandoff, RecordEvidence, RoundReceipt,
    StartAttempt, VOID_ESCALATION_COUNT, VOID_RETRY_FLOOR_SECONDS, VoidAttempt, VoidBasis,
    VoidReceipt,
};
pub use content::{
    DownstreamDispatchContentSource, DownstreamDispatchRequest, FirstDispatchContent,
    FirstDispatchContentSource, FirstDispatchRequest, WithdrawalDispatchRequest,
};
pub use store::DispatchStore;
pub use work::{
    DispatchSendRequest, DispatchWorkClaim, DispatchWorkStore, PreparedRedispatch,
    QueuedRedispatch, RedispatchPrepared,
};
