//! 记录 Recovery 退回并建立下一步 action 的事务入口。

use auction_application::recovery::RecoveryReturnAdvance;
use auction_application::settlement::{
    SettlementReturnDispatchRequest, recovery_return_evidence, system_return_matches_obligation,
};
use auction_domain::{RecoveryStage, SettlementObligationKind};
use auction_time::{TimeDelta, Timestamp};
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::RowField;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::recovery::scheduler::mapping::valid_external_reference;
use crate::database::recovery::scheduler::payment_default::{RecallClosure, close_payment_recall};
use crate::database::recovery::scheduler::repository_error;
use crate::database::recovery::scheduler::returns::action::{
    RecoveryActionError, insert_recovery_action,
};
use crate::database::recovery::scheduler::returns::model::{
    RecoveryActionInsert, RecoveryReturnRow,
};
use crate::database::recovery::scheduler::returns::validation::expected_recovery_return;
use crate::database::settlement::fulfillment::system_settlement_return_source;

/// 退件收件时间下界在结算所在分钟之前再留出的远端时钟余量。
const RETURN_CLOCK_SLACK: TimeDelta = TimeDelta::minutes(2);

pub(crate) async fn record_return_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
) -> Result<Option<RecoveryReturnAdvance>, auction_application::core::RepositoryError> {
    crate::database::retry_serializable(
        pool,
        auction_observability::DatabaseTransactionOwner::Recovery,
        RecoveryActionError::retryable,
        || record_return_postgres_once(pool, now),
    )
    .await
    .map_err(RecoveryActionError::into_repository)
}

async fn record_return_postgres_once(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
) -> Result<Option<RecoveryReturnAdvance>, RecoveryActionError> {
    let mut transaction = pool.begin_serializable().await?;

    // 只消费来源可证明为系统 `[RTS]` 的退件：义务 ID 可由公开 ID 推出，旧的无前缀兼容入口留下
    // 的记录由结算退件消费方隔离，不计次数、不改变恢复状态（不变量 6）。两边分区互斥。
    let Some(row) = sqlx::query_as::<_, RecoveryReturnRow>(concat!(
        r#"SELECT recovery.id AS recovery_id,
                  inbound.id AS return_mail_id,
                  inbound.external_mail_id AS return_external_mail_id,
                  inbound.world_id AS return_world_id,
                  inbound.decision_metadata AS return_metadata,
                  inbound.received_at AS return_received_at,
                  inbound.sender AS return_sender,
                  inbound.subject AS return_subject,
                  obligation.id AS returned_obligation_id,
                  obligation.obligation_kind AS returned_obligation_kind,
                  obligation.carrier_credit AS returned_carrier_credit,
                  equipment.external_equipment_id,
                  recovery.world_id AS recovery_world_id,
                  recovery.cod_return_count,
                  recovery.cod_return_limit,
                  recovery.payment_obligation_id,
                  recovery.equipment_obligation_id,
                  recovery.payment_default_at,
                  recovery.state_version,
                  recovery.created_at
           FROM public.settlement_recoveries AS recovery
           INNER JOIN public.inbound_mail AS inbound
               ON inbound.decision_metadata ->> 'obligation_id' IN (
                   recovery.payment_obligation_id::text,
                   recovery.equipment_obligation_id::text
               )
           LEFT JOIN public.settlement_recovery_return_handoffs AS handoff
               ON handoff.return_mail_id = inbound.id
           INNER JOIN public.settlement_obligations AS obligation
               ON obligation.id::text = inbound.decision_metadata ->> 'obligation_id'
           INNER JOIN public.equipment AS equipment
               ON equipment.id = recovery.equipment_id
           -- 接管引用允许原 recovery 已预关联该退件；仍要求无消费事实，由本事务沿用旧分类消费一次。
           WHERE (
                 recovery.return_mail_id IS NULL
                 OR (recovery.return_mail_id = inbound.id AND handoff.id IS NOT NULL)
             )
             AND recovery.stage <> 'completed'
             -- 带人工核对投递指针的记录不自动推进：指针属于别的动作时，退件不能替它作出结论。
             -- 退件保持未消费；管理员经 delivery_retry 清掉阻断与指针后由本函数照常消费。
             -- 唯一例外是指针属于本记录的召回动作：原付款邮件的退件到达即是召回的结果（维护者
             -- 手工召回或买家自行退回同理），照常消费并在下面的 UPDATE 中清空指针。
             AND (
                 recovery.manual_reconcile_delivery_id IS NULL
                 OR EXISTS (
                     SELECT 1
                     FROM public.settlement_recovery_actions AS recall
                     WHERE recall.recovery_id = recovery.id
                       AND recall.kind = 'payment_recall'
                       AND recall.delivery_id = recovery.manual_reconcile_delivery_id
                 )
             )
             AND inbound.mail_kind = 'delivery'
             AND inbound.status = 'accepted'
             AND inbound.received_at <= $1
             AND NOT EXISTS (
                 SELECT 1
                 FROM public.settlement_recovery_return_consumptions AS consumed
                 WHERE consumed.return_mail_id = inbound.id
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM public.settlement_return_evidence AS evidence
                 WHERE evidence.return_mail_id = inbound.id
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM public.settlement_obligation_fulfillments AS fulfillment
                 WHERE fulfillment.obligation_id = obligation.id
                   AND fulfillment.execution_state = 'satisfied'
             )
             AND ((
                 inbound.decision_code = 'settlement_recovery_returned'
                 AND "#,
        system_settlement_return_source!(),
        r#"
             ) OR (
                 handoff.id IS NOT NULL
                 AND handoff.recovery_id = recovery.id
                 AND handoff.obligation_id = obligation.id
             ))
           ORDER BY inbound.received_at, inbound.id, recovery.id
           LIMIT 1
           FOR UPDATE OF recovery SKIP LOCKED"#
    ))
    .bind(now)
    .fetch_optional(&mut *transaction)
    .await?
    else {
        transaction.commit().await?;
        return Ok(None);
    };

    // 收件箱时间只有分钟精度，created_at 却是亚秒级的结算时刻，远端时钟也可能略有偏差：下界取
    // 结算所在分钟再减时钟余量。仍早于下界或晚于本轮时刻的退件不能证明属于本次结算，按证据
    // 不符隔离转人工核对，不建自动动作（不变量 6 失败关闭）；不能返回错误，否则 LIMIT 1 队头
    // 每轮重选同一行，整个退件阶段停摆。
    let earliest_received_at = row
        .created_at
        .with_second(0)
        .and_then(|value| value.with_nanosecond(0))
        .and_then(|value| value.checked_sub_signed(RETURN_CLOCK_SLACK))
        .ok_or_else(|| repository_error("recovery 创建时间无法换算退件时间下界"))?;
    let received_in_window =
        row.return_received_at >= earliest_received_at && row.return_received_at <= now;
    if !valid_external_reference(&row.return_external_mail_id)
        || row.recovery_id.is_nil()
        || row.return_mail_id.is_nil()
        || row.returned_obligation_id.is_nil()
        || row.payment_obligation_id.is_nil()
        || row.equipment_obligation_id.is_some_and(|value| value.is_nil())
    {
        return Err(repository_error("recovery 退回邮件持久化事实无效").into());
    }

    // 证据与结算退件消费方共用同一严格模型：邮件处理器按系统后缀追加的正文事实照常解析，未知键、
    // 缺键或越界仍失败关闭；不能各维护一份字段集合，否则处理器新增证据键会让这里每轮在队头报错。
    let evidence = recovery_return_evidence(&row.return_metadata)
        .ok_or_else(|| repository_error("recovery 退回邮件 metadata 不是严格的证据对象"))?;
    if evidence.obligation_id != row.returned_obligation_id {
        return Err(repository_error("recovery 退回邮件 obligation 引用冲突").into());
    }

    // 查询已证明发件人与 `[RTS]` 主题；这里再把主题绑定到义务种类的 canonical 主题，主题与种类
    // 不符同样按证据不符隔离。
    let subject_matches = matches!(
        (row.return_sender.as_deref(), row.return_subject.as_deref(),
         SettlementObligationKind::from_name(&row.returned_obligation_kind)),
        (Some(sender), Some(subject), Some(kind))
            if system_return_matches_obligation(sender, subject, kind, row.returned_obligation_id)
    );
    let expected = expected_recovery_return(&row);
    // 恢复记录的付款与交付义务只有首寄：带派发引用的退件不能证明退回的是本记录的那次发送，按内容
    // 不符隔离。
    let content_matches = subject_matches
        && evidence.dispatch == SettlementReturnDispatchRequest::First
        && expected.as_ref().is_some_and(|expected| {
            evidence.assets.credits == expected.expected_credits
                && evidence.assets.cod == expected.expected_cod
                && evidence.assets.attachment_ids == expected.expected_attachment_ids
        });
    let blocking_code =
        (!received_in_window || !content_matches).then(|| "evidence_mismatch".to_owned());

    if !(1..=10).contains(&row.cod_return_limit) {
        return Err(repository_error("recovery COD 退回上限无效").into());
    }
    let next_return_count = row
        .cod_return_count
        .checked_add(1)
        .filter(|count| *count <= row.cod_return_limit)
        .ok_or_else(|| repository_error("recovery COD 退回次数超出上限"))?;
    // 消费唯一事实与计数、后续动作同事务提交；重寄只能清当前指针，不能释放原邮件。
    sqlx::query(
        "INSERT INTO public.settlement_recovery_return_consumptions
             (return_mail_id, recovery_id, recorded_at) VALUES ($1, $2, $3)",
    )
    .bind(row.return_mail_id)
    .bind(row.recovery_id)
    .bind(now)
    .execute(&mut *transaction)
    .await?;
    let updated = sqlx::query(
        r#"UPDATE public.settlement_recoveries
           SET return_mail_id = $1,
               return_external_mail_id = $2,
               stage = 'reclaiming',
               blocking_code = $3,
               -- 候选条件保证指针为空或属于召回动作；阻断码可能被清空，指针必须一并清空
               -- （settlement_recoveries_check9）。
               manual_reconcile_delivery_id = NULL,
               cod_return_count = $4,
               resolution = NULL,
               relisted_auction_id = NULL,
               relisted_lot_id = NULL,
               custody_proof_kind = NULL,
               custody_proof_reference = NULL,
               custody_proof_digest = NULL,
               custody_proof_observed_at = NULL,
               next_attempt_at = NULL,
               state_version = state_version + 1,
               updated_at = $5
           WHERE id = $6
             AND state_version = $7
             AND (return_mail_id IS NULL OR return_mail_id = $1)
             AND stage <> 'completed'
           RETURNING id, stage, state_version"#,
    )
    .bind(row.return_mail_id)
    .bind(&row.return_external_mail_id)
    .bind(&blocking_code)
    .bind(next_return_count)
    .bind(now)
    .bind(row.recovery_id)
    .bind(row.state_version)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or_else(|| repository_error("recovery 退回邮件记录 fence 已失效"))?;

    if let Some(blocking_code) = &blocking_code {
        // 隔离与消费、阻断同事务追加审计（不变量 8）：阻断码统一为 evidence_mismatch，原因区分
        // 时间越界与内容不符，并带上退件身份与时间证据供人工核对。
        let reason =
            if received_in_window { "content_mismatch" } else { "received_outside_window" };
        insert_audit(
            &mut *transaction,
            AuditRow {
                id: Uuid::new_v4(),
                occurred_at: AuditTime::At(now),
                actor_type: "system",
                actor_id: "auction-recovery",
                action: "recovery.return_blocked",
                entity_type: "settlement_recovery",
                entity_id: &row.recovery_id.to_string(),
                result: "success",
                request_id: None,
                source: "worker",
                metadata: serde_json::json!({
                    "blocking_code": blocking_code,
                    "reason": reason,
                    "return_mail_id": row.return_mail_id.to_string(),
                    "return_received_at": row.return_received_at.to_rfc3339(),
                    "earliest_received_at": earliest_received_at.to_rfc3339(),
                }),
            },
        )
        .await?;
    }

    // 原付款邮件已退回 Bot：召回动作同事务收口，不再等待 Sent 侧观察；证据不符的退件同样让召回
    // 失去对象，后续由人工核对接管。
    if row.returned_obligation_id == row.payment_obligation_id {
        close_payment_recall::<RecoveryActionError>(
            &mut transaction,
            row.recovery_id,
            RecallClosure::ReturnRecorded { return_external_mail_id: &row.return_external_mail_id },
            now,
        )
        .await?;
    }

    let mut action_kinds = Vec::new();
    if let Some(expected) = expected.filter(|_| blocking_code.is_none()) {
        insert_recovery_action(
            &mut transaction,
            RecoveryActionInsert {
                recovery_id: row.recovery_id,
                kind: expected.kind,
                ordinal: 1,
                source_mail_id: Some(row.return_mail_id),
                expected_credits: expected.expected_credits,
                expected_cod: expected.expected_cod,
                expected_attachment_ids: &expected.expected_attachment_ids,
                reason: None,
                now,
                reset_existing: true,
            },
        )
        .await?;
        action_kinds.push(expected.kind.to_owned());

        // 付款违约，或达到该 recovery 冻结的退回上限时拉黑买家：违约用固定的公开理由，退回达到
        // 上限把实际次数写入公开理由。
        let defaulted = row.payment_default_at.is_some();
        if (defaulted || next_return_count >= row.cod_return_limit)
            && matches!(expected.kind, "reclaim_equipment_take" | "cancel_carrier_take")
        {
            let reason = if defaulted {
                auction_application::admin::RECOVERY_BUYER_BLACKLIST_PAYMENT_DEFAULT_REASON
                    .to_owned()
            } else {
                auction_application::admin::recovery_buyer_blacklist_reason(
                    u32::try_from(next_return_count)
                        .map_err(|_| repository_error("recovery COD 退回次数无效"))?,
                )
            };
            insert_recovery_action(
                &mut transaction,
                RecoveryActionInsert {
                    recovery_id: row.recovery_id,
                    kind: "buyer_blacklist",
                    ordinal: 2,
                    source_mail_id: None,
                    expected_credits: 0,
                    expected_cod: 0,
                    expected_attachment_ids: &[],
                    reason: Some(&reason),
                    now,
                    reset_existing: false,
                },
            )
            .await?;
            action_kinds.push("buyer_blacklist".to_owned());
        }
    }

    let recovery_id: Uuid = updated.try_get("id")?;
    let stage = updated.try_named("stage", RecoveryStage::from_name)?;
    let state_version: i64 = updated.try_get("state_version")?;
    transaction.commit().await?;
    Ok(Some(RecoveryReturnAdvance {
        recovery_id: auction_domain::SettlementId::from_uuid(recovery_id),
        return_mail_id: row.return_mail_id,
        stage,
        blocking_code,
        action_kinds,
        state_version,
        recorded_at: now,
    }))
}
