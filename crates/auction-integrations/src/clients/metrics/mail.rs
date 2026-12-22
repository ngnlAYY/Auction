//! MoogleMail 请求、请求门与在途锁的指标守卫。

use std::sync::Arc;

use auction_application::external_metrics::{
    ExternalMetricsEvent, ExternalMetricsObserver, MailLock, MailLockOutcome, MailOperation,
    MailRequestCategory, MailSignal, WaitOutcome,
};
use auction_domain::World;

use super::super::mooglemail::{MoogleMailOperation, MoogleMailWorld};
use super::mapping::mail_operation;
use super::observation::{Pending, observe_dyn_safely, observe_safely};

/// MoogleMail 请求守卫：建立时发开始事件，完成或丢弃时发结束事件。
pub(crate) type MailRequestGuard = Pending<(World, MailOperation), MailRequestCategory>;

impl Pending<(World, MailOperation), MailRequestCategory> {
    pub(crate) fn start(
        observer: Arc<dyn ExternalMetricsObserver>,
        world: MoogleMailWorld,
        operation: MoogleMailOperation,
    ) -> Self {
        let world = World::from(world);
        let operation = mail_operation(operation);
        observe_safely(&observer, ExternalMetricsEvent::MailRequestStarted { world, operation });
        Self::new(
            observer,
            (world, operation),
            MailRequestCategory::Canceled,
            |(world, operation), category, _| ExternalMetricsEvent::MailRequestFinished {
                world,
                operation,
                category,
            },
        )
    }
}

/// MoogleMail 请求门排队时长守卫。
pub(crate) type MailGateWaitGuard = Pending<(World, MailOperation), WaitOutcome>;

impl Pending<(World, MailOperation), WaitOutcome> {
    pub(crate) fn start(
        observer: Arc<dyn ExternalMetricsObserver>,
        world: MoogleMailWorld,
        operation: MoogleMailOperation,
    ) -> Self {
        Self::new(
            observer,
            (World::from(world), mail_operation(operation)),
            WaitOutcome::Canceled,
            |(world, operation), outcome, waited| ExternalMetricsEvent::MailGateWait {
                world,
                operation,
                outcome,
                waited,
            },
        )
    }
}

/// 在途锁等待时长守卫；取得锁时调用 `acquired`。
pub(crate) type MailLockWaitGuard = Pending<(World, MailOperation, MailLock), MailLockOutcome>;

impl Pending<(World, MailOperation, MailLock), MailLockOutcome> {
    pub(crate) fn start(
        observer: Arc<dyn ExternalMetricsObserver>,
        world: MoogleMailWorld,
        operation: MoogleMailOperation,
        lock: MailLock,
    ) -> Self {
        Self::new(
            observer,
            (World::from(world), mail_operation(operation), lock),
            MailLockOutcome::Canceled,
            |(world, operation, lock), outcome, waited| ExternalMetricsEvent::MailLockWait {
                world,
                operation,
                lock,
                outcome,
                waited,
            },
        )
    }

    pub(crate) fn acquired(self) {
        self.finish(MailLockOutcome::Acquired);
    }
}

pub(crate) fn mail_signal(
    observer: &dyn ExternalMetricsObserver,
    world: MoogleMailWorld,
    operation: MoogleMailOperation,
    signal: MailSignal,
) {
    observe_dyn_safely(
        observer,
        ExternalMetricsEvent::MailRequestSignal {
            world: World::from(world),
            operation: mail_operation(operation),
            signal,
        },
    );
}
