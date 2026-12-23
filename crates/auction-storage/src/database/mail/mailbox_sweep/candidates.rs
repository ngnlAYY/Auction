//! 未证明 MoogleMail 发送的投影与持久轮转：冻结尝试身份优先，旧行只保留安全恢复所需字段。

use auction_application::delivery::{DeliverySendExpectation, DeliveryTakeExpectation};
use auction_application::mail::{
    MoogleMailboxReturnTakeIdentity, MoogleMailboxSweepBatch, MoogleMailboxSweepCandidate,
    MoogleMailboxSweepPosition, MoogleMailboxUnprovenSend,
};
use auction_application::settlement::settlement_return_original_body;
use auction_time::Timestamp;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{FromRow, Postgres, Row};
use uuid::Uuid;

use crate::database::SqlContext;
use crate::database::TrackedPool;
use crate::database::storage_error;

/// 未证明发送的单行投影。
#[derive(sqlx::FromRow)]
pub(super) struct UnprovenSendRow {
    delivery_id: Uuid,
    origin_kind: String,
    recipient: String,
    cod: i64,
    credits: i64,
    reference: String,
    template: String,
    result_code: Option<String>,
    user_key_user_id: Option<Uuid>,
    inbound_mail_id: String,
    sending_at: Timestamp,
    outcome_recorded_at: Timestamp,
    operation: String,
    attachment_value: Value,
    sweep_retries: i64,
    fencing_version: i64,
    sending_fencing_version: i64,
    has_send_attempt: bool,
    expectation: Option<Value>,
    has_take_attempt: bool,
    take_expectation: Option<Value>,
    /// 结算退件 Take 与恢复 Take 的原退件入站快照与证据；其他来源为空。
    return_sender: Option<String>,
    return_subject: Option<String>,
    return_evidence: Option<Value>,
    /// 上述两类 Take 冻结凭据的预期完整玩家名；凭据没有预期名称或是其他来源时为空。
    take_player_name: Option<String>,
    /// 单行载荷的类型安全投影；有任何不可解析的值就整行跳过，不阻断游标前进。
    payload_valid: bool,
}

pub(super) async fn unproven_sends(
    pool: &TrackedPool<Postgres>,
    world_id: &str,
    limit: i64,
) -> Result<MoogleMailboxSweepBatch, auction_application::core::ApplicationError> {
    // 所有 Send 来源共享冻结身份；不按 origin 白名单漏掉 watch、alert 或恢复发送。
    // 仅旧结算解析既有装备引用；正文和登录 key 不进入维护投影。
    // 先物化轮转前缀，再解析冻结尝试和旧装备引用，避免为本批未处理的后缀执行关联查询。
    // 轮首游标与候选取自同一快照。即便没有常规候选，补采仍需用该游标回绕（不变量 5）。
    // 寄售处置投递由寄售专用链按原起写事实核对，不进入通用巡检轮转或重发
    // （不变量 4，起写许可只发一次）。
    sqlx::query(
        concat!(
            "WITH sweep AS (
            SELECT saved.last_created_at, saved.last_delivery_id
            FROM (VALUES ($1::text)) AS world(id)
            LEFT JOIN public.mailbox_sweep_cursors saved ON saved.world_id=world.id
         ), candidates AS MATERIALIZED (
            SELECT d.id, d.created_at,
                   CASE WHEN sweep.last_created_at IS NULL
                              OR (d.created_at, d.id) > (sweep.last_created_at, sweep.last_delivery_id)
                        THEN 0 ELSE 1 END AS sweep_order
            FROM public.deliveries d
            CROSS JOIN sweep
            WHERE d.status = 'manual_reconcile'
              AND d.payload_operation IN ('send', 'take')
              AND d.external_reference IS NULL
              AND d.sending_at IS NOT NULL
              AND d.completed_at IS NOT NULL
              AND COALESCE(d.payload_world, 'main') = $1
              AND ",
            crate::database::delivery::scheduler::delivery_generic_origin_guard!("d"),
            "
            ORDER BY sweep_order, d.created_at, d.id
            LIMIT $2
         ), projection AS (
         SELECT d.id AS delivery_id,
                candidates.sweep_order,
                candidates.created_at,
                d.origin_kind,
                d.recipient,
               CASE WHEN pg_input_is_valid(COALESCE(d.payload->>'cod','0'),'bigint')
                    THEN COALESCE((d.payload->>'cod')::bigint, 0) ELSE 0 END AS cod,
               CASE WHEN pg_input_is_valid(COALESCE(d.payload->>'credits','0'),'bigint')
                    THEN COALESCE((d.payload->>'credits')::bigint, 0) ELSE 0 END AS credits,
                COALESCE(d.payload->'variables'->>'reference', '') AS reference,
                COALESCE(d.payload_template, '') AS template,
                d.payload->>'result_code' AS result_code,
               CASE WHEN COALESCE(d.payload->>'user_key_user_id','') = '' THEN NULL
                    WHEN pg_input_is_valid(d.payload->>'user_key_user_id','uuid')
                    THEN (d.payload->>'user_key_user_id')::uuid END AS user_key_user_id,
                COALESCE(d.payload->>'external_mail_id', '') AS inbound_mail_id,
                d.sending_at,
                d.completed_at AS outcome_recorded_at,
                COALESCE(d.payload_operation, '') AS operation,
                CASE WHEN attempt.expectation IS NOT NULL
                    THEN attempt.expectation->'equipment_ids'
                WHEN d.origin_kind='settlement' THEN (
                    SELECT CASE
                        WHEN count(e.id)=jsonb_array_length(
                            CASE WHEN jsonb_typeof(COALESCE(d.payload->'equipment_secret_refs','[]'::jsonb))='array'
                                 THEN COALESCE(d.payload->'equipment_secret_refs','[]'::jsonb)
                                 ELSE '[]'::jsonb END)
                         AND count(DISTINCT e.external_equipment_id) = count(e.id)
                        THEN COALESCE(jsonb_agg(e.external_equipment_id ORDER BY e.external_equipment_id)
                            FILTER (WHERE e.id IS NOT NULL),'[]'::jsonb)
                        ELSE 'null'::jsonb END
                    FROM jsonb_array_elements(
                        CASE WHEN jsonb_typeof(COALESCE(d.payload->'equipment_secret_refs','[]'::jsonb))='array'
                             THEN COALESCE(d.payload->'equipment_secret_refs','[]'::jsonb)
                             ELSE '[]'::jsonb END) AS ref
                    LEFT JOIN public.equipment e ON e.id::text=ref->>'id'
                        AND ref->>'kind'='auction_equipment_key'
                        AND e.world_id=COALESCE(d.payload_world,'main')
                ) ELSE COALESCE(d.payload->'attachment_ids','[]'::jsonb) END AS attachment_value,
               CASE WHEN pg_input_is_valid(COALESCE(d.result_metadata->>'sweep_retries','0'),'bigint')
                    THEN COALESCE((d.result_metadata->>'sweep_retries')::bigint, 0) ELSE 0 END AS sweep_retries,
                d.fencing_version,
                COALESCE(attempt.sending_fencing_version,take_attempt.taking_fencing_version,
                         d.fencing_version) AS sending_fencing_version,
                EXISTS (SELECT 1 FROM public.delivery_send_attempts history
                        WHERE history.delivery_id=d.id) AS has_send_attempt,
                attempt.expectation,
                EXISTS (SELECT 1 FROM public.delivery_take_attempts history
                        WHERE history.delivery_id=d.id) AS has_take_attempt,
                take_attempt.expectation AS take_expectation,
                returned.sender AS return_sender,
                returned.subject AS return_subject,
                returned.evidence AS return_evidence,
                -- 退件在 Bot 收件箱里，领取完成证明要求详情页收件人等于执行 Take 的凭据所属账号的
                -- 预期玩家名；只按冻结 Take 身份里的凭据 ID 找，不按当前活动凭据猜。
                CASE WHEN d.origin_kind IN ('settlement_return_action', 'settlement_recovery_action') THEN (
                    SELECT take_credential.player_name
                    FROM public.credential_keys AS take_credential
                    WHERE take_credential.id::text
                              = take_attempt.expectation->'credential'->>'credential_id'
                      AND take_credential.credential_kind = 'mail_cookie'
                ) END AS take_player_name,
               (
                   pg_input_is_valid(COALESCE(d.payload->>'cod','0'),'bigint')
                   AND pg_input_is_valid(COALESCE(d.payload->>'credits','0'),'bigint')
                   AND (COALESCE(d.payload->>'user_key_user_id','') = ''
                        OR pg_input_is_valid(d.payload->>'user_key_user_id','uuid'))
                   AND pg_input_is_valid(COALESCE(d.result_metadata->>'sweep_retries','0'),'bigint')
                   AND jsonb_typeof(COALESCE(d.payload->'equipment_secret_refs','[]'::jsonb))='array'
                   AND jsonb_typeof(COALESCE(d.payload->'attachment_ids','[]'::jsonb))='array'
               ) AS payload_valid
         FROM candidates
         JOIN public.deliveries d ON d.id = candidates.id
         LEFT JOIN LATERAL public.delivery_current_send_attempt(d.id) attempt ON true
         LEFT JOIN LATERAL public.delivery_current_take_attempt(d.id) take_attempt ON true
         -- 结算退件 Take 按动作的唯一 Take 投递找回原退件：入站快照的发件人与主题、案件当前
         -- 有效证据（核验改绑后为核验事实）。
         LEFT JOIN LATERAL (
             SELECT inbound.sender, inbound.subject, ",
            crate::database::settlement::returns::current_return_evidence_sql!("c", "inbound"),
            " AS evidence
             FROM public.settlement_return_actions AS action
             JOIN public.settlement_return_cases AS c ON c.return_mail_id = action.return_mail_id
             JOIN public.inbound_mail AS inbound ON inbound.id = action.return_mail_id
             WHERE d.origin_kind = 'settlement_return_action' AND action.delivery_id = d.id
             -- 恢复 Take 领取的同样是 Bot 收件箱里的一封系统退件：按动作的来源退件取入站快照与
             -- 入站决定证据（与恢复退件消费同一证据模型）。退件必须正是这条投递要领取的那封
             -- （同世界、同 MID），否则没有可核对的原身份。两类来源互斥，动作的投递唯一。
             UNION ALL
             SELECT inbound.sender, inbound.subject, inbound.decision_metadata AS evidence
             FROM public.settlement_recovery_actions AS action
             JOIN public.inbound_mail AS inbound ON inbound.id = action.source_mail_id
             WHERE d.origin_kind = 'settlement_recovery_action' AND action.delivery_id = d.id
               AND action.kind IN
                   ('reclaim_equipment_take', 'cancel_carrier_take', 'recover_equipment_take')
               AND inbound.world_id = COALESCE(d.payload_world, 'main')
               AND inbound.external_mail_id = d.payload->>'external_mail_id'
         ) AS returned ON true
         )
         SELECT projection.*, sweep.last_created_at, sweep.last_delivery_id
         FROM sweep LEFT JOIN projection ON true
         ORDER BY projection.sweep_order, projection.created_at, projection.delivery_id",
        ),
    )
    .bind(world_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .and_then(|rows| decode_batch(world_id, rows))
    .sql_context("MoogleMail 未证明投递查询失败")
}

fn decode_batch(world_id: &str, rows: Vec<PgRow>) -> Result<MoogleMailboxSweepBatch, sqlx::Error> {
    let position = if let Some(first) = rows.first()
        && let Some(delivery_id) = first.try_get("last_delivery_id")?
    {
        Some(MoogleMailboxSweepPosition {
            created_at: first.try_get("last_created_at")?,
            delivery_id,
        })
    } else {
        None
    };
    let mut candidates = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(delivery_id) = row.try_get("delivery_id")? {
            // 不可重建行仍返回轮转身份，避免固定坏前缀永久隐藏后缀。
            let send = recoverable_send(world_id, UnprovenSendRow::from_row(&row)?);
            candidates.push(MoogleMailboxSweepCandidate { delivery_id, send });
        }
    }
    Ok(MoogleMailboxSweepBatch { candidates, position })
}

fn recoverable_send(world_id: &str, row: UnprovenSendRow) -> Option<MoogleMailboxUnprovenSend> {
    let UnprovenSendRow {
        delivery_id,
        origin_kind,
        recipient,
        cod,
        credits,
        reference,
        template,
        result_code,
        user_key_user_id,
        inbound_mail_id,
        sending_at,
        outcome_recorded_at,
        operation,
        attachment_value,
        sweep_retries,
        fencing_version,
        sending_fencing_version,
        has_send_attempt,
        expectation,
        has_take_attempt,
        take_expectation,
        return_sender,
        return_subject,
        return_evidence,
        take_player_name,
        payload_valid,
    } = row;
    if !payload_valid {
        // 损坏的持久载荷只让本行不可重建；该行仍参与轮转，避免固定坏前缀隐藏后缀。
        return None;
    }
    if recipient.is_empty() || cod < 0 || credits < 0 || outcome_recorded_at < sending_at {
        return None;
    }
    if (has_send_attempt && expectation.is_none())
        || (has_take_attempt && take_expectation.is_none())
    {
        // 当前发送签名损坏或已换尝试，不能把新格式记录降级成旧模板恢复。
        return None;
    }
    let attachment_ids = serde_json::from_value::<Vec<String>>(attachment_value).ok()?;
    let send_expectation = match expectation {
        Some(value) => {
            let frozen: DeliverySendExpectation = serde_json::from_value(value).ok()?;
            if !frozen.validate()
                || frozen.world_id != world_id
                || frozen.recipient != recipient
                || frozen.cod != cod
                || frozen.credits != credits
                || frozen.equipment_ids != attachment_ids
                || operation != "send"
            {
                return None;
            }
            Some(frozen)
        }
        None => None,
    };
    let take_expectation = match take_expectation {
        Some(value) => {
            let frozen: DeliveryTakeExpectation = serde_json::from_value(value).ok()?;
            if !frozen.validate()
                || frozen.world_id != world_id
                || frozen.external_mail_id != inbound_mail_id
                || operation != "take"
            {
                return None;
            }
            Some(frozen)
        }
        None => None,
    };
    let valid_attachment_ids = attachment_ids
        .iter()
        .all(|id| !id.is_empty() && id.len() <= 32 && id.bytes().all(|byte| byte.is_ascii_digit()));
    let usable = send_expectation.is_some()
        || match (origin_kind.as_str(), operation.as_str()) {
            ("settlement", "send") => !reference.is_empty(),
            ("mail_intake", "send") => result_code.is_some() && !inbound_mail_id.is_empty(),
            ("mail_intake", "take") => {
                !inbound_mail_id.is_empty() && !attachment_ids.is_empty() && valid_attachment_ids
            }
            // 结算退件 Take 与恢复 Take 只经原 Take 会话的冻结身份恢复；现金退件可以没有装备附件。
            ("settlement_return_action" | "settlement_recovery_action", "take") => {
                take_expectation.is_some()
                    && !inbound_mail_id.is_empty()
                    && (credits > 0 || !attachment_ids.is_empty())
                    && valid_attachment_ids
            }
            _ => false,
        };
    if !usable {
        return None;
    }
    // 领取完成证明需要核对的原退件身份；缺任何一项都不能证明，候选仍参与轮转但不读取远端。
    let return_take = match (
        origin_kind.as_str(),
        return_sender,
        return_subject,
        return_evidence.as_ref().and_then(settlement_return_original_body),
    ) {
        (
            "settlement_return_action" | "settlement_recovery_action",
            Some(sender),
            Some(subject),
            Some((returned_from, digest)),
        ) => {
            Some(MoogleMailboxReturnTakeIdentity {
                sender,
                subject,
                original_body_digest: digest,
                returned_from,
                cod,
                // 现金在附件列表里占一条，领取后各有一行 `Removed attachment:` 回执。
                attachment_count: usize::from(credits > 0) + attachment_ids.len(),
                expected_recipient: take_player_name,
            })
        }
        _ => None,
    };
    Some(MoogleMailboxUnprovenSend {
        delivery_id,
        origin_kind,
        world_id: world_id.to_owned(),
        recipient,
        cod,
        credits,
        inbound_mail_id,
        result_code,
        user_key_user_id,
        sending_at,
        outcome_recorded_at,
        operation,
        attachment_ids,
        sweep_retries,
        reference,
        template,
        fencing_version,
        sending_fencing_version,
        send_expectation,
        take_expectation,
        return_take,
    })
}

pub(super) async fn record_sweep_attempt<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    world_id: &str,
    delivery_id: Uuid,
    start: Option<MoogleMailboxSweepPosition>,
    sweep_id: Uuid,
    failed_fence: Option<i64>,
    oldest_visible: Option<Timestamp>,
) -> Result<bool, auction_application::core::ApplicationError> {
    // Sweep 身份识别同一轮的串行推进；乐观匹配轮首游标拒绝另一轮的迟到批次。
    // 只有 Sent 覆盖范围内不存在任何后缀候选时，较小排序键才代表本轮合法回绕。
    // `oldest_visible = None` 只用于常规候选推进（failed_fence 为 None）；失败投递传入本轮冻结下界。
    if sweep_id.is_nil()
        || start.is_some_and(|position| {
            position.delivery_id.is_nil() || position.created_at.timestamp_nanos_opt().is_none()
        })
    {
        return Err(storage_error("MoogleMail 维护轮转快照无效"));
    }
    let attempt_id = Uuid::new_v4();
    let result = sqlx::query(concat!(
        r#"INSERT INTO public.mailbox_sweep_cursors
               (world_id, last_created_at, last_delivery_id, last_sweep_id, last_attempt_id)
           SELECT $1, delivery.created_at, delivery.id, $6, $7
           FROM public.deliveries AS delivery
           WHERE delivery.id = $2
             AND COALESCE(delivery.payload_world, 'main') = $1
             AND delivery.external_reference IS NULL
             AND delivery.sending_at IS NOT NULL
             AND delivery.completed_at IS NOT NULL
             AND ($6::uuid IS NULL
                  OR ($4::timestamptz IS NULL AND $5::uuid IS NULL)
                  OR EXISTS (
                      SELECT 1 FROM public.mailbox_sweep_cursors AS saved
                      WHERE saved.world_id = $1
                        AND (saved.last_sweep_id = $6
                             OR (saved.last_created_at, saved.last_delivery_id) = ($4, $5::uuid))
                  ))
             AND (
                 ($3::bigint IS NULL AND delivery.status = 'manual_reconcile'
                     AND delivery.payload_operation IN ('send', 'take'))
                OR ($3::bigint IS NOT NULL AND delivery.status = 'failed'
                    AND delivery.fencing_version = $3
                    AND delivery.origin_kind = 'settlement'
                    AND delivery.payload_operation = 'send'
                    AND ($8::timestamptz IS NULL OR delivery.completed_at >= $8)
                    AND EXISTS (
                        SELECT 1 FROM public.settlement_obligation_fulfillments AS fulfillment
                        WHERE fulfillment.delivery_id = delivery.id
                    ))
             )
           ON CONFLICT (world_id) DO UPDATE
           SET last_created_at = EXCLUDED.last_created_at,
               last_delivery_id = EXCLUDED.last_delivery_id,
               last_sweep_id = COALESCE($6, mailbox_sweep_cursors.last_sweep_id),
               last_attempt_id = COALESCE($7, mailbox_sweep_cursors.last_attempt_id)
           WHERE (
                   ($6::uuid IS NULL AND
                       (EXCLUDED.last_created_at, EXCLUDED.last_delivery_id)
                           > (mailbox_sweep_cursors.last_created_at,
                              mailbox_sweep_cursors.last_delivery_id))
                   OR ($6::uuid IS NOT NULL AND (
                       mailbox_sweep_cursors.last_sweep_id = $6
                       OR ($4::timestamptz IS NOT NULL
                           AND (mailbox_sweep_cursors.last_created_at,
                                mailbox_sweep_cursors.last_delivery_id) = ($4, $5::uuid))
                   ))
               )
             AND (
                   (EXCLUDED.last_created_at, EXCLUDED.last_delivery_id)
                       >= (mailbox_sweep_cursors.last_created_at,
                           mailbox_sweep_cursors.last_delivery_id)
                   OR ($6::uuid IS NOT NULL AND NOT EXISTS (
                       SELECT 1 FROM public.deliveries AS pending
                       WHERE COALESCE(pending.payload_world, 'main') = $1
                         AND pending.external_reference IS NULL
                         AND pending.sending_at IS NOT NULL
                         AND pending.completed_at IS NOT NULL
                         AND "#,
        // 回绕判定与候选查询同口径：寄售处置投递不是巡检候选（不变量 4）。
        crate::database::delivery::scheduler::delivery_generic_origin_guard!("pending"),
        r#"
                         AND (pending.created_at, pending.id) >
                             (mailbox_sweep_cursors.last_created_at,
                              mailbox_sweep_cursors.last_delivery_id)
                         AND (
                             (pending.status = 'manual_reconcile'
                                 AND pending.payload_operation IN ('send', 'take'))
                             OR ($8::timestamptz IS NOT NULL
                                 AND pending.status = 'failed'
                                 AND pending.origin_kind = 'settlement'
                                 AND pending.payload_operation = 'send'
                                 AND pending.completed_at >= $8
                                 AND EXISTS (
                                     SELECT 1
                                     FROM public.settlement_obligation_fulfillments AS fulfillment
                                     WHERE fulfillment.delivery_id = pending.id
                                 ))
                         )
                   ))
               )"#,
    ))
    .bind(world_id)
    .bind(delivery_id)
    .bind(failed_fence)
    .bind(start.map(|position| position.created_at))
    .bind(start.map(|position| position.delivery_id))
    .bind(sweep_id)
    .bind(attempt_id)
    .bind(oldest_visible)
    .execute(executor)
    .await
    .sql_context("MoogleMail 维护轮转提交未确认")?;
    Ok(result.rows_affected() == 1)
}
