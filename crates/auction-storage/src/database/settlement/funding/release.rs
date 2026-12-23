//! 系统已证明未开始外写的投递的占用释放：原分配从 unknown 恢复为 available 并清空投递指针。
//!
//! 与退件返还不同，释放不创建来源也不改变金额：这笔钱从未离开账户，只是把占用交还给原用途，
//! 由换了身份的新投递重新经 reserve/in_flight/spent 资金门。历史绑定
//! （`settlement_funding_delivery_bindings`）保留，旧投递此后仍被判为有资金关联；它的迟到回调按
//! 投递指针找不到分配、也没有返还事实，由 `finish_funded_delivery` 以冲突拒绝。准入（系统未外写
//! 证明、无 Sent 证据、无退件绑定）由调用方 `delivery::unsent_release` 在同一事务内判定。

#[cfg(feature = "test-db")]
use auction_application::settlement::FundingDeliveryOutcome;
use auction_application::settlement::{FundingError, FundingMutation};
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::account::LockedFundingAccount;
use crate::database::settlement::funding::ledger::{complete, replay, state_entry};
use crate::database::settlement::funding::storage;

/// 释放一笔未寄出的占用。分配必须仍是该账户、该投递、原额的 unknown 占用，任一不符即冲突，
/// 不做任何修正（不变量 6）；状态分录 `release`、命令账本与账户版本同事务写入（不变量 3）。
/// 同一命令重放不重复追加分录（不变量 1）；冻结账户同样放行，否则未知占用永远挡住解冻。
/// 调用方已持资金锁前缀。
pub async fn release_funded_delivery(
    tx: &mut Transaction<'_, Postgres>,
    account: &LockedFundingAccount,
    command: &FundingMutation,
    delivery_id: Uuid,
    allocation_id: Uuid,
    amount: i64,
) -> Result<(), FundingError> {
    if delivery_id.is_nil() || allocation_id.is_nil() || amount <= 0 {
        return Err(FundingError::Invalid);
    }
    if replay(tx, account, command, "release", delivery_id).await? {
        return Ok(());
    }
    let released = sqlx::query(
        r#"UPDATE public.settlement_funding_allocations
           SET state='available',
               delivery_id=NULL,
               state_version=state_version+1
           WHERE id=$1 AND uid=$2 AND state='unknown' AND amount=$3 AND delivery_id=$4
             AND purpose IN ('seller','refund') AND consignment_contract_id IS NULL"#,
    )
    .bind(allocation_id)
    .bind(account.uid())
    .bind(amount)
    .bind(delivery_id)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    if released.rows_affected() != 1 {
        return Err(FundingError::Conflict);
    }
    state_entry(tx, account.uid(), command, allocation_id, amount, "release").await?;
    complete(tx, account, command, "release", delivery_id).await
}

/// 集成测试入口：锁给定 UID 的资金账户后，对投递直接回写一次资金结论，成功提交、失败回滚；用于
/// 验证已释放投递的迟到回调被资金 owner 拒绝。只在 `test-db` 构建。
#[cfg(feature = "test-db")]
impl crate::database::DatabaseStore {
    pub async fn test_finish_funded_delivery(
        &self,
        uid: &str,
        delivery_id: Uuid,
        outcome: FundingDeliveryOutcome,
    ) -> Result<(), FundingError> {
        let mut tx = self.pool().begin().await.map_err(storage)?;
        let account = crate::database::settlement::funding::lock_funding_account(&mut tx, uid)
            .await?
            .ok_or(FundingError::Unavailable)?;
        match crate::database::settlement::funding::finish_funded_delivery(
            &mut tx,
            &account,
            delivery_id,
            outcome,
        )
        .await
        {
            Ok(()) => tx.commit().await.map_err(storage),
            Err(error) => {
                tx.rollback().await.map_err(storage)?;
                Err(error)
            }
        }
    }
}
