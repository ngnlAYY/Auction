//! 寄售派发发信入口：把一封已按冻结身份渲染并核对过的付款邮件分两步写出——起写前在同一独占凭据
//! 会话里做 compose 干净预检、取得写前 Sent 基线并给出凭据绑定；持久起写拿到一次性许可后，只用这份
//! 会话与基线写一次，并以发后 Sent 差异证明结果。
//!
//! 不变量 4、6、7：本入口不重试、不重发；写入一旦开始而结果无法证明、远端明确拒绝，一律返回
//! [`ConsignmentDispatchOutcome::Unknown`]（持久起写已提交，结论交人工核对，绝不再写）。只有客户端自身
//! 能证明本次许可没有让任何写信页请求越过发出边界时才返回 [`ConsignmentDispatchOutcome::NotWritten`]：
//! 执行前的提前返回、初始写信页预检不成立、没有任何 POST 发出的失败，以及只可能出自装备准备阶段
//! （Armory 定位、取出仓库、解锁，写信页零写）的失败。超时（Future 被放弃）不采信任何分类。
//! 冻结 Credits 大于零的现金轮（载体 1、卖款 S、退款 P）另在同一独占会话里取新鲜资金证据（见 `cash`）：
//! 认证 UID 必须等于成交冻结的资金 UID，取不到、不新鲜或 UID 不符都在准备阶段失败关闭、零 POST；证据随
//! 准备交给起写事务，由资金 owner 按通用现金门核对余额。Credits 与 COD、附件一样进入请求摘要，并由发后
//! Sent 差异逐项核实。收件人、主题与正文只进入本次请求，不进日志与错误；日志只记世界与固定分类码。

use std::time::Duration;

use auction_application::consignment::PostPermit;
use auction_application::delivery::DeliverySendCredentialBinding;
use auction_application::settlement::SettlementInternalEvidenceSnapshot;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use uuid::Uuid;

use super::credentials::PreparedMoogleMailCredentials;
use crate::clients::mooglemail::forms::valid_body;
use crate::clients::mooglemail::parser::canonical_mail_body_digest;
use crate::clients::mooglemail::protocol::{valid_decimal_id, valid_line};
use crate::clients::mooglemail::transport::types::MoogleMailDeliveryTransport;
use crate::clients::mooglemail::{
    MoogleMailError, MoogleMailMessageFields, MoogleMailOperation, MoogleMailSendOutcome,
    MoogleMailSendRequest, MoogleMailWorld,
};

mod cash;
mod collected;
mod recheck;
#[cfg(test)]
mod tests;

pub use collected::{
    CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION, ConsignmentCollection,
    ConsignmentCollectionTarget,
};
pub use recheck::{ConsignmentDispatchRecheck, ConsignmentDispatchRecheckTarget};

/// 寄售派发 Sent 证明的验证器版本：发后 Sent 差异按收件人、主题、正文、Credits、COD 与附件逐项核实。
/// v2 起证据摘要包含 Credits（v1 只核对 COD 与附件，从未发出过现金轮）。
pub const CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION: &str = "consignment_dispatch_sent_v2";

/// 寄售派发租约时长上限（与默认 60s MoogleMail 租约对齐）。
const LEASE_BUDGET: Duration = Duration::from_secs(60);
/// 租约到期前保留的提交余量（`TOTAL_BUDGET = 50s < 60s`）。
const COMMIT_HEADROOM: Duration = Duration::from_secs(10);
/// 写前准备（排队取得独占会话、compose 预检、Sent 基线与现金证据）的单阶段上限，必须小于 60s 租约。
const PREPARE_BUDGET: Duration = Duration::from_secs(25);

/// 一封待发的寄售付款邮件；`Debug` 只输出世界、投递与 fence。
pub struct ConsignmentDispatchMail {
    pub world: MoogleMailWorld,
    /// 轮投递（许可必须绑定同一投递）。
    pub delivery_id: Uuid,
    /// 起写 fence（许可必须绑定同一 fence）。
    pub fence: u64,
    /// 收件人：投递冻结的身份。
    pub recipient: String,
    pub subject: String,
    /// 按冻结身份重渲染、已核对摘要的正文。
    pub body: String,
    /// 冻结 Credits（载体 1、卖款 S、退款 P；原件轮为 0）。
    pub credits: i64,
    pub cod: i64,
    /// 冻结的标的装备编号（规范正十进制 EID）。
    pub equipment_ids: Vec<String>,
    /// 投递当前租约 token；现金轮的资金证据绑定它。
    pub claim_token: Uuid,
    /// 投递冻结身份摘要（即投递的请求摘要）；现金轮的资金证据绑定它。
    pub identity_digest: [u8; 32],
    /// 成交冻结的资金 UID；现金轮必须给出，发信会话的认证 UID 必须等于它。
    pub funding_uid: Option<String>,
    /// 现金轮是否观察 main 现金余额：严格现金为真，记账模式为假（与通用现金门同口径）。
    pub observe_main_cash: bool,
}

auction_domain::redacted_debug!(ConsignmentDispatchMail { world, delivery_id, fence, .. });

/// 已取得独占会话与写前基线、尚未写入的派发；只能被 [`MoogleMailDeliveryTransport::execute_consignment_dispatch`]
/// 消费一次，丢弃即释放会话、不写任何东西。
pub struct PreparedConsignmentDispatch {
    delivery_id: Uuid,
    fence: u64,
    deadline: Instant,
    request: MoogleMailSendRequest,
    credentials: PreparedMoogleMailCredentials,
    credential: Option<DeliverySendCredentialBinding>,
    cash_evidence: Option<SettlementInternalEvidenceSnapshot>,
}

impl PreparedConsignmentDispatch {
    /// 本会话 active 凭据的持久绑定；配置 Cookie 没有持久身份时为 `None`，调用方不得据此起写。
    pub fn credential(&self) -> Option<DeliverySendCredentialBinding> {
        self.credential.clone()
    }

    /// 取出现金轮在本会话里取得的资金证据，交起写事务核对；非现金轮为 `None`。会话本身仍留在本句柄里，
    /// 直到写入结束才释放，证据观察与发信是同一会话。
    pub fn take_cash_evidence(&mut self) -> Option<SettlementInternalEvidenceSnapshot> {
        self.cash_evidence.take()
    }
}

auction_domain::redacted_debug!(PreparedConsignmentDispatch |v| {
    "world" => v.request.world,
    delivery_id,
    fence,
    ..
});

/// 发后 Sent 证明成立的那封邮件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsignmentDispatchSent {
    /// 发后 Sent 差异核实的远端邮件 ID。
    pub sent_mid: String,
    /// 产出证明的验证器版本。
    pub validator_version: &'static str,
    /// 证据摘要：版本前缀、世界、Sent MID 与实际请求的安全投影。
    pub evidence_digest: [u8; 32],
}

/// 持许可写一次的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsignmentDispatchOutcome {
    /// 新增 Sent 邮件已按实际请求核实。
    Proven(ConsignmentDispatchSent),
    /// 本次许可没有让任何写信页请求越过发出边界（客户端自身的证明）；携带固定原因码。调用方可据此
    /// 作废这次起写，仍不得凭本结论直接重发。
    NotWritten(&'static str),
    /// 结果无法证明（含写入开始后的失败、远端拒绝与超时）：调用方不得重发。
    Unknown,
}

/// 发送失败是否证明写信页零写；是则给出原因码。
///
/// 不变量 4、6：只认客户端错误自身携带的事实。
/// - `!write_started()`：没有任何 POST 越过发出边界（排队阶段的入口预检、账号忙、请求门、构建请求失败，
///   或纯读取失败）；任一先前 POST 成功后的失败都已被发送编排改写为已起写。
/// - 操作属于库存读取、取出仓库或解锁：发送路径上这三种操作只出现在写信页任何暂存 POST 之前的装备准备
///   阶段，装备仍在 Bot 库存（至多已被取出仓库或解锁，这两步幂等），没有草稿、没有邮件。
///
/// 其余（刷新写信页、暂存、发送、发后证明）一律不是零写证明。
fn not_written_code(error: &MoogleMailError) -> Option<&'static str> {
    if !error.write_started() {
        return Some(error.category.as_str());
    }
    matches!(
        error.operation,
        MoogleMailOperation::Inventory
            | MoogleMailOperation::EquipmentUnstore
            | MoogleMailOperation::EquipmentUnlock
    )
    .then_some("armory_phase_failed")
}

impl MoogleMailDeliveryTransport {
    /// 起写前只读准备：校验内容、取得独占会话、compose 干净预检与写前 Sent 基线。不写远端；
    /// 内容无效、凭据不可用、账号忙或准备失败 / 超时返回 `None`，并受低于 60s 租约的总预算约束。
    pub async fn prepare_consignment_dispatch(
        &self,
        mail: ConsignmentDispatchMail,
    ) -> Option<PreparedConsignmentDispatch> {
        let total_budget = LEASE_BUDGET.saturating_sub(COMMIT_HEADROOM);
        self.prepare_consignment_dispatch_until(mail, Instant::now() + total_budget).await
    }

    /// 在指定单调截止内完成写前只读准备，并将同一截止传递至后续执行阶段。
    pub async fn prepare_consignment_dispatch_until(
        &self,
        mail: ConsignmentDispatchMail,
        deadline: Instant,
    ) -> Option<PreparedConsignmentDispatch> {
        let world = mail.world;
        let cash = cash::CashBinding::from_mail(&mail);
        let mut equipment_ids = mail.equipment_ids;
        equipment_ids.sort_unstable();
        let request = MoogleMailSendRequest {
            world,
            message: MoogleMailMessageFields {
                recipient: mail.recipient,
                subject: mail.subject,
                body: mail.body,
            },
            credits: mail.credits,
            cod: mail.cod,
            equipment_ids,
            category: None,
        };
        // 现金轮必须带齐资金绑定（冻结资金 UID、租约 token），缺一即内容无效、不发。
        if mail.delivery_id.is_nil()
            || mail.fence == 0
            || (request.credits > 0 && cash.is_none())
            || !valid_line(&request.message.subject, 512, false)
            || !valid_body(&request.message.body)
            || !request.equipment_ids.iter().all(|id| valid_decimal_id(id))
            || !request.validate()
        {
            tracing::warn!(
                world = world.as_str(),
                code = "invalid_message",
                "寄售派发内容无效，不发送"
            );
            return None;
        }
        let credentials = self.prepare_within(world, deadline, PREPARE_BUDGET, "寄售派发").await?;
        // 配置 Cookie 没有持久凭据身份（`Unsupported`）时绑定为空；起写锁验要求 active 凭据，调用方
        // 见到空绑定即不起写。其余绑定失败同样按空处理，不在此猜测。
        let credential = credentials.session.internal_credential_binding(world).ok().map(
            |(credential_id, credential_version, runtime, _)| DeliverySendCredentialBinding {
                credential_id,
                credential_version,
                runtime_generation: runtime.generation,
            },
        );
        // 现金轮：同一独占会话里取新鲜资金证据并核对认证 UID；任何不满足都在写前失败关闭，丢弃即释放会话。
        let cash_evidence = match cash {
            Some(cash) => {
                Some(self.consignment_cash_evidence(&credentials.session, &cash, deadline).await?)
            }
            None => None,
        };
        if Instant::now() >= deadline {
            tracing::warn!(
                world = world.as_str(),
                code = "prepare_timeout",
                "寄售派发写前准备后已达租约截止，未发出"
            );
            return None;
        }
        Some(PreparedConsignmentDispatch {
            delivery_id: mail.delivery_id,
            fence: mail.fence,
            deadline,
            request,
            credentials,
            credential,
            cash_evidence,
        })
    }

    /// 以一次性许可写一次并读发后 Sent 证明；许可以值移入，结论是“已证明”“未写信”或“未知”。
    pub async fn execute_consignment_dispatch(
        &self,
        prepared: PreparedConsignmentDispatch,
        permit: PostPermit,
    ) -> ConsignmentDispatchOutcome {
        let PreparedConsignmentDispatch {
            delivery_id,
            fence,
            deadline,
            request,
            mut credentials,
            credential: prepared_credential,
            cash_evidence,
        } = prepared;
        let world = request.world;
        // 以下四个提前返回都在发信之前：本次许可零请求，按“未写信”交调用方作废这次起写。
        // 现金轮的证据必须已交给起写事务核对；执行阶段仍持有它说明调用方绕过了 `take_cash_evidence`。
        if request.credits > 0 && cash_evidence.is_some() {
            tracing::warn!(
                world = world.as_str(),
                code = "cash_evidence_not_consumed",
                "寄售派发现金证据未交起写核对，不写入"
            );
            return ConsignmentDispatchOutcome::NotWritten("cash_evidence_not_consumed");
        }
        // 许可只对准备时的同一投递与 fence 有效；不符时不写。
        if permit.delivery_id() != delivery_id || permit.fence() != fence {
            tracing::warn!(
                world = world.as_str(),
                code = "permit_mismatch",
                "寄售派发许可与准备不符，不写入"
            );
            return ConsignmentDispatchOutcome::NotWritten("permit_mismatch");
        }
        if prepared_credential.as_ref() != permit.credential() {
            tracing::warn!(
                world = world.as_str(),
                code = "permit_credential_mismatch",
                "寄售派发许可凭据与准备会话不符，不写入"
            );
            return ConsignmentDispatchOutcome::NotWritten("permit_credential_mismatch");
        }
        if Instant::now() >= deadline {
            tracing::warn!(
                world = world.as_str(),
                code = "send_deadline_expired",
                "寄售派发达到租约截止，停止写入"
            );
            return ConsignmentDispatchOutcome::NotWritten("send_deadline_expired");
        }
        let digest = request_digest(&request);
        match tokio::time::timeout_at(
            deadline,
            self.send_with_credentials(&mut credentials, request),
        )
        .await
        {
            Ok(Ok(MoogleMailSendOutcome::Sent(receipt)))
                if valid_decimal_id(&receipt.external_mail_id) =>
            {
                let evidence_digest = evidence_digest(world, &receipt.external_mail_id, &digest);
                ConsignmentDispatchOutcome::Proven(ConsignmentDispatchSent {
                    sent_mid: receipt.external_mail_id,
                    validator_version: CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION,
                    evidence_digest,
                })
            }
            // 初始写信页不干净或不可解析：发生在装备准备与任何 POST 之前，零写。
            Ok(Ok(MoogleMailSendOutcome::PreflightUnproven { .. })) => {
                tracing::warn!(
                    world = world.as_str(),
                    code = "compose_preflight_unproven",
                    "寄售派发写信页预检未通过，未写入"
                );
                ConsignmentDispatchOutcome::NotWritten("compose_preflight_unproven")
            }
            Ok(Ok(_)) => {
                tracing::warn!(
                    world = world.as_str(),
                    code = "send_unproven",
                    "寄售派发结果无法证明"
                );
                ConsignmentDispatchOutcome::Unknown
            }
            Ok(Err(error)) => {
                let not_written = not_written_code(&error);
                tracing::warn!(
                    world = world.as_str(),
                    code = error.category.as_str(),
                    write_started = error.write_started(),
                    not_written = not_written.is_some(),
                    "寄售派发写入失败或结果无法证明"
                );
                not_written.map_or(
                    ConsignmentDispatchOutcome::Unknown,
                    ConsignmentDispatchOutcome::NotWritten,
                )
            }
            Err(elapsed) => {
                tracing::warn!(
                    world = world.as_str(),
                    code = "send_timeout",
                    error = %elapsed,
                    "寄售派发发送超时，结果未知"
                );
                ConsignmentDispatchOutcome::Unknown
            }
        }
    }
}

/// 实际请求的安全投影摘要：收件人、主题、正文摘要、Credits、COD 与排序后的附件。
fn request_digest(request: &MoogleMailSendRequest) -> [u8; 32] {
    sent_request_digest(&SentRequestParts {
        recipient: &request.message.recipient,
        subject: &request.message.subject,
        body_digest: canonical_mail_body_digest(&request.message.body),
        credits: request.credits,
        cod: request.cod,
        equipment_ids: &request.equipment_ids,
    })
}

/// 发送请求的安全投影；发信与复核由同一投影得出同一证据摘要。
struct SentRequestParts<'a> {
    recipient: &'a str,
    subject: &'a str,
    body_digest: [u8; 32],
    credits: i64,
    cod: i64,
    /// 已按文本升序排列。
    equipment_ids: &'a [String],
}

fn sent_request_digest(parts: &SentRequestParts<'_>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(parts.recipient.as_bytes());
    hasher.update([0]);
    hasher.update(parts.subject.as_bytes());
    hasher.update([0]);
    hasher.update(parts.body_digest);
    hasher.update(parts.credits.to_be_bytes());
    hasher.update(parts.cod.to_be_bytes());
    for equipment_id in parts.equipment_ids {
        hasher.update([0]);
        hasher.update(equipment_id.as_bytes());
    }
    hasher.finalize().into()
}

/// 证据摘要：同一 Sent MID 与同一实际请求重放得到同一值（证据写口据此区分重放与冲突）。
fn evidence_digest(world: MoogleMailWorld, sent_mid: &str, request_digest: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"auction.consignment.dispatch.sent.v2\0");
    hasher.update(world.as_str().as_bytes());
    hasher.update([0]);
    hasher.update(sent_mid.as_bytes());
    hasher.update([0]);
    hasher.update(request_digest);
    hasher.finalize().into()
}
