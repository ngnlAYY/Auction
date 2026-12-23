//! 作废“已起写但系统证明未写信”的派发尝试：命令 ID 与摘要只由本层按尝试与依据确定性派生。
//!
//! 保护不变量 1、4、6：同一尝试同一依据的每次调用都是同一命令、同一请求，提交结果未知后原样重试得到
//! 原结果；作废只换来同一轮、同一投递以新 fence 重新起写的资格，本层不铸造任何 POST 许可。

use auction_domain::consignment::dispatch::AttemptKey;
use uuid::Uuid;

use super::DispatchService;
use super::encoding;
use crate::ports::consignment::{ConsignmentError, VoidAttempt, VoidBasis, VoidReceipt};

/// 组装作废命令；执行器经 [`DispatchService::void_attempt`] 使用，草稿丢弃的同事务入口由存储直接调用。
pub fn void_attempt_command(
    attempt: AttemptKey,
    basis: VoidBasis,
    basis_code: &'static str,
    holder_claim_token: Option<Uuid>,
) -> VoidAttempt {
    let (command_id, request_hash) = encoding::void_attempt(&attempt, basis, basis_code);
    VoidAttempt { command_id, request_hash, attempt, basis, basis_code, holder_claim_token }
}

impl DispatchService {
    /// 以系统证明作废一次起写；重试时命令 ID 与摘要不变。
    pub async fn void_attempt(
        &self,
        attempt: AttemptKey,
        basis: VoidBasis,
        basis_code: &'static str,
        holder_claim_token: Option<Uuid>,
    ) -> Result<VoidReceipt, ConsignmentError> {
        self.store
            .void_attempt(void_attempt_command(attempt, basis, basis_code, holder_claim_token))
            .await
    }
}
