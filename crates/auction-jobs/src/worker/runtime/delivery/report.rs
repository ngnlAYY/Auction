//! Delivery 工作项结果与批次计量的合并；只消费各任务返回的终态，不改变持久状态。
//! 未起写释放的投递按失败位置给出本轮领取的排除范围，排除集只活在本轮内存里。

use std::collections::HashMap;
use std::collections::HashSet;

use auction_application::core::diagnostics::{DiagnosticContext, DiagnosticDisposition};
use auction_application::delivery::DeliveryWorkClaim;
use auction_domain::World;
use auction_observability::WorkerResult;
use uuid::Uuid;

use crate::worker::diagnostics;
use crate::worker::runtime::merge_worker_result;

pub(super) fn merge_delivery_task_result(
    delivery_result: &mut WorkerResult,
    skipped_recipients: &mut HashSet<(String, String)>,
    deferrals: &mut ClaimDeferrals,
    delivery_count: &mut usize,
    result: Result<DeliveryTaskResult, tokio::task::JoinError>,
) {
    match result {
        Ok(result) => {
            if let Some(deferral) = result.deferral {
                deferrals.record(deferral);
                // 只读延后不占发送批次；batch_limit=1 也继续处理 Take/Return 或另一 world。
                *delivery_count = delivery_count.saturating_sub(1);
            }
            if let Some(recipient) = result.skipped_recipient {
                skipped_recipients.insert(recipient);
            }
            merge_worker_result(delivery_result, result.worker_result);
        }
        Err(error) => {
            diagnostics::observe_task_panic("delivery", &error);
            diagnostics::error_with(
                "delivery",
                "item_join",
                diagnostics::join_kind(&error),
                DiagnosticContext {
                    disposition: if error.is_cancelled() {
                        None
                    } else {
                        Some(DiagnosticDisposition::Unpersisted)
                    },
                    ..Default::default()
                },
            );
            *delivery_result = WorkerResult::Canceled;
        }
    }
}

/// 未起写释放时由失败位置决定的排除范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeferralScope {
    /// 失败可能是世界级的（外部访问暂停、结果未确认、租约或数据库类错误、超时、排空）：
    /// 本轮暂缓该世界全部 Send。
    World,
    /// 失败确定落在这一条投递上（准备确定失败、围栏业务门或非数据库类故障）：本轮只跳过它；
    /// 带现金时连同该世界其余现金 Send 一起跳过。
    Delivery,
}

/// 一条未起写释放的 Send 给本轮后续领取留下的排除项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ClaimDeferral {
    World(String),
    Delivery { delivery_id: Uuid, world: String, cash: bool },
}

impl ClaimDeferral {
    /// 只有有效世界的 Send 才留下排除项；Take/Return 不受 Send 暂缓影响。`released` 为假表示释放
    /// 未确认（数据库类错误），一律按世界级处理。
    pub(super) fn for_claim(
        claim: &DeliveryWorkClaim,
        scope: DeferralScope,
        released: bool,
    ) -> Option<Self> {
        let payload = &claim.payload;
        if payload.get("operation").and_then(serde_json::Value::as_str) != Some("send") {
            return None;
        }
        let world = payload
            .get("world")
            .and_then(serde_json::Value::as_str)
            .filter(|world| World::is_code(world))?
            .to_owned();
        if scope == DeferralScope::World || !released {
            return Some(Self::World(world));
        }
        // 与起写围栏现金门同一口径（存储侧 `requires_cash_gate`）：Send 且 credits 不是整数 0。
        let cash = payload.get("credits").and_then(serde_json::Value::as_i64) != Some(0);
        Some(Self::Delivery { delivery_id: claim.delivery_id, world, cash })
    }
}

/// 本轮累积的领取排除集。只是“本轮别再领”的提示：不改变任何投递的状态、顺序资格或围栏，轮次
/// 结束即丢弃（不变量 5、9）；金额与资格仍只由起写围栏在事务内判定。
#[derive(Default)]
pub(super) struct ClaimDeferrals {
    send_worlds: HashSet<String>,
    delivery_ids: HashSet<Uuid>,
    cash_send_worlds: HashSet<String>,
    /// 各世界本轮第一条按单条范围暂缓的投递，用于判断升级。
    first_deferred: HashMap<String, Uuid>,
}

impl ClaimDeferrals {
    fn record(&mut self, deferral: ClaimDeferral) {
        match deferral {
            ClaimDeferral::World(world) => {
                self.send_worlds.insert(world);
            }
            ClaimDeferral::Delivery { delivery_id, world, cash } => {
                self.delivery_ids.insert(delivery_id);
                if cash {
                    self.cash_send_worlds.insert(world.clone());
                }
                // 单条投递的失败可能其实是世界级问题（如凭据失效）：同一世界第二条不同投递也在
                // 发送前失败时退回整世界排除，最多多试一条。
                match self.first_deferred.get(&world) {
                    Some(first) if *first != delivery_id => {
                        tracing::warn!(
                            %world,
                            "同一世界本轮第二条投递在发送前失败，本轮暂缓该世界全部 Send"
                        );
                        self.send_worlds.insert(world);
                    }
                    Some(_) => {}
                    None => {
                        self.first_deferred.insert(world, delivery_id);
                    }
                }
            }
        }
    }

    /// 本轮暂缓全部 Send 的世界。
    pub(super) fn send_worlds(&self) -> Vec<String> {
        self.send_worlds.iter().cloned().collect()
    }

    /// 本轮不再领取的单条投递。
    pub(super) fn delivery_ids(&self) -> Vec<Uuid> {
        self.delivery_ids.iter().copied().collect()
    }

    /// 本轮暂缓现金 Send 的世界。
    pub(super) fn cash_send_worlds(&self) -> Vec<String> {
        self.cash_send_worlds.iter().cloned().collect()
    }
}

pub(super) struct DeliveryTaskResult {
    pub(super) worker_result: WorkerResult,
    pub(super) skipped_recipient: Option<(String, String)>,
    pub(super) deferral: Option<ClaimDeferral>,
}

impl DeliveryTaskResult {
    pub(super) fn completed(worker_result: WorkerResult) -> Self {
        Self { worker_result, skipped_recipient: None, deferral: None }
    }
}
