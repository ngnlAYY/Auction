//! 通用逐工作项排空；只管理内存所有权，不理解持久状态或业务种类。

use std::{
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use tokio::sync::Notify;

const PREPARING: u8 = 0;
// CRITICAL 同时表示已登记的交接和关键段，两者均计数并阻止排空结束。
// 登记必须先于持久围栏调用；调用方仍须确认围栏提交后才能 POST。
const CRITICAL: u8 = 1;
const FINISHED: u8 = 2;

/// 装配根负责日志和指标；false 仅表示活动释放时未确认本地结果。
pub trait DrainActivityObserver: Send + Sync {
    /// 活动首次登记交接或关键段，计数已生效。
    fn entered(&self);
    /// 活动释放；未确认提交只记录未收口，不能推断业务完成。
    fn released(&self, persisted: bool);
}

struct Shared {
    closing: AtomicBool,
    admission: Mutex<()>,
    active: AtomicUsize,
    cancel: Arc<Notify>,
    idle: Notify,
}

/// 一个进程共用一个协调器；关闭后不再允许新的关键段进入。
#[derive(Clone)]
pub struct DrainCoordinator(Arc<Shared>);
impl Default for DrainCoordinator {
    fn default() -> Self {
        Self(Arc::new(Shared {
            closing: AtomicBool::new(false),
            admission: Mutex::new(()),
            active: AtomicUsize::new(0),
            cancel: Arc::new(Notify::new()),
            idle: Notify::new(),
        }))
    }
}
impl DrainCoordinator {
    /// 同步关闭入口并唤醒所有准备期工作；已登记交接与关键段继续由原 owner 驱动。
    pub fn close(&self) {
        let admission = self.0.admission.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.0.closing.store(true, Ordering::Release);
        drop(admission);
        self.0.cancel.notify_waiters();
    }
    /// 注册叶子活动；关闭之后创建的活动仍不能进入关键段。
    pub fn activity(&self, observer: Arc<dyn DrainActivityObserver>) -> DrainActivity {
        DrainActivity(Arc::new(Activity {
            shared: Arc::clone(&self.0),
            phase: AtomicU8::new(PREPARING),
            observer,
            cancelled: Mutex::new(Box::pin(Arc::clone(&self.0.cancel).notified_owned())),
        }))
    }
    /// 调用方先 close；交接和关键段均结束后零活动才是稳定结果，不以计数代替 owner 的 join。
    pub async fn wait_critical(&self) {
        loop {
            // 先登记等待再读计数：notify_waiters 不保留许可，迟到的通知会永久丢失。
            let mut changed = std::pin::pin!(self.0.idle.notified());
            changed.as_mut().enable();
            if self.0.active.load(Ordering::Acquire) == 0 {
                return;
            }
            changed.await;
        }
    }
}

struct ReleaseActive<'a>(&'a Shared);

impl Drop for ReleaseActive<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
        self.0.idle.notify_waiters();
    }
}

struct Activity {
    shared: Arc<Shared>,
    phase: AtomicU8,
    observer: Arc<dyn DrainActivityObserver>,
    cancelled: Mutex<Pin<Box<dyn Future<Output = ()> + Send>>>,
}
impl Activity {
    fn release(&self, persisted: bool) {
        // complete 与进入关键段共用入口锁，避免克隆间交接时计数先减后增。
        let admission =
            self.shared.admission.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let was_critical = self.phase.swap(FINISHED, Ordering::AcqRel) == CRITICAL;
        drop(admission);
        if was_critical {
            let _release = ReleaseActive(&self.shared);
            self.observer.released(persisted);
        }
    }
    fn is_cancelled(&self) -> bool {
        self.shared.closing.load(Ordering::Acquire)
            && self.phase.load(Ordering::Acquire) != CRITICAL
    }
}
impl Drop for Activity {
    fn drop(&mut self) {
        self.release(false);
    }
}

/// 最后一个克隆释放时才回收活动；drop 从不声称持久化成功。
#[derive(Clone)]
pub struct DrainActivity(Arc<Activity>);
impl DrainActivity {
    /// 围栏前交接与关键段共用登记，与关闭入口同步线性化；后续步骤沿用同一守卫。
    /// 已登记只表示排空会等待，不授予外写权限。
    pub fn enter_critical(&self) -> bool {
        let admission =
            self.0.shared.admission.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let phase = self.0.phase.load(Ordering::Acquire);
        if phase == CRITICAL {
            return true;
        }
        if phase == FINISHED || self.0.shared.closing.load(Ordering::Acquire) {
            return false;
        }
        self.0.phase.store(CRITICAL, Ordering::Release);
        self.0.shared.active.fetch_add(1, Ordering::AcqRel);
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| self.0.observer.entered())) {
            self.0.phase.store(PREPARING, Ordering::Release);
            let _release = ReleaseActive(&self.0.shared);
            drop(admission);
            resume_unwind(payload);
        }
        drop(admission);
        true
    }
    /// 调用方已经确认原结果提交；只释放进程内计数。
    pub fn complete(&self) {
        self.0.release(true);
    }
    /// 只有入口已关闭且活动尚未登记交接或关键段时才取消。
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
    /// 注册准备期取消唤醒；已登记交接与关键段仍由原 future 的唤醒继续驱动。
    pub fn poll_cancelled(&self, context: &mut Context<'_>) -> Poll<()> {
        // 已登记的交接与关键段只受外层共享截止和二次信号约束，不再 poll 关闭通知。
        if self.0.phase.load(Ordering::Acquire) == CRITICAL {
            return Poll::Pending;
        }
        if self.is_cancelled() {
            return Poll::Ready(());
        }
        let mut cancelled =
            self.0.cancelled.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _notification = cancelled.as_mut().poll(context);
        // 关闭和本次 poll 可交错；再次检查，不能漏掉关闭唤醒或取消已进入的关键段。
        if self.is_cancelled() { Poll::Ready(()) } else { Poll::Pending }
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Waker};

    use super::{DrainActivityObserver, DrainCoordinator};

    #[derive(Default)]
    struct Recorder {
        entered: AtomicUsize,
        released: Mutex<Vec<bool>>,
        panic_on_enter: AtomicBool,
    }

    impl DrainActivityObserver for Recorder {
        fn entered(&self) {
            self.entered.fetch_add(1, Ordering::SeqCst);
            assert!(!self.panic_on_enter.load(Ordering::SeqCst), "观察者故意失败");
        }
        fn released(&self, persisted: bool) {
            self.released.lock().unwrap().push(persisted);
        }
    }

    fn is_ready(future: impl Future<Output = ()>) -> bool {
        let mut future = std::pin::pin!(future);
        future.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready()
    }

    // 关闭后不再放行新的关键段；准备期活动被取消，且已登记的活动不被取消、继续阻止排空结束。
    #[test]
    fn close_stops_admission_but_registered_activity_keeps_draining() {
        let coordinator = DrainCoordinator::default();
        let recorder = Arc::new(Recorder::default());
        let entered = coordinator.activity(recorder.clone());
        let preparing = coordinator.activity(recorder.clone());
        assert!(entered.enter_critical());
        assert!(!is_ready(coordinator.wait_critical()));

        coordinator.close();
        assert!(!entered.is_cancelled(), "已登记的关键段不得被取消");
        assert!(preparing.is_cancelled());
        assert!(!preparing.enter_critical(), "关闭后不得再进入关键段");
        assert!(!coordinator.activity(recorder.clone()).enter_critical());
        assert!(!is_ready(coordinator.wait_critical()), "关键段未结束，排空不得返回");

        entered.complete();
        assert!(is_ready(coordinator.wait_critical()));
        assert_eq!(*recorder.released.lock().unwrap(), [true]);
    }

    // 丢弃未确认提交的活动只记 persisted=false，且计数归零；完成后再进入一律失败。
    #[test]
    fn dropping_without_complete_reports_unpersisted_and_releases_the_count() {
        let coordinator = DrainCoordinator::default();
        let recorder = Arc::new(Recorder::default());
        let activity = coordinator.activity(recorder.clone());
        assert!(activity.enter_critical());
        assert!(activity.enter_critical(), "重复进入是幂等的，计数只加一次");
        assert_eq!(recorder.entered.load(Ordering::SeqCst), 1);
        drop(activity);
        assert!(is_ready(coordinator.wait_critical()));
        assert_eq!(*recorder.released.lock().unwrap(), [false]);

        let done = coordinator.activity(recorder);
        done.complete();
        assert!(!done.enter_critical());
    }

    // 观察者在登记时 panic：计数与阶段回滚后原样继续 panic，不留下永久阻塞的活动。
    #[test]
    fn observer_panic_rolls_back_registration_and_propagates() {
        let coordinator = DrainCoordinator::default();
        let recorder = Arc::new(Recorder::default());
        recorder.panic_on_enter.store(true, Ordering::SeqCst);
        let activity = coordinator.activity(recorder.clone());
        let result = catch_unwind(AssertUnwindSafe(|| activity.enter_critical()));
        assert!(result.is_err());
        assert!(is_ready(coordinator.wait_critical()), "回滚后活动计数应为零");

        recorder.panic_on_enter.store(false, Ordering::SeqCst);
        assert!(activity.enter_critical(), "回滚后阶段回到准备期，可重新进入");
    }

    // 准备期的取消唤醒不被吞掉；已登记的活动永不因关闭通知而取消。
    #[test]
    fn poll_cancelled_reports_close_only_for_preparing_activity() {
        let coordinator = DrainCoordinator::default();
        let recorder = Arc::new(Recorder::default());
        let preparing = coordinator.activity(recorder.clone());
        let entered = coordinator.activity(recorder);
        assert!(entered.enter_critical());
        let mut context = Context::from_waker(Waker::noop());
        assert!(preparing.poll_cancelled(&mut context).is_pending());
        assert!(entered.poll_cancelled(&mut context).is_pending());

        coordinator.close();
        assert!(preparing.poll_cancelled(&mut context).is_ready());
        assert!(entered.poll_cancelled(&mut context).is_pending());
    }
}
