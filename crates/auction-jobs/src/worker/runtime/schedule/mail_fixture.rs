//! 周排期测试共用的邮箱轮询状态替身：邮箱对账与整循环用例按生产语义推进暂停状态、版本与
//! “最近一条暂停/恢复命令”的来源。只在 `cfg(test)` 编译，不进入运行时制品。

use std::sync::Mutex;

use auction_application::admin::{
    AdminMailCommandPort, AdminMailDashboardSnapshot, AdminMailIntakeDetail, AdminMailIntakeFilter,
    AdminMailIntakePage, AdminMailPauseOrigin, AdminMailPollState, AdminMailPollStateRequest,
    AdminMailPollTriggerCommand, AdminMailPollingCommand, AdminMailReader,
};
use auction_application::core::ApplicationFuture;
use auction_domain::CommandId;
use auction_time::{TimeDelta, Timestamp};
use uuid::Uuid;

use crate::worker::runtime::test_fixture::unavailable;

/// 一个邮箱的暂停状态、版本与“最近一条暂停/恢复命令”的来源。
pub(super) struct FakeMail {
    state: Mutex<FakeMailState>,
    origin_readable: bool,
}

struct FakeMailState {
    paused: bool,
    version: i64,
    latest: Option<(CommandId, String, bool)>,
    commands: Vec<AdminMailPollingCommand>,
}

impl FakeMail {
    /// `paused_by` 为初始暂停命令的发起者；`None` 表示邮箱未暂停、账本里没有暂停命令。
    pub(super) fn new(paused_by: Option<&str>) -> Self {
        Self {
            state: Mutex::new(FakeMailState {
                paused: paused_by.is_some(),
                version: 5,
                latest: paused_by.map(|actor| {
                    (CommandId::from_uuid(Uuid::from_u128(77)), actor.to_owned(), true)
                }),
                commands: Vec::new(),
            }),
            origin_readable: true,
        }
    }

    /// 暂停来源读取一律失败，模拟账本或审计读不到。
    pub(super) fn with_unreadable_origin(mut self) -> Self {
        self.origin_readable = false;
        self
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeMailState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 管理员的一次暂停/恢复：与生产一样追加一条更新的账本命令并递增版本。
    pub(super) fn admin_sets(&self, paused: bool) {
        let mut state = self.state();
        state.paused = paused;
        state.version += 1;
        state.latest = Some((CommandId::from_uuid(Uuid::new_v4()), "operator".to_owned(), paused));
    }

    /// 手动触发轮询或强制领取：只递增版本，不产生暂停/恢复命令。
    pub(super) fn trigger_poll(&self) {
        self.state().version += 1;
    }

    pub(super) fn is_paused(&self) -> bool {
        self.state().paused
    }

    /// 收到的暂停/恢复命令，按到达顺序。
    pub(super) fn commands(&self) -> Vec<AdminMailPollingCommand> {
        self.state().commands.clone()
    }

    /// 各条命令的目标暂停状态，按到达顺序。
    pub(super) fn sent(&self) -> Vec<bool> {
        self.state().commands.iter().map(|command| command.paused).collect()
    }

    fn poll_state_now(&self) -> AdminMailPollState {
        let state = self.state();
        AdminMailPollState {
            mailbox_key: "mm-main".to_owned(),
            cursor_value: None,
            last_poll_at: Timestamp::UNIX_EPOCH,
            next_poll_at: Timestamp::UNIX_EPOCH + TimeDelta::seconds(3_600),
            consecutive_failures: 0,
            paused: state.paused,
            state_version: state.version,
            updated_at: Timestamp::UNIX_EPOCH,
        }
    }
}

impl AdminMailReader for FakeMail {
    fn dashboard_snapshot(&self) -> ApplicationFuture<'_, AdminMailDashboardSnapshot> {
        unavailable()
    }

    fn poll_state(
        &self,
        _request: AdminMailPollStateRequest,
    ) -> ApplicationFuture<'_, AdminMailPollState> {
        Box::pin(async move { Ok(self.poll_state_now()) })
    }

    fn latest_pause_origin(
        &self,
        _mailbox_key: String,
    ) -> ApplicationFuture<'_, Option<AdminMailPauseOrigin>> {
        if !self.origin_readable {
            return unavailable();
        }
        Box::pin(async move {
            Ok(self
                .state()
                .latest
                .clone()
                .filter(|(_, _, paused)| *paused)
                .map(|(command_id, actor_id, _)| AdminMailPauseOrigin { command_id, actor_id }))
        })
    }

    fn list_intakes(
        &self,
        _request: AdminMailIntakeFilter,
    ) -> ApplicationFuture<'_, AdminMailIntakePage> {
        unavailable()
    }

    fn intake_detail(
        &self,
        _intake_id: Uuid,
    ) -> ApplicationFuture<'_, Option<AdminMailIntakeDetail>> {
        unavailable()
    }
}

impl AdminMailCommandPort for FakeMail {
    fn set_polling_paused(
        &self,
        command: AdminMailPollingCommand,
    ) -> ApplicationFuture<'_, AdminMailPollState> {
        Box::pin(async move {
            {
                let mut state = self.state();
                assert_eq!(command.expected_state_version, state.version, "命令必须带观测版本");
                state.paused = command.paused;
                state.version += 1;
                state.latest = Some((command.command_id, command.actor_id.clone(), command.paused));
                state.commands.push(command);
            }
            Ok(self.poll_state_now())
        })
    }

    fn trigger_poll(
        &self,
        _command: AdminMailPollTriggerCommand,
    ) -> ApplicationFuture<'_, AdminMailPollState> {
        unavailable()
    }
}
