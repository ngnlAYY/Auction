//! 恢复 Take 取得系统领取回执证明后的动作恢复：巡检把结果未知的 Take 投递证明为成功时，同事务
//! 把停在人工核对的恢复动作改回 enqueued，交给恢复 Worker 按既有观察路径收口。

use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::recovery::scheduler::blocking::action_blocks_recovery;

/// 调用方已按 recovery→credentials→actions→delivery 锁序取得相关行，并把投递改写为带领取回执
/// 证明的成功。只恢复由这次 Take 的未知结果形成的人工核对：动作必须仍是
/// `manual_reconcile` / `recovery_outcome_unknown` 且没有证明，父恢复记录未完成、未落定结论，投递
/// 身份（来源、冻结命令与摘要）与动作逐项相等，回执证明种类、理由与目标邮件（动作来源退件的
/// MID）逐项相符。任一不符返回 `None`，调用方须整体回滚，投递保持人工核对（不变量 6）。
///
/// 回执引用里的世界是 Take 的执行世界，不是恢复记录的世界：`cancel_carrier_take` 属于 isekai
/// 的恢复记录，但载体 COD 的退件在 main 收件箱领取（与领取时确定的执行世界、巡检写入的
/// `mooglemail:{执行世界}:take:{MID}` 同一口径）。动作种类、恢复记录世界、退件所在世界与投递的
/// 载荷世界四者必须相符。
///
/// 不重排投递、不产生外部写入（不变量 4）；提升 fencing 让旧领取失效，父记录只在阻断正是这条
/// 投递的未知结果时按共用口径重算，并追加审计（不变量 8）。
// 生产调用方是邮箱巡检的恢复 Take 证明出口（同一修复系列的后续批次接入）；接入后删除本例外。
#[cfg_attr(not(feature = "test-db"), allow(dead_code))]
pub(crate) async fn resume_after_take_proof(
    transaction: &mut Transaction<'_, Postgres>,
    delivery_id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    let resumed: Option<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE public.settlement_recovery_actions AS action
         SET execution_state='enqueued',last_error_code=NULL,
             claim_token=NULL,claimed_at=NULL,claim_expires_at=NULL,
             claim_fencing=action.claim_fencing+1,state_version=action.state_version+1,
             next_attempt_at=NULL,completed_at=NULL,updated_at=clock_timestamp()
         FROM public.settlement_recoveries AS recovery,public.deliveries AS delivery,
              public.inbound_mail AS inbound
         WHERE action.delivery_id=$1 AND delivery.id=$1
           AND recovery.id=action.recovery_id AND recovery.stage<>'completed'
           AND recovery.resolution IS NULL
           AND action.kind IN ('reclaim_equipment_take','cancel_carrier_take','recover_equipment_take')
           AND action.execution_state='manual_reconcile'
           AND action.last_error_code='recovery_outcome_unknown'
           AND action.proof_kind IS NULL AND action.proof_reference IS NULL
           AND action.proof_digest IS NULL AND action.proof_observed_at IS NULL
           AND recovery.world_id
               =CASE WHEN action.kind='reclaim_equipment_take' THEN 'main' ELSE 'isekai' END
           AND inbound.id=action.source_mail_id
           AND inbound.world_id
               =CASE WHEN action.kind='recover_equipment_take' THEN 'isekai' ELSE 'main' END
           AND COALESCE(delivery.payload_world,'main')=inbound.world_id
           AND delivery.origin_kind='settlement_recovery_action'
           AND delivery.origin_id='recovery:'||recovery.id::text
           AND delivery.command_id=action.prepare_command_id
           AND delivery.request_digest=action.prepare_request_digest
           AND delivery.activation_command_id=action.activate_command_id
           AND delivery.activation_request_digest=action.activate_request_digest
           AND delivery.payload_operation='take'
           AND delivery.status='succeeded'
           AND delivery.result_metadata->>'proof'='action_recovered_inbox_v1'
           AND delivery.result_metadata->>'reason'='take_receipt_proven'
           AND delivery.external_reference
               ='mooglemail:'||inbound.world_id||':take:'||inbound.external_mail_id
         RETURNING action.id,action.recovery_id",
    )
    .bind(delivery_id)
    .fetch_optional(&mut **transaction)
    .await?;
    let Some((action_id, recovery_id)) = resumed else { return Ok(None) };
    // 父 recovery 已锁定；其它动作的完成/失败也先锁此行，因此当前阻断投影不会穿插变化。
    sqlx::query(concat!(
        "WITH other_blocker AS (
             SELECT COALESCE(other.last_error_code,'recovery_delivery_conflict') AS code,
                    CASE WHEN other.execution_state='manual_reconcile' THEN other.delivery_id ELSE NULL END AS delivery_id
             FROM public.settlement_recovery_actions AS other
             INNER JOIN public.settlement_recoveries AS parent ON parent.id=other.recovery_id
             WHERE other.recovery_id=$1 AND other.id<>$2 AND ",
        action_blocks_recovery!("other", "parent"),
        "
             ORDER BY other.id LIMIT 1
         )
         UPDATE public.settlement_recoveries
         SET blocking_code=(SELECT code FROM other_blocker),
             manual_reconcile_delivery_id=(SELECT delivery_id FROM other_blocker),
             state_version=state_version+1,updated_at=clock_timestamp()
         WHERE id=$1 AND stage<>'completed' AND resolution IS NULL
           AND blocking_code='recovery_outcome_unknown' AND manual_reconcile_delivery_id=$3",
    ))
    .bind(recovery_id)
    .bind(action_id)
    .bind(delivery_id)
    .execute(&mut **transaction)
    .await?;
    insert_audit(
        transaction,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::Clock,
            actor_type: "system",
            actor_id: "auction-recovery",
            action: "auction.recovery.delivery_proven",
            entity_type: "settlement_recovery_action",
            entity_id: &action_id.to_string(),
            result: "success",
            request_id: None,
            source: "worker",
            metadata: serde_json::json!({
                "delivery_id": delivery_id,
                "recovery_id": recovery_id,
                "state": "enqueued",
                "delivery_requeued": false,
            }),
        },
    )
    .await?;
    Ok(Some(action_id))
}

/// 集成测试入口：在独立事务里调用 [`resume_after_take_proof`]，恢复成功即提交，否则回滚（与
/// 生产调用方“返回 `None` 时整体回滚”的约定一致）。
#[cfg(feature = "test-db")]
pub async fn test_resume_after_take_proof(
    store: &crate::DatabaseStore,
    delivery_id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    let mut transaction = store.pool().begin().await?;
    let resumed = resume_after_take_proof(&mut transaction, delivery_id).await?;
    if resumed.is_some() {
        transaction.commit().await?;
    } else {
        transaction.rollback().await?;
    }
    Ok(resumed)
}
