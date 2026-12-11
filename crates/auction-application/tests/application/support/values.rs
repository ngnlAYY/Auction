//! 集成测试共用的小工具：RFC 3339 时刻、按种子生成的 UUID 与极简阻塞执行器。

use std::future::Future;
use std::task::{Context, Poll, Waker};

use auction_time::Timestamp;
use uuid::Uuid;

/// 解析固定的 RFC 3339 测试时刻。
pub fn at(value: &str) -> Timestamp {
    Timestamp::parse_from_rfc3339(value)
        .unwrap_or_else(|error| panic!("测试时间必须合法: {error:?}"))
}

/// 由种子确定的 UUID；不同种子互不相同。
pub fn uuid(seed: u64) -> Uuid {
    Uuid::from_u64_pair(seed, seed)
}

/// 极简阻塞执行器；测试 Future 只包含就绪路径，不依赖 tokio。
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        std::thread::yield_now();
    }
}
