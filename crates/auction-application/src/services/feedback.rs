//! 反馈受理用例：按部署策略决定是否接受未登录访客，并给出新命令的持久额度。

use std::sync::Arc;

use auction_domain::FeedbackCategory;
use uuid::Uuid;

use crate::ports::feedback::{
    FeedbackError, FeedbackIntakeStore, FeedbackQuota, FeedbackReceipt, FeedbackSubmitter,
    SubmitFeedbackCommand,
};

/// 额度窗口：一小时，按数据库时刻计算。
const FEEDBACK_QUOTA_WINDOW_SECONDS: u32 = 3_600;
/// 单个账号每小时最多受理的反馈数。
pub const FEEDBACK_USER_HOURLY_LIMIT: u32 = 10;
/// 全部未登录访客合计每小时最多受理的反馈数；每来源额度由 HTTP 层的独立账本另行限制。
pub const FEEDBACK_ANONYMOUS_HOURLY_LIMIT: u32 = 60;

/// 部署给出的受理策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeedbackIntakePolicy {
    /// 是否接受未登录访客提交；默认只接受已登录账号。
    pub anonymous_enabled: bool,
}

/// 未经校验的提交输入；账号身份不在其中，只能由调用方从已认证会话给出。
#[derive(Debug, Clone, Copy)]
pub struct SubmitFeedbackInput<'a> {
    pub command_id: Uuid,
    pub category: &'a str,
    pub body: &'a str,
    pub guest_name: Option<&'a str>,
}

/// 反馈受理用例。
pub struct FeedbackIntakeService {
    store: Arc<dyn FeedbackIntakeStore>,
    policy: FeedbackIntakePolicy,
}

impl FeedbackIntakeService {
    pub fn new(store: Arc<dyn FeedbackIntakeStore>, policy: FeedbackIntakePolicy) -> Self {
        Self { store, policy }
    }

    pub const fn policy(&self) -> FeedbackIntakePolicy {
        self.policy
    }

    /// 组装并校验命令，不访问存储。未登录且部署未开放访客提交时在这里拒绝：准入先于幂等，
    /// 与会话失效后重试得到 401 同理。已登录请求不得携带访客称呼（不变量 6：不静默丢弃）。
    pub fn command(
        &self,
        user_id: Option<Uuid>,
        input: SubmitFeedbackInput<'_>,
    ) -> Result<SubmitFeedbackCommand, FeedbackError> {
        let submitter = match user_id {
            Some(_) if input.guest_name.is_some() => return Err(FeedbackError::Invalid),
            Some(user_id) => FeedbackSubmitter::User { user_id },
            None if !self.policy.anonymous_enabled => return Err(FeedbackError::AnonymousDisabled),
            None => {
                FeedbackSubmitter::Anonymous { guest_name: input.guest_name.map(str::to_owned) }
            }
        };
        let category = FeedbackCategory::from_name(input.category).ok_or(FeedbackError::Invalid)?;
        SubmitFeedbackCommand::new(input.command_id, submitter, category, input.body)
    }

    /// 只读核对命令是否已受理，供调用方在消耗每来源额度前分流重放（不变量 1：重放不创建新
    /// 事实，因此不应再扣额度）。
    pub async fn replay(
        &self,
        command: &SubmitFeedbackCommand,
    ) -> Result<Option<FeedbackReceipt>, FeedbackError> {
        self.store.replay_feedback(command.clone()).await
    }

    /// 受理命令：同 ID 同请求返回原回执，同 ID 不同请求冲突；新命令按提交范围核对持久额度。
    pub async fn submit(
        &self,
        command: SubmitFeedbackCommand,
    ) -> Result<FeedbackReceipt, FeedbackError> {
        let limit = match command.submitter {
            FeedbackSubmitter::User { .. } => FEEDBACK_USER_HOURLY_LIMIT,
            FeedbackSubmitter::Anonymous { .. } => FEEDBACK_ANONYMOUS_HOURLY_LIMIT,
        };
        let quota = FeedbackQuota { limit, window_seconds: FEEDBACK_QUOTA_WINDOW_SECONDS };
        let receipt = self.store.submit_feedback(command, quota).await?;
        receipt.validate()?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        FEEDBACK_ANONYMOUS_HOURLY_LIMIT, FEEDBACK_USER_HOURLY_LIMIT, FeedbackIntakePolicy,
        FeedbackIntakeService, SubmitFeedbackInput,
    };
    use crate::ports::feedback::{
        FeedbackError, FeedbackFuture, FeedbackIntakeStore, FeedbackQuota, FeedbackReceipt,
        FeedbackSubmitter, SubmitFeedbackCommand,
    };
    use crate::ports::test_support::block_on;

    /// 记录每次受理收到的额度；不模拟账本。
    #[derive(Default)]
    struct Recorder {
        quotas: Mutex<Vec<FeedbackQuota>>,
    }

    impl FeedbackIntakeStore for Recorder {
        fn replay_feedback(
            &self,
            _command: SubmitFeedbackCommand,
        ) -> FeedbackFuture<'_, Option<FeedbackReceipt>> {
            Box::pin(async { Ok(None) })
        }

        fn submit_feedback(
            &self,
            _command: SubmitFeedbackCommand,
            quota: FeedbackQuota,
        ) -> FeedbackFuture<'_, FeedbackReceipt> {
            self.quotas.lock().expect("额度记录").push(quota);
            Box::pin(async {
                Ok(FeedbackReceipt {
                    feedback_id: Uuid::from_u128(9),
                    created_at: Timestamp::from_timestamp(1_763_200_000, 0).expect("样本时刻"),
                    replayed: false,
                })
            })
        }
    }

    fn input(guest_name: Option<&'static str>) -> SubmitFeedbackInput<'static> {
        SubmitFeedbackInput {
            command_id: Uuid::from_u128(1),
            category: "problem",
            body: "正文",
            guest_name,
        }
    }

    fn service(anonymous_enabled: bool) -> (Arc<Recorder>, FeedbackIntakeService) {
        let store = Arc::new(Recorder::default());
        let service =
            FeedbackIntakeService::new(store.clone(), FeedbackIntakePolicy { anonymous_enabled });
        (store, service)
    }

    #[test]
    fn anonymous_submission_is_rejected_unless_the_deployment_enables_it() {
        let (_, closed) = service(false);
        assert_eq!(closed.command(None, input(None)), Err(FeedbackError::AnonymousDisabled));
        assert!(closed.command(Some(Uuid::from_u128(7)), input(None)).is_ok());

        let (_, open) = service(true);
        let command = open.command(None, input(Some("Visitor"))).expect("访客命令");
        assert_eq!(
            command.submitter,
            FeedbackSubmitter::Anonymous { guest_name: Some("Visitor".to_owned()) }
        );
    }

    #[test]
    fn signed_in_submission_never_takes_identity_or_name_from_the_body() {
        let (_, service) = service(true);
        let user_id = Uuid::from_u128(7);
        let command = service.command(Some(user_id), input(None)).expect("账号命令");
        assert_eq!(command.submitter, FeedbackSubmitter::User { user_id });
        assert_eq!(
            service.command(Some(user_id), input(Some("Visitor"))),
            Err(FeedbackError::Invalid)
        );
        assert_eq!(
            service
                .command(Some(user_id), SubmitFeedbackInput { category: "other", ..input(None) }),
            Err(FeedbackError::Invalid)
        );
    }

    #[test]
    fn quota_follows_the_submitter_scope() {
        let (store, service) = service(true);
        let user = service.command(Some(Uuid::from_u128(7)), input(None)).expect("账号命令");
        let guest = service.command(None, input(None)).expect("访客命令");
        block_on(service.submit(user)).expect("账号受理");
        block_on(service.submit(guest)).expect("访客受理");
        let limits: Vec<u32> =
            store.quotas.lock().expect("额度记录").iter().map(|quota| quota.limit).collect();
        assert_eq!(limits, [FEEDBACK_USER_HOURLY_LIMIT, FEEDBACK_ANONYMOUS_HOURLY_LIMIT]);
    }
}
