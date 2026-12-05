//! 测试专用的同步执行器：端口替身返回的 future 都应在有限轮询内就绪。

use std::future::Future;
use std::task::{Context, Poll, Waker};

/// 有界轮询直到就绪；替身回归成一直挂起时立即失败，而不是忙等挂死到 CI 超时。
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    for _ in 0..1024 {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
    panic!("测试替身的 future 未在有界轮询内就绪")
}
