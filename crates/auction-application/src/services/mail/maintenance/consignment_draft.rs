//! 寄售派发轮的残留草稿（按暂存顺序的前缀匹配与丢弃观察），以及两类草稿丢弃确认后记录的有界重试。
//!
//! 保护不变量 1、4、6：寄售轮只参加“草稿匹配与丢弃”，不进入 Sent 恢复、重排或重发；匹配要求凭据、
//! 世界、收件人、主题与正文摘要全等，已暂存的资产是冻结身份按暂存顺序（Credits → 装备按文本升序 →
//! COD）的非空前缀，且写信页的附件条数与已识别的资产吻合，多出任何未识别的附件即放弃。丢弃确认后的
//! 记录以同一 `(投递, fence, 观察)` 原样重试，存储侧落在同一条命令上；重试耗尽不重复丢弃、不重发。
//! 围栏每个 fence 只有一次：本轮剩余预算不足时不读取候选（不消费围栏）；丢弃确认后的记录作为独立任务
//! 运行，不随整轮维护的截止时间取消。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use uuid::Uuid;

use super::ComposeCleanupFailure;
use super::MailboxMaintenanceReport;
use super::MailboxMaintenanceService;
use super::RecordRetryWait;
use super::diagnostics::{record_unpersisted_error, repository_error};
use crate::errors::ApplicationError;
use crate::ports::mail::{
    MoogleMailboxComposeState, MoogleMailboxEvidenceStore, MoogleMailboxUnprovenSend,
};
use crate::ports::operations::ExternalWriteActivity;

/// 单轮读取的寄售草稿候选上限；一个世界的写信页同一时刻只有一份草稿。
const DRAFT_CANDIDATES_PER_SWEEP: u32 = 200;
/// 丢弃确认后记录失败的重试间隔；连同首次调用至多 5 次。
const RECORD_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
/// 读取寄售草稿候选前要求剩余预算不少于本轮总预算的这一分之一。
const DISCARD_BUDGET_DIVISOR: u32 = 3;

/// 草稿是否正是该寄售派发轮写到一半留下的：身份全等，资产是冻结身份的非空前缀，附件条数吻合。
pub(super) fn consignment_draft_matches(
    candidate: &MoogleMailboxUnprovenSend,
    compose: &MoogleMailboxComposeState,
) -> bool {
    if compose.clean || candidate.operation != "send" {
        return false;
    }
    let Some(expectation) = &candidate.send_expectation else {
        return false;
    };
    let (Some(expected), Some(observed)) =
        (&expectation.credential, &compose.observation_credential)
    else {
        return false;
    };
    let identity_matches = expectation.validate()
        && expectation.world_id == candidate.world_id
        && expected.credential_id == observed.credential_id
        && expected.credential_version == observed.credential_version
        && expectation.recipient.eq_ignore_ascii_case(&compose.recipient)
        && expectation.subject == compose.subject
        && expectation.body_digest == compose.body_digest;
    if !identity_matches {
        return false;
    }
    let staged = compose.equipment_ids.len();
    // 两侧都按文本升序：已暂存的装备必须恰是冻结清单的前若干件。
    let equipment_is_prefix = expectation
        .equipment_ids
        .get(..staged)
        .is_some_and(|prefix| prefix == compose.equipment_ids.as_slice());
    // COD 最后设置：未设置时页面给出 0；已设置时数额相符，且装备必须已全部暂存。
    let cod_matches = match compose.cod {
        Some(0) => true,
        Some(cod) => cod == expectation.cod && staged == expectation.equipment_ids.len(),
        None => false,
    };
    let anything_staged =
        compose.credits > 0 || staged > 0 || compose.cod.is_some_and(|cod| cod > 0);
    // Credits 最先暂存，因此任何非空前缀都带着全额 Credits。
    compose.credits == expectation.credits
        && equipment_is_prefix
        && cod_matches
        // 写信页多出未被识别为装备或 Credits 的附件（道具、解析不出编号的条目）即失败关闭。
        && compose.attachment_count == staged + usize::from(compose.credits > 0)
        && anything_staged
}

/// 丢弃观察：只记数量与金额，不含主题、正文与装备编号。
pub(super) fn consignment_discard_observation(
    compose: &MoogleMailboxComposeState,
    observed_at: auction_time::Timestamp,
) -> Value {
    json!({
        "observed_at": observed_at,
        "outcome": "discarded",
        "match": "consignment_staged_prefix",
        "staged_credits": compose.credits,
        "staged_equipment_count": compose.equipment_ids.len(),
        "staged_cod": compose.cod,
    })
}

/// 剩余预算是否还够一次草稿丢弃（读写信页、围栏、丢弃的 GET/POST/GET）：至少剩本轮总预算的三分之一。
/// 按比例而不是固定秒数，任何合法的 `fetch_timeout_seconds` 下只要前面的阶段不慢就能达到。
pub(super) fn discard_budget_remains(started: Instant, now: Instant, deadline: Instant) -> bool {
    let total = deadline.saturating_duration_since(started);
    deadline.saturating_duration_since(now) >= total / DISCARD_BUDGET_DIVISOR
}

/// 预算不足、把寄售残留草稿留给下一轮时的统一日志。
pub(super) fn log_discard_deferred(world_id: &str) {
    tracing::info!(
        code = "compose_discard_deferred",
        world = world_id,
        "本轮维护剩余预算不足，寄售派发轮的残留草稿留给下一轮处理"
    );
}

/// 记录尚无结论时落下的守卫：重试耗尽、任务被取消或被运行时中止，都留下同一条 error 日志。
struct RecordConclusion {
    world_id: String,
    delivery_id: Uuid,
    fencing_version: i64,
    concluded: bool,
}

impl Drop for RecordConclusion {
    fn drop(&mut self) {
        if self.concluded {
            return;
        }
        tracing::error!(
            code = "compose_discard_record_failed",
            world = %self.world_id,
            delivery_id = %self.delivery_id,
            fencing_version = self.fencing_version,
            "残留草稿已确认丢弃，但丢弃记录未能写入（重试耗尽或记录被中断）；投递停在原状态，需人工核对"
        );
    }
}

/// 丢弃记录的有界重试；不借用服务，可以交给运行时独立执行。记录有了成功结论才 complete。
async fn record_with_retry(
    store: Arc<dyn MoogleMailboxEvidenceStore>,
    wait: RecordRetryWait,
    mut conclusion: RecordConclusion,
    observation: Value,
    activity: ExternalWriteActivity,
) -> Result<(), ApplicationError> {
    let mut delays = RECORD_RETRY_DELAYS.iter();
    loop {
        let error = match store
            .record_compose_discard(
                conclusion.delivery_id,
                conclusion.fencing_version,
                observation.clone(),
            )
            .await
        {
            Ok(()) => {
                conclusion.concluded = true;
                activity.complete();
                return Ok(());
            }
            Err(error) => error,
        };
        record_unpersisted_error("record_compose_discard", &conclusion.world_id, &error);
        // 重试耗尽：守卫落下时输出 `compose_discard_record_failed`，不 complete。
        let Some(delay) = delays.next() else { return Err(error) };
        wait(*delay).await;
    }
}

impl MailboxMaintenanceService {
    /// 读取本世界的寄售草稿候选；读取失败只记诊断，按没有寄售候选继续，不影响通用候选。
    ///
    /// 剩余预算不足本轮的三分之一时不读取、按没有寄售候选继续：围栏每个 fence 只有一次，
    /// 在整轮维护即将被截止时间取消的时候消费它，草稿多半丢不掉而机会已用完（不变量 4、6）。
    /// 这一步没有任何副作用，候选留给下一轮。
    pub(super) async fn consignment_draft_candidates(
        &self,
        world_id: &str,
        started: Instant,
        deadline: Instant,
    ) -> Vec<MoogleMailboxUnprovenSend> {
        if !discard_budget_remains(started, Instant::now(), deadline) {
            log_discard_deferred(world_id);
            return Vec::new();
        }
        match self.store.consignment_draft_candidates(world_id, DRAFT_CANDIDATES_PER_SWEEP).await {
            Ok(candidates) => candidates,
            Err(error) => {
                record_unpersisted_error("read_consignment_drafts", world_id, &error);
                Vec::new()
            }
        }
    }

    /// 草稿已由本次 POST 确认丢弃之后记录结果。记录失败就再没有别的地方能证明这次起写没有发出，
    /// 所以原样重试（同一投递、fence 与观察，存储侧同一命令，不变量 1）。重试耗尽时报告
    /// `record_discard` 并返回错误：本 fence 的围栏已消费，不会重复丢弃，也绝不重发（不变量 4）。
    ///
    /// 记录作为独立任务交给注入的运行方式：整轮维护的截止时间取消调用方时，任务仍把有界重试跑完，
    /// 并自己 complete 排空活动。活动的克隆随任务存活：Worker 停机时在关键段预算内等它释放，
    /// 即使本轮维护已超时、任务不再被调用方等待。关键段预算关闭
    /// （`critical_write_timeout_seconds = 0`）时活动不被跟踪，停机不等待，任务可能被运行时
    /// 中止并由守卫留下 `compose_discard_record_failed`；关键段预算耗尽或二次信号同理。
    pub(super) async fn record_discard(
        &self,
        world_id: &str,
        matched: &MoogleMailboxUnprovenSend,
        observation: Value,
        activity: &ExternalWriteActivity,
        report: &mut MailboxMaintenanceReport,
    ) -> Result<(), ApplicationError> {
        let conclusion = RecordConclusion {
            world_id: world_id.to_owned(),
            delivery_id: matched.delivery_id,
            fencing_version: matched.fencing_version,
            concluded: false,
        };
        let outcome = Arc::new(Mutex::new(None));
        let record = record_with_retry(
            Arc::clone(&self.store),
            Arc::clone(&self.record_retry_wait),
            conclusion,
            observation,
            activity.clone(),
        );
        let reported = Arc::clone(&outcome);
        (self.record_task_runner)(Box::pin(async move {
            let result = record.await;
            if let Ok(mut slot) = reported.lock() {
                *slot = Some(result);
            }
        }))
        .await;
        let result = outcome.lock().ok().and_then(|mut slot| slot.take());
        // 任务没有给出结论（异常结束）同样按记录失败处理，失败关闭。
        let result =
            result.unwrap_or_else(|| Err(repository_error("草稿丢弃记录任务没有给出结论")));
        if result.is_err() {
            report.compose_failure = Some(ComposeCleanupFailure::RecordDiscard);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{consignment_draft_matches, discard_budget_remains};
    use crate::ports::delivery::{DeliverySendCredentialBinding, DeliverySendExpectation};
    use crate::ports::mail::{MoogleMailboxComposeState, MoogleMailboxUnprovenSend};

    const CREDENTIAL: Uuid = Uuid::from_u128(7);

    fn session(runtime_generation: i64) -> DeliverySendCredentialBinding {
        DeliverySendCredentialBinding {
            credential_id: CREDENTIAL,
            credential_version: 3,
            runtime_generation,
        }
    }

    /// 停在 sending 的寄售轮候选：冻结身份带给定的 Credits、COD 与装备。
    fn round(credits: i64, cod: i64, equipment: &[&str]) -> MoogleMailboxUnprovenSend {
        let at = Timestamp::from_ymd_hms(2026, 12, 1, 8, 0, 0).expect("夹具时间");
        MoogleMailboxUnprovenSend {
            delivery_id: Uuid::from_u128(11),
            fencing_version: 2,
            sending_fencing_version: 2,
            send_expectation: Some(DeliverySendExpectation {
                world_id: "main".to_owned(),
                recipient: "FakeBuyer".to_owned(),
                subject: "fake subject".to_owned(),
                body_digest: [0xd1; 32],
                credits,
                cod,
                equipment_ids: equipment.iter().map(|id| (*id).to_owned()).collect(),
                credential: Some(session(1)),
            }),
            take_expectation: None,
            return_take: None,
            origin_kind: "settlement".to_owned(),
            world_id: "main".to_owned(),
            recipient: "FakeBuyer".to_owned(),
            cod,
            credits,
            inbound_mail_id: String::new(),
            result_code: None,
            user_key_user_id: None,
            sending_at: at,
            outcome_recorded_at: at,
            operation: "send".to_owned(),
            attachment_ids: Vec::new(),
            sweep_retries: 0,
            reference: String::new(),
            template: String::new(),
        }
    }

    /// 同一身份的草稿：已暂存给定的 Credits、装备与 COD；附件条数与已识别资产吻合。
    fn draft(credits: i64, equipment: &[&str], cod: i64) -> MoogleMailboxComposeState {
        MoogleMailboxComposeState {
            clean: false,
            recipient: "fakebuyer".to_owned(),
            subject: "fake subject".to_owned(),
            body: "body".to_owned(),
            credits,
            cod: Some(cod),
            attachment_count: equipment.len() + usize::from(credits > 0),
            equipment_ids: equipment.iter().map(|id| (*id).to_owned()).collect(),
            body_digest: [0xd1; 32],
            // 重启后的运行代次不同，不影响匹配。
            observation_credential: Some(session(9)),
        }
    }

    /// 不变量 6：剩余不足总预算三分之一时不再开始草稿丢弃；按比例取值，短预算下同样可达。
    #[test]
    fn discard_needs_a_third_of_the_sweep_budget() {
        let started = Instant::now();
        for total in [2_u64, 30, 300] {
            let deadline = started + Duration::from_secs(total);
            let at = |millis: u64| started + Duration::from_millis(millis);
            assert!(discard_budget_remains(started, started, deadline));
            assert!(discard_budget_remains(started, at(total * 1000 * 2 / 3), deadline));
            assert!(!discard_budget_remains(started, at(total * 1000 * 2 / 3 + 1), deadline));
            assert!(!discard_budget_remains(started, deadline, deadline));
            assert!(!discard_budget_remains(started, at(total * 1000 + 5), deadline));
        }
    }

    #[test]
    fn staged_prefixes_of_the_frozen_assets_match() {
        let equipment_cod = round(0, 500, &["41", "42"]);
        // 只附了第一件装备、未设 COD；装备附齐、未设 COD；全量。
        assert!(consignment_draft_matches(&equipment_cod, &draft(0, &["41"], 0)));
        assert!(consignment_draft_matches(&equipment_cod, &draft(0, &["41", "42"], 0)));
        assert!(consignment_draft_matches(&equipment_cod, &draft(0, &["41", "42"], 500)));
        // 现金腿：只附了 Credits；带 COD 的载体轮只附了 1 Credit、未设 COD。
        assert!(consignment_draft_matches(&round(96, 0, &[]), &draft(96, &[], 0)));
        let carrier = round(1, 500, &["42"]);
        assert!(consignment_draft_matches(&carrier, &draft(1, &[], 0)));
        assert!(consignment_draft_matches(&carrier, &draft(1, &["42"], 500)));
    }

    #[test]
    fn anything_but_a_non_empty_staged_prefix_is_abandoned() {
        let frozen = round(0, 500, &["41", "42"]);
        // 装备不是前缀（跳过了第一件、混入别的装备）。
        assert!(!consignment_draft_matches(&frozen, &draft(0, &["42"], 0)));
        assert!(!consignment_draft_matches(&frozen, &draft(0, &["41", "43"], 0)));
        assert!(!consignment_draft_matches(&frozen, &draft(0, &["41", "42", "43"], 0)));
        // COD 数额不符；COD 已设但装备没有附齐；页面没有可证明的 COD。
        assert!(!consignment_draft_matches(&frozen, &draft(0, &["41", "42"], 499)));
        assert!(!consignment_draft_matches(&frozen, &draft(0, &["41"], 500)));
        let mut no_cod = draft(0, &["41"], 0);
        no_cod.cod = None;
        assert!(!consignment_draft_matches(&frozen, &no_cod));
        // Credits 数额不符（含冻结身份不带 Credits 而草稿带）。
        assert!(!consignment_draft_matches(&round(96, 0, &[]), &draft(95, &[], 0)));
        assert!(!consignment_draft_matches(&frozen, &draft(1, &["41"], 0)));
        // 正文摘要、主题、收件人任一不同。
        let mut other_body = draft(0, &["41"], 0);
        other_body.body_digest = [0xd2; 32];
        assert!(!consignment_draft_matches(&frozen, &other_body));
        let mut other_subject = draft(0, &["41"], 0);
        other_subject.subject.push('!');
        assert!(!consignment_draft_matches(&frozen, &other_subject));
        let mut other_recipient = draft(0, &["41"], 0);
        other_recipient.recipient = "FakeBuyerTwo".to_owned();
        assert!(!consignment_draft_matches(&frozen, &other_recipient));
        // 写信页的附件条数比已识别的资产多 1：有未识别的附件。
        let mut extra = draft(0, &["41"], 0);
        extra.attachment_count += 1;
        assert!(!consignment_draft_matches(&frozen, &extra));
        // 什么都没暂存的草稿、已干净的页面。
        assert!(!consignment_draft_matches(&frozen, &draft(0, &[], 0)));
        let mut clean = draft(0, &["41"], 0);
        clean.clean = true;
        assert!(!consignment_draft_matches(&frozen, &clean));
    }

    #[test]
    fn credential_world_and_frozen_identity_are_required() {
        let frozen = round(0, 500, &["41"]);
        let staged = draft(0, &["41"], 0);
        assert!(consignment_draft_matches(&frozen, &staged));
        // 凭据版本不同、另一把凭据、观察没有凭据。
        for credential in [
            Some(DeliverySendCredentialBinding { credential_version: 4, ..session(1) }),
            Some(DeliverySendCredentialBinding { credential_id: Uuid::from_u128(8), ..session(1) }),
            None,
        ] {
            let observed =
                MoogleMailboxComposeState { observation_credential: credential, ..staged.clone() };
            assert!(!consignment_draft_matches(&frozen, &observed));
        }
        // 冻结身份没有凭据、没有冻结身份、世界不符、不是发送。
        let mut unbound = frozen.clone();
        unbound.send_expectation.as_mut().expect("冻结身份").credential = None;
        assert!(!consignment_draft_matches(&unbound, &staged));
        let legacy = MoogleMailboxUnprovenSend { send_expectation: None, ..frozen.clone() };
        assert!(!consignment_draft_matches(&legacy, &staged));
        let other_world =
            MoogleMailboxUnprovenSend { world_id: "isekai".to_owned(), ..frozen.clone() };
        assert!(!consignment_draft_matches(&other_world, &staged));
        let take = MoogleMailboxUnprovenSend { operation: "take".to_owned(), ..frozen };
        assert!(!consignment_draft_matches(&take, &staged));
    }
}
