//! PostgreSQL 竞价事务的追加式审计写入。

use auction_application::core::{
    CompetitionCommandAuditContext, CompetitionTransactionError, SlowProxyExecutionContext,
};
use auction_domain::{AcceptedBid, CompetitionPlan};
use auction_time::Timestamp;
use serde_json::json;
use uuid::Uuid;

use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::mapping::map_sql_error;
use crate::database::operations::audit_health::AuditWriteResult;

/// 为每个外部 Public 竞价命令写入唯一的一条审计。
pub(in crate::database::auction::competition) async fn insert_audit_for_public_command(
    transaction: &mut PostgresCompetitionTransaction,
    plan: &CompetitionPlan,
    context: CompetitionCommandAuditContext,
) -> Result<(), CompetitionTransactionError> {
    let record = crate::database::auction::competition_audit::competition_command_audit_record(
        plan, context,
    )?;
    let database = transaction.transaction_mut()?;
    sqlx::query(
        r#"INSERT INTO public.audit_records
            (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id, result,
             request_id, source, metadata)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'success', NULL, $8, $9)"#,
    )
    .bind(Uuid::new_v4())
    .bind(record.occurred_at)
    .bind(record.actor_type)
    .bind(record.actor_id)
    .bind(record.action)
    .bind(record.entity_type)
    .bind(record.entity_id)
    .bind(record.source)
    .bind(record.metadata)
    .execute(&mut **database)
    .await
    .record_audit_failure()
    .map_err(map_sql_error)?;
    Ok(())
}

pub(in crate::database::auction::competition) async fn insert_audit_for_bid(
    transaction: &mut PostgresCompetitionTransaction,
    bid: &AcceptedBid,
    occurred_at: Timestamp,
    request_id: Option<&str>,
) -> Result<(), CompetitionTransactionError> {
    // 只有普通出价才属于 public_user 的 place_bid；代理/生命周期驱动的成交不能记成
    // 公开用户动作（append-only 审计的归属只随事实追加），否则失败关闭。
    if bid.mechanism != auction_domain::BidMechanism::Ordinary {
        return Err(crate::database::auction::competition::mapping::invalid_state(
            "place_bid 审计只接受普通出价",
        ));
    }
    let metadata = json!({
        "bid_id": bid.id.as_uuid(),
        "command_id": bid.command_id.as_uuid(),
        "amount": bid.amount.value(),
        "mechanism": bid.mechanism.as_str(),
        "state_version": bid.state_version,
    });
    let transaction = transaction.transaction_mut()?;
    sqlx::query(
        r#"INSERT INTO public.audit_records
            (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id, result, request_id, source, metadata)
         VALUES ($1, $2, 'public_user', $3, 'place_bid', 'lot', $4, 'success', $5, 'public', $6)"#,
    )
    .bind(Uuid::new_v4())
    // 审计发生时刻取锁后取得的命令时间，而不是事务开始时刻：长事务里的迟到出价不能
    // 排在自己先写入的竞价事实之前。
    .bind(occurred_at)
    .bind(bid.bidder_id.as_uuid().to_string())
    .bind(bid.lot_id.as_uuid().to_string())
    .bind(request_id)
    .bind(metadata)
    .execute(&mut **transaction)
    .await
    .record_audit_failure()
    .map_err(map_sql_error)?;
    Ok(())
}

pub(in crate::database::auction::competition) async fn insert_audit_for_proxy_changes(
    transaction: &mut PostgresCompetitionTransaction,
    plan: &CompetitionPlan,
    command_id: auction_domain::CommandId,
    request_id: Option<&str>,
) -> Result<(), CompetitionTransactionError> {
    for transition in &plan.proxy_transitions {
        let metadata = json!({
            "command_id": command_id.as_uuid(),
            "authorization_id": transition.authorization_id.as_uuid(),
            "transition_kind": transition.kind.as_str(),
            "state_version": transition.state_version,
        });
        let transaction = transaction.transaction_mut()?;
        sqlx::query(
            r#"INSERT INTO public.audit_records
                (id, actor_type, actor_id, action, entity_type, entity_id, result, request_id, source, metadata)
             VALUES ($1, 'system', 'auction-application', 'proxy_transition',
                     'proxy_authorization', $2, 'success', $3, 'system', $4)"#,
        )
        .bind(Uuid::new_v4())
        .bind(transition.authorization_id.as_uuid().to_string())
        .bind(request_id)
        .bind(metadata)
        .execute(&mut **transaction)
        .await
        .record_audit_failure()
        .map_err(map_sql_error)?;
    }
    Ok(())
}

/// 写入格式已冻结的慢速代理 Worker 审计；不把它伪装成 Public 用户出价。
pub(in crate::database::auction::competition) async fn insert_audit_for_slow_proxy(
    transaction: &mut PostgresCompetitionTransaction,
    plan: &CompetitionPlan,
    context: SlowProxyExecutionContext,
) -> Result<(), CompetitionTransactionError> {
    context.validate()?;
    let mut metadata = json!({
        "lot_id": plan.final_lot.lot_id.as_uuid(),
        "authorization_id": context.authorization_id.as_uuid(),
        "generation": context.generation,
        "due_at": context.due_at,
        "price_changed": !plan.public_bids.is_empty(),
    });
    if let Some(next_due_at) = plan.final_lot.slow_due_at {
        metadata["next_due_at"] = json!(next_due_at);
    }
    let transaction = transaction.transaction_mut()?;
    sqlx::query(
        r#"INSERT INTO public.audit_records
            (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id, result,
             request_id, source, metadata)
         VALUES ($1, $2, 'system', 'auction-worker', 'lot.slow_proxy_tick', 'lot', $3,
                 'success', NULL, 'worker', $4)"#,
    )
    .bind(Uuid::new_v4())
    .bind(context.executed_at)
    .bind(plan.final_lot.lot_id.as_uuid().to_string())
    .bind(metadata)
    .execute(&mut **transaction)
    .await
    .record_audit_failure()
    .map_err(map_sql_error)?;
    Ok(())
}
