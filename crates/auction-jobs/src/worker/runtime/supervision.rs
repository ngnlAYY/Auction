//! 常驻任务的监管表：登记任务所属组与指标归属，统一退出判定与按组排空。

use std::collections::HashMap;
use std::future::Future;

use auction_observability::{WorkerLoop, WorkerPanicOwner, WorkerRecorder};
use tokio::task::{Id, JoinError, JoinSet};

use super::error::WorkerError;
use crate::worker::diagnostics;

/// 常驻任务组；声明顺序就是排空时挑选首个错误的顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Group {
    OperationsAlert,
    Auction,
    Settlement,
    Fulfillment,
    Recovery,
    PlayerNotifications,
    MailPoll,
    MailMaintenance,
    Forum,
    Consignment,
}

impl Group {
    const fn drain_label(self) -> &'static str {
        match self {
            Self::OperationsAlert => "operations alert",
            Self::Auction => "auction",
            Self::Settlement => "settlement",
            Self::Fulfillment => "fulfillment",
            Self::Recovery => "recovery",
            Self::PlayerNotifications => "player notifications",
            Self::MailPoll => "MoogleMail",
            Self::MailMaintenance => "MoogleMail maintenance",
            Self::Forum => "forum",
            Self::Consignment => "一口价挂单",
        }
    }

    fn join_error(self, error: JoinError) -> WorkerError {
        match self {
            Self::OperationsAlert => WorkerError::OperationsAlertTaskJoin(error),
            Self::Auction => WorkerError::AuctionTaskJoin(error),
            Self::Settlement => WorkerError::SettlementTaskJoin(error),
            Self::Fulfillment => WorkerError::FulfillmentTaskJoin(error),
            Self::Recovery => WorkerError::RecoveryTaskJoin(error),
            Self::PlayerNotifications => WorkerError::PlayerNotificationTaskJoin(error),
            Self::MailPoll => WorkerError::MailPollTaskJoin(error),
            Self::MailMaintenance => WorkerError::MailMaintenanceTaskJoin(error),
            Self::Forum => WorkerError::ForumTaskJoin(error),
            Self::Consignment => WorkerError::ConsignmentTaskJoin(error),
        }
    }

    const fn exited(self) -> WorkerError {
        match self {
            Self::OperationsAlert => WorkerError::OperationsAlertTaskExited,
            Self::Auction => WorkerError::AuctionTaskExited,
            Self::Settlement => WorkerError::SettlementTaskExited,
            Self::Fulfillment => WorkerError::FulfillmentTaskExited,
            Self::Recovery => WorkerError::RecoveryTaskExited,
            Self::PlayerNotifications => WorkerError::PlayerNotificationTaskExited,
            Self::MailPoll => WorkerError::MailPollTaskExited,
            Self::MailMaintenance => WorkerError::MailMaintenanceTaskExited,
            Self::Forum => WorkerError::ForumTaskExited,
            Self::Consignment => WorkerError::ConsignmentTaskExited,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Member {
    group: Group,
    /// 寄售任务内部自行观测各循环，整体不占固定指标标签。
    loop_kind: Option<WorkerLoop>,
}

/// 每个任务都经 [`Supervisor::spawn`] 登记；万一查不到归属仍按任务故障失败关闭。
const UNREGISTERED: Member = Member { group: Group::Consignment, loop_kind: None };

/// 持有全部常驻任务；析构即中止，所有权不离开 Worker 主循环。
#[derive(Default)]
pub(super) struct Supervisor {
    tasks: JoinSet<()>,
    members: HashMap<Id, Member>,
}

impl Supervisor {
    pub(super) fn spawn<F>(&mut self, group: Group, loop_kind: Option<WorkerLoop>, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let id = self.tasks.spawn(task).id();
        self.members.insert(id, Member { group, loop_kind });
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// 取消安全：可直接作为 `select!` 分支。
    pub(super) async fn join_next(&mut self) -> Option<Result<(Id, ()), JoinError>> {
        self.tasks.join_next_with_id().await
    }

    /// 判定一次运行期退出是否致命；仅排空期间的正常返回可以忽略。
    pub(super) fn fatal_error(
        &self,
        result: Option<Result<(Id, ()), JoinError>>,
        draining: bool,
        metrics: &dyn WorkerRecorder,
    ) -> Option<WorkerError> {
        match result? {
            Ok(_) if draining => None,
            Ok((id, ())) => Some(self.member(id).group.exited()),
            Err(error) => {
                let member = self.member(error.id());
                observe_task_join(metrics, member.loop_kind, &error);
                Some(member.group.join_error(error))
            }
        }
    }

    /// 等全部任务结束；多组同时失败时按组声明顺序返回首个错误，组内取最先结束者。
    pub(super) async fn drain(&mut self) -> Result<(), WorkerError> {
        let mut first: Option<(Group, JoinError)> = None;
        while let Some(result) = self.tasks.join_next().await {
            if let Err(source) = result {
                let group = self.member(source.id()).group;
                if first.as_ref().is_none_or(|(current, _)| group < *current) {
                    first = Some((group, source));
                }
            }
        }
        first.map_or(Ok(()), |(group, source)| {
            Err(WorkerError::DrainTaskJoin { group: group.drain_label(), source })
        })
    }

    fn member(&self, id: Id) -> Member {
        self.members.get(&id).copied().unwrap_or(UNREGISTERED)
    }
}

/// 常驻任务的 panic/join 不经过业务失败持久化；正常取消不增加计数。
pub(super) fn observe_task_join(
    metrics: &dyn WorkerRecorder,
    loop_kind: Option<WorkerLoop>,
    error: &JoinError,
) {
    if let Some(loop_kind) = loop_kind
        && !error.is_cancelled()
    {
        if error.is_panic() {
            metrics.observe_task_panic(loop_kind, WorkerPanicOwner::CriticalLoop);
        }
        metrics.observe_unpersisted_error(loop_kind, diagnostics::join_kind(error));
    }
}
