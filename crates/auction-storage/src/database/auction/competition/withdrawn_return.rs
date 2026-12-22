//! 撤拍装备的单件零金额寄回义务写入；单 lot 撤回与整场取消共用同一组 INSERT。

use auction_application::core::CompetitionTransactionError;
use auction_domain::{AuctionId, CommandId, EquipmentId, LotId, deterministic_uuid};
use auction_time::Timestamp;
use uuid::Uuid;

use super::PostgresCompetitionTransaction;
use super::mapping::map_sql_error;

/// 在调用方事务内写入寄回义务与待发送的履约行。
///
/// 义务 ID 由命令与 lot 确定性派生，保证同一命令重放不会产生第二份责任（不变量 1）。
#[expect(
    clippy::too_many_arguments,
    reason = "参数逐项提供退回义务 INSERT 的绑定值，结构体包装只会复制同一组字段"
)]
pub(super) async fn insert_withdrawn_return(
    transaction: &mut PostgresCompetitionTransaction,
    command_id: CommandId,
    auction_id: AuctionId,
    lot_id: LotId,
    equipment_id: EquipmentId,
    submission_id: Option<Uuid>,
    world_id: &str,
    seller: &str,
    policy_version: i32,
    now: Timestamp,
) -> Result<(), CompetitionTransactionError> {
    let obligation_id = deterministic_uuid(
        command_id,
        &format!("settlement-obligation:{lot_id}:withdrawn_return"),
        1,
    );
    let transaction = transaction.transaction_mut();
    sqlx::query(
        "INSERT INTO public.settlement_obligations
            (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
             obligation_kind, business_state, state_version, recipient_user_id,
             recipient_game_identity, amount, carrier_credit, equipment_id, submission_id,
             prerequisite_obligation_id, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, 'withdrawn_return', 'ready', 1, NULL,
                 NULLIF($7, ''), 0, 0, $8, $9, NULL, $10, $10)",
    )
    .bind(obligation_id)
    .bind(auction_id.as_uuid())
    .bind(lot_id.as_uuid())
    .bind(world_id)
    .bind(command_id.as_uuid())
    .bind(policy_version)
    .bind(seller)
    .bind(equipment_id.as_uuid())
    .bind(submission_id)
    .bind(now)
    .execute(&mut **transaction)
    .await
    .map_err(map_sql_error)?;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation)
         VALUES ($1, 'pending', $2, 'send')",
    )
    .bind(obligation_id)
    .bind(world_id)
    .execute(&mut **transaction)
    .await
    .map_err(map_sql_error)?;
    Ok(())
}
