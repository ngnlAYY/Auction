//! 恢复处置的领域错误；只携带安全分类，不回显外部输入。

use thiserror::Error;

/// 处置事实自身不成立（调用方装配错误），或事实尚不足以定论；都区别于“待判留案”的业务结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RecoveryDomainError {
    /// 退回腿与世界不匹配（如 main 世界出现 isekai 载体腿）。
    #[error("退回腿与世界不匹配")]
    LegWorldMismatch,
    /// main 世界没有寄售季，不能带换季清空事实。
    #[error("main 世界没有寄售季")]
    SeasonEndedOnMain,
    /// isekai 未付载体退件在季内尚不能定论（退回分钟横跨季界、原件不在代管或本金未收回）。
    /// 不是装配错误：调用方按“不落库的确定拒绝”处理，下一轮重新判定。
    #[error("未付载体退件尚不能定论")]
    CarrierOutcomePending,
}
