//! 个人寄售 MoogleMail 互动通知偏好的读写端口（独立 CAS 版本与命令幂等）。

use auction_domain::consignment::ConsignmentMmNotificationPreference;
use auction_domain::{CommandId, UserId};

use crate::ports::consignment::errors::ConsignmentFuture;
use crate::ports::core::RequestHash;

/// 从数据库权威读取或保存后的个人寄售 MM 通知偏好。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsignmentNotificationPreferenceRecord {
    pub user_id: UserId,
    pub preference: ConsignmentMmNotificationPreference,
    /// 当前乐观锁版本号（正整数，独立于账户与拍卖偏好）。
    pub version: i64,
}

/// 更新个人寄售 MM 通知偏好的命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetConsignmentNotificationPreferenceCommand {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub user_id: UserId,
    pub preference: ConsignmentMmNotificationPreference,
    pub expected_version: i64,
}

/// 更新寄售通知偏好的确定业务错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsignmentNotificationPreferenceError {
    /// 预期版本与数据库当前版本不符。
    VersionConflict,
    /// 同一 command_id 携带了不同内容。
    CommandConflict,
    /// 用户不存在或存储暂不可用。
    Unavailable,
}

/// 个人寄售通知偏好端口。
pub trait ConsignmentNotificationPreferencePort: Send + Sync {
    /// 读取用户当前偏好；用户不存在返回 `None`。
    fn get_notification_preference(
        &self,
        user_id: UserId,
    ) -> ConsignmentFuture<'_, Option<ConsignmentNotificationPreferenceRecord>>;

    /// 在 Serializable 事务内校验版本与命令幂等后更新个人偏好并写入审计。
    fn set_notification_preference(
        &self,
        command: SetConsignmentNotificationPreferenceCommand,
    ) -> ConsignmentFuture<
        '_,
        Result<ConsignmentNotificationPreferenceRecord, ConsignmentNotificationPreferenceError>,
    >;
}
