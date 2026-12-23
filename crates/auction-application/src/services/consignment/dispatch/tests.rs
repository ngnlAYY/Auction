//! 派发用例的核心行为：许可只发一次、命令 ID 与摘要的稳定性。

use std::sync::Arc;
use std::sync::Mutex;

use auction_domain::CommandId;
use auction_domain::consignment::dispatch::AttemptKey;
use uuid::Uuid;

use super::DispatchService;
use super::encoding;
use crate::ports::consignment::{
    AttemptReceipt, AuthorizeDispatch, ConsignmentError, ConsignmentFuture, DispatchStore,
    EvidenceReceipt, MarkWriteStarted, RecordEvidence, RoundReceipt, StartAttempt, StartReceipt,
    WriteStart, WriteStartOutcome,
};
use crate::ports::delivery::DeliverySendCredentialBinding;
use crate::ports::test_support::block_on;

/// 按脚本依次返回起写结果的存储；其余端口方法不会被这些测试调用。
struct ScriptedStore {
    outcomes: Mutex<Vec<WriteStartOutcome>>,
}

impl DispatchStore for ScriptedStore {
    fn authorize_dispatch(&self, _: AuthorizeDispatch) -> ConsignmentFuture<'_, RoundReceipt> {
        Box::pin(async { Err(ConsignmentError::Unavailable) })
    }

    fn start_attempt(&self, _: StartAttempt) -> ConsignmentFuture<'_, AttemptReceipt> {
        Box::pin(async { Err(ConsignmentError::Unavailable) })
    }

    fn mark_write_started(&self, _: MarkWriteStarted) -> ConsignmentFuture<'_, WriteStartOutcome> {
        Box::pin(async move {
            let Ok(mut outcomes) = self.outcomes.lock() else {
                return Err(ConsignmentError::Unavailable);
            };
            if outcomes.is_empty() {
                return Err(ConsignmentError::Unavailable);
            }
            Ok(outcomes.remove(0))
        })
    }

    fn record_evidence(&self, _: RecordEvidence) -> ConsignmentFuture<'_, EvidenceReceipt> {
        Box::pin(async { Err(ConsignmentError::Unavailable) })
    }
}

fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

fn receipt(delivery: Uuid, fence: u64) -> StartReceipt {
    StartReceipt::started(CommandId::from_uuid(id(1)), id(2), delivery, id(3), fence)
}

fn service(outcomes: Vec<WriteStartOutcome>) -> DispatchService {
    DispatchService::new(Arc::new(ScriptedStore { outcomes: Mutex::new(outcomes) }))
}

#[test]
fn only_the_first_committed_write_start_carries_a_post_permit() {
    let attempt = AttemptKey { delivery_id: id(50), fence: 1 };
    let service = service(vec![
        WriteStartOutcome::FirstCommitted(receipt(id(50), 1)),
        WriteStartOutcome::AlreadyCommitted(receipt(id(50), 1)),
    ]);
    // 正例：首次提交携带绑定该投递与 fence 的许可。
    let first = block_on(service.mark_write_started(attempt, id(60), None)).expect("首次起写");
    let WriteStart::FirstCommitted { permit, .. } = first else {
        panic!("首次提交必须带许可");
    };
    assert_eq!((permit.delivery_id(), permit.fence()), (id(50), 1));
    // 反例：已提交的重放与新 fence 都只得到“已提交”，没有许可可取。
    let again = block_on(service.mark_write_started(attempt, id(60), None)).expect("重放起写");
    assert!(matches!(again, WriteStart::AlreadyCommitted(_)));
}

#[test]
fn a_first_commit_receipt_for_another_delivery_or_fence_yields_no_permit() {
    let attempt = AttemptKey { delivery_id: id(50), fence: 2 };
    for wrong in [receipt(id(51), 2), receipt(id(50), 1)] {
        let service = service(vec![WriteStartOutcome::FirstCommitted(wrong)]);
        assert_eq!(
            block_on(service.mark_write_started(attempt, id(60), None))
                .expect_err("回执对不上请求"),
            ConsignmentError::Unavailable
        );
    }
}

#[test]
fn write_start_command_identity_follows_the_fence_and_the_digest_follows_the_claim() {
    let first = AttemptKey { delivery_id: id(50), fence: 1 };
    let second = AttemptKey { delivery_id: id(50), fence: 2 };
    let (first_id, first_hash) = encoding::mark_write_started(&first, id(60), None);
    let (second_id, _) = encoding::mark_write_started(&second, id(60), None);
    // 新 fence 是新的命令 ID；同 fence 换 claim token 保持命令 ID、改变摘要（账本判冲突）。
    assert_ne!(first_id, second_id);
    let (same_id, other_hash) = encoding::mark_write_started(&first, id(61), None);
    assert_eq!(same_id, first_id);
    assert_ne!(other_hash, first_hash);
    // 黄金向量：命令 ID 的字节一经发布不得再改。
    assert_eq!(first_id.as_uuid().to_string(), "90ed1540-3c29-5ce6-ab8e-89b49b844420");
}

#[test]
fn record_evidence_digest_ignores_wall_clock_and_tracks_evidence_fields() {
    use auction_domain::consignment::dispatch::EvidenceCategory;

    let attempt = AttemptKey { delivery_id: id(50), fence: 1 };
    let first = encoding::record_evidence(&encoding::EvidenceFacts {
        attempt: &attempt,
        category: EvidenceCategory::SentBinding,
        remote_observation_id: "3125344",
        validator_version: "v1",
        evidence_digest: &[0x22; 32],
    });
    let reobserved = encoding::record_evidence(&encoding::EvidenceFacts {
        attempt: &attempt,
        category: EvidenceCategory::SentBinding,
        remote_observation_id: "3125344",
        validator_version: "v1",
        evidence_digest: &[0x22; 32],
    });
    assert_eq!(first, reobserved);

    // 同一 `(attempt, category, remote_observation_id)` 若证据摘要变化仍须冲突。
    let changed = encoding::record_evidence(&encoding::EvidenceFacts {
        attempt: &attempt,
        category: EvidenceCategory::SentBinding,
        remote_observation_id: "3125344",
        validator_version: "v1",
        evidence_digest: &[0x33; 32],
    });
    assert_eq!(changed.0, first.0);
    assert_ne!(changed.1, first.1);
}

#[test]
fn write_start_digest_binds_the_credential_but_keeps_the_command_identity() {
    let attempt = AttemptKey { delivery_id: id(50), fence: 1 };
    let binding = |version: i64| DeliverySendCredentialBinding {
        credential_id: id(70),
        credential_version: version,
        runtime_generation: 1,
    };
    let (none_id, none_hash) = encoding::mark_write_started(&attempt, id(60), None);
    let (some_id, some_hash) = encoding::mark_write_started(&attempt, id(60), Some(&binding(1)));
    let (_, other_hash) = encoding::mark_write_started(&attempt, id(60), Some(&binding(2)));
    // 同一尝试同一命令 ID；换凭据或版本改变摘要，账本判冲突，不会悄悄换凭据重放。
    assert_eq!(none_id, some_id);
    assert_ne!(none_hash, some_hash);
    assert_ne!(some_hash, other_hash);
}

#[test]
fn void_command_identity_is_stable_per_attempt_and_basis_and_the_digest_tracks_the_code() {
    use crate::ports::consignment::VoidBasis;

    let attempt = AttemptKey { delivery_id: id(50), fence: 1 };
    let first = encoding::void_attempt(&attempt, VoidBasis::ExecutorNoWrite, "account_busy");
    // 同一尝试同一依据同一原因码：每次重试都是同一命令、同一请求（提交结果未知后原样重放）。
    assert_eq!(first, encoding::void_attempt(&attempt, VoidBasis::ExecutorNoWrite, "account_busy"));
    // 反例：换原因码保持命令 ID、改变摘要（存储判冲突）；换依据或换 fence 是另一条命令。
    let other_code = encoding::void_attempt(&attempt, VoidBasis::ExecutorNoWrite, "not_observed");
    assert_eq!(other_code.0, first.0);
    assert_ne!(other_code.1, first.1);
    let other_basis = encoding::void_attempt(&attempt, VoidBasis::ComposeDiscarded, "account_busy");
    assert_ne!(other_basis.0, first.0);
    let next_fence = AttemptKey { delivery_id: id(50), fence: 2 };
    let next = encoding::void_attempt(&next_fence, VoidBasis::ExecutorNoWrite, "account_busy");
    assert_ne!(next.0, first.0);
    // 与起写命令不同名：作废不会撞上同一尝试的 `mark_write_started`。
    assert_ne!(first.0, encoding::mark_write_started(&attempt, id(60), None).0);
}

#[test]
fn a_store_without_void_support_fails_closed() {
    use crate::ports::consignment::VoidBasis;

    let attempt = AttemptKey { delivery_id: id(50), fence: 1 };
    let service = service(Vec::new());
    assert_eq!(
        block_on(service.void_attempt(attempt, VoidBasis::ExecutorNoWrite, "account_busy", None))
            .expect_err("缺省实现不作废"),
        ConsignmentError::Unavailable
    );
}
