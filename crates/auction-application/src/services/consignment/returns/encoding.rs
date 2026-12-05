//! 退件接管三个操作的规范编码、摘要与系统命令 ID（v2 统一前缀）。
//!
//! 流为 `prefix || text(operation) || text(actor 类型) || text(服务引用) || target(UUID 原 16 字节) ||
//! inputs`；非负整数 u64 大端，文本是 u64 字节长度加 UTF-8。`request_id` 不入摘要，`command_id` 是
//! 账本键也不入摘要；RTS 观察 ID 每次到达都可能不同，不进接管摘要（同一 K 重复到达得原回执）。
//! 起写命令 ID 沿领域 `start_return_take_command_id`；接管与消费的 ID 为
//! `UUIDv5(NAMESPACE_URL, prefix || text(operation) || 业务键)`。

use auction_domain::CommandId;
use auction_domain::consignment::returns::{
    ReturnIntakeFacts, return_intake_id, start_return_take_command_id,
};
use uuid::Uuid;

use super::commands::{ConsumeReturnInput, StartTakeInput};
use crate::ports::consignment::{DepositActor, ReturnOperation};
use crate::ports::core::RequestHash;
use crate::services::consignment::deposit::encoding::{
    CommandEncoding, mail_key_business_key, named_system_command_id,
};

/// 服务身份的头部（actor 为 `System` 或 `Worker`）。
fn service_encoding(
    operation: ReturnOperation,
    actor: &DepositActor,
    target: Uuid,
) -> CommandEncoding {
    CommandEncoding::service(operation.as_str(), actor.kind(), target)
}

/// 系统命令身份：`UUIDv5(NAMESPACE_URL, prefix || text(operation) || 业务键)`。
fn command_id(operation: ReturnOperation, business_key: &[u8]) -> CommandId {
    named_system_command_id(operation.as_str(), business_key)
}

/// `acquire_return`：业务键为 RTS 的 K；摘要含原合同、义务、原轮、应退腿，以及接管的决定参数
/// （Sent MID、原 attempt 与 fence、冻结清单摘要、授权的原会话）：同 K 异决定参数是异请求，
/// 账本得 `command_id_conflict` 而不是被当作重放（不变量 1）。
pub(super) fn acquire(facts: &ReturnIntakeFacts) -> (CommandId, RequestHash) {
    let mut encoding = service_encoding(
        ReturnOperation::AcquireReturn,
        &DepositActor::System,
        return_intake_id(&facts.k),
    );
    encoding.uuid(facts.contract_id);
    encoding.uuid(facts.obligation_id);
    encoding.u64(u64::from(facts.original_round));
    encoding.text(facts.leg.as_str());
    encoding.text(&facts.sent_mid);
    encoding.uuid(facts.original_attempt.delivery_id);
    encoding.u64(facts.original_attempt.fence);
    encoding.bytes(&facts.frozen_manifest_digest);
    encoding.uuid(facts.session_id);
    let key = mail_key_business_key(&facts.k);
    (command_id(ReturnOperation::AcquireReturn, &key), encoding.request_hash())
}

/// `start_return_take`：命令 ID 沿领域派生；摘要含工作、投递、attempt、fence、claim token 与两个摘要。
pub(super) fn start_take(input: &StartTakeInput) -> (CommandId, RequestHash) {
    let mut encoding =
        service_encoding(ReturnOperation::StartReturnTake, &DepositActor::Worker, input.intake_id);
    encoding.uuid(input.work_id);
    encoding.uuid(input.delivery_id);
    encoding.uuid(input.attempt_id);
    encoding.u64(input.fence);
    encoding.uuid(input.claim_token);
    encoding.bytes(&input.session_binding_digest);
    encoding.bytes(&input.expected_manifest_digest);
    (
        start_return_take_command_id(input.intake_id, input.work_id, input.attempt_id, input.fence),
        encoding.request_hash(),
    )
}

/// `consume_return`：业务键为 intake（每个接管只消费一次）；摘要含原起写引用与证明身份。
pub(super) fn consume(input: &ConsumeReturnInput) -> (CommandId, RequestHash) {
    let mut encoding =
        service_encoding(ReturnOperation::ConsumeReturn, &DepositActor::Worker, input.intake_id);
    encoding.uuid(input.original_attempt_id);
    encoding.u64(input.fence);
    encoding.uuid(input.observation_id);
    encoding.text(&input.validator_version);
    encoding.bytes(&input.proof_digest);
    (
        command_id(ReturnOperation::ConsumeReturn, input.intake_id.as_bytes()),
        encoding.request_hash(),
    )
}
