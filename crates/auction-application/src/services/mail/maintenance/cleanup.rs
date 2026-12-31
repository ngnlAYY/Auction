//! 草稿清理：仅在完整候选唯一匹配后，先持久提交一次性围栏再授权 POST 丢弃。
//!
//! 通用候选要求草稿与冻结身份全等；停在 `sending` 的寄售派发轮另走按暂存顺序的前缀匹配
//! （见 `consignment_draft`）。两类匹配合计恰为一条才继续。只有本次 POST 确认的丢弃才记录结果；
//! 页面本来就干净、丢弃结果未知或匹配失败都不记录，也不改变任何投递（不变量 4、6）。两类丢弃的记录
//! 都作有界重试；寄售轮在读完写信页后再核对一次剩余预算，不足则不取围栏。

use std::time::Instant;

use serde_json::json;

use super::ComposeCleanupFailure;
use super::MailboxMaintenanceReport;
use super::MailboxMaintenanceService;
use super::consignment_draft::{
    consignment_discard_observation, consignment_draft_matches, discard_budget_remains,
    log_discard_deferred,
};
use super::diagnostics::{check_deadline, record_unpersisted_error};
use crate::errors::ApplicationError;
use crate::ports::mail::{
    MoogleMailboxComposeState, MoogleMailboxDiscard, MoogleMailboxSweepCandidate,
    MoogleMailboxUnprovenSend,
};
use crate::ports::operations::ExternalWriteActivity;

impl MailboxMaintenanceService {
    /// 读取当前草稿并在唯一精确匹配后丢弃；任何提前返回都保留本轮已获 Sent 证据。
    /// `consignment` 是停在 `sending` 的寄售派发轮候选，只参加草稿匹配，不参加 Sent 恢复与重排。
    pub(super) async fn clean_compose(
        &self,
        world_id: &str,
        candidates: &[MoogleMailboxSweepCandidate],
        consignment: &[MoogleMailboxUnprovenSend],
        (started, deadline): (Instant, Instant),
        activity: &ExternalWriteActivity,
        report: &mut MailboxMaintenanceReport,
    ) -> Result<(), ApplicationError> {
        let compose = match self.maintenance.compose(world_id).await {
            Ok(compose) => compose,
            Err(error) => {
                record_unpersisted_error("read_compose", world_id, &error);
                report.compose_failure = Some(ComposeCleanupFailure::ReadCompose);
                return Ok(());
            }
        };
        report.compose_clean = compose.clean;
        if compose.clean {
            return Ok(());
        }
        let generic = candidates
            .iter()
            .filter_map(|candidate| candidate.send.as_ref())
            .filter(|candidate| {
                candidate.world_id == world_id && compose_matches(candidate, &compose)
            })
            .map(|candidate| (candidate, false));
        let staged = consignment
            .iter()
            .filter(|candidate| {
                candidate.world_id == world_id && consignment_draft_matches(candidate, &compose)
            })
            .map(|candidate| (candidate, true));
        // 通用匹配与寄售匹配合计恰为一条才继续；各匹配一条同样放弃。
        let mut matches = generic.chain(staged);
        let Some((matched, consignment_round)) = matches.next() else { return Ok(()) };
        report.compose_matches = 1 + matches.count();
        if report.compose_matches != 1 {
            return Ok(());
        }
        let delivery_id = matched.delivery_id;
        report.matched_delivery = Some(delivery_id);
        check_deadline(deadline)?;
        // 寄售轮每个 fence 只有一次围栏：读写信页之后再核对一次剩余预算，不足则不消费（不变量 4、6）。
        if consignment_round && !discard_budget_remains(started, Instant::now(), deadline) {
            log_discard_deferred(world_id);
            return Ok(());
        }
        // 围栏调用开始即受保护；关闭先赢时不消费一次性尝试，保留原持久状态。
        // 已登记的数据库往返与后续外写共用排空截止，登记本身不授权 discard。
        if !activity.enter_critical() {
            return Ok(());
        }
        if !self
            .store
            .begin_compose_discard(
                delivery_id,
                matched.fencing_version,
                matched.send_expectation.as_ref(),
            )
            .await?
        {
            // 草稿丢弃已尝试或投递状态已变化：不授权 POST，保留人工核对。
            report.compose_failure = Some(ComposeCleanupFailure::FenceDenied);
            // 围栏未取得，确定不会执行外写；按确定结果释放排空活动，不能留到 drop 才记为未收口。
            activity.complete();
            return Ok(());
        }
        // 围栏在排队和 POST 前持久提交；其后任意超时或取消都不能自动重新授权 discard。
        check_deadline(deadline)?;
        let outcome = match self.maintenance.discard_compose(world_id, &compose).await {
            Ok(outcome) => outcome,
            Err(error) => {
                record_unpersisted_error("discard_compose", world_id, &error);
                report.compose_failure = Some(ComposeCleanupFailure::DiscardCompose);
                return Ok(());
            }
        };
        report.discarded = outcome == MoogleMailboxDiscard::Discarded;
        if report.discarded {
            // 记录是这次丢弃唯一的持久证据（寄售原件腿还据此作废起写）：有界重试，耗尽时不
            // complete、不重复丢弃。记录任务不随本轮截止时间取消，成功时自己 complete。
            let observation = if consignment_round {
                consignment_discard_observation(&compose, self.clock.now())
            } else {
                json!({
                    "observed_at": self.clock.now(),
                    "outcome": "discarded",
                    "matched_reference": matched.reference,
                    "recipient_matches": true,
                    "cod_matches": true,
                })
            };
            self.record_discard(world_id, matched, observation, activity, report).await?;
            report.compose_clean = true;
            return Ok(());
        }
        // `AlreadyClean`：没有待执行的外写，活动可以收口；它只说明读页面时已经没有草稿，不是
        // “未发出”的证明：不记录、不作废。
        activity.complete();
        report.compose_clean = outcome == MoogleMailboxDiscard::AlreadyClean;
        Ok(())
    }
}

fn compose_matches(
    candidate: &MoogleMailboxUnprovenSend,
    compose: &MoogleMailboxComposeState,
) -> bool {
    if candidate.operation != "send" {
        return false;
    }
    if let Some(expectation) = &candidate.send_expectation {
        let (Some(expected), Some(observed)) =
            (&expectation.credential, &compose.observation_credential)
        else {
            return false;
        };
        return expectation.validate()
            && expectation.world_id == candidate.world_id
            && expected.credential_id == observed.credential_id
            && expected.credential_version == observed.credential_version
            && expectation.recipient.eq_ignore_ascii_case(&compose.recipient)
            && expectation.subject == compose.subject
            && expectation.body_digest == compose.body_digest
            && compose.cod == Some(expectation.cod)
            && compose.credits == expectation.credits
            && compose.equipment_ids == expectation.equipment_ids;
    }
    // 通知类没有业务 reference；空串会匹配任意草稿，必须显式排除。
    // 旧行也必须核对原装备身份；总附件数还包含 Credits，不能代替 EID 证明。
    !candidate.reference.is_empty()
        && candidate.recipient.eq_ignore_ascii_case(&compose.recipient)
        && compose.cod == Some(candidate.cod)
        && compose.credits == candidate.credits
        && candidate.attachment_ids.windows(2).all(|ids| ids[0] < ids[1])
        && compose.equipment_ids == candidate.attachment_ids
        && (compose.subject.contains(&candidate.reference)
            || compose.body.contains(&candidate.reference))
}
