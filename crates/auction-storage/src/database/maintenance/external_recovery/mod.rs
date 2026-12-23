//! 恢复后外部核对的本地读取与隔离写入。
//!
//! 读取只返回冻结的发送预期、已知入站邮件标识与论坛游标；没有当前 fence 冻结尝试的
//! pending/claimed Send 投递改用恢复库 payload 重建世界/收件人/资产身份（最新起写已作废的寄售轮
//! 投递例外，仍取该已作废尝试的冻结预期）。两种情况都不展开正文、Cookie 或凭据。
//! 隔离在单事务内重新锁定投递、核对 fence 与当前发送身份，然后把 pending/claimed 改为
//! `manual_reconcile` 并追加隔离事实与审计；无法唯一归属 Sent 的未决投递只做本地阻塞。寄售轮投递被
//! 隔离或阻塞时，提交前经订单阶段入口同事务追加订单阶段事件（不是资金/结算事实）。
//! 绝不重发、领取或改写资金/结算事实。

use std::collections::BTreeSet;

use auction_application::core::ApplicationError;
use auction_application::delivery::DeliverySendExpectation;
use auction_application::recovery::{
    ExternalRecoveryDeliveryExpectation, ExternalRecoveryForumThread,
    ExternalRecoveryQuarantineMatch, ExternalRecoveryQuarantineOutcome,
    ExternalRecoverySendEvidence, ExternalRecoveryStore, ExternalRecoveryUnresolvedBlock,
    MAX_EXTERNAL_RECOVERY_DELIVERIES,
};
use auction_domain::World;
use auction_time::Timestamp;
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::{TrackedPool, storage_error};

mod quarantine;

use quarantine::{block_unresolved_one, quarantine_one, record_consignment_order_stages};

/// 恢复核对隔离的审计动作；只表示本地状态收口，不证明发送、领取或收款。
pub const EXTERNAL_RECOVERY_QUARANTINE_ACTION: &str = "delivery.external_recovery_quarantine";
/// 未决投递阻塞的审计动作；没有唯一外部证据，只是本地人工对账标记。
pub const EXTERNAL_RECOVERY_BLOCK_ACTION: &str = "delivery.external_recovery_block";
/// 冻结发送身份与 Sent 精确匹配后的失败码；Admin 投递守卫拒绝对这类行重试或判失败，保持人工核对状态。
pub const EXTERNAL_RECOVERY_QUARANTINE_FAILURE_CODE: &str = "external_recovery_sent_match";
/// 只用恢复库 payload 身份匹配到唯一 Sent 详情时的失败码；不声称标题或正文证明。
pub const EXTERNAL_RECOVERY_PAYLOAD_QUARANTINE_FAILURE_CODE: &str =
    "external_recovery_payload_match";
/// 无法唯一归属 Sent 时显式阻塞的失败码。
pub const EXTERNAL_RECOVERY_UNRESOLVED_FAILURE_CODE: &str = "external_recovery_unresolved_send";

/// 两个写入入口共同的扫描标识与操作者校验。
fn validate_scan_actor(scan_id: Uuid, actor_id: &str) -> Result<(), ApplicationError> {
    if scan_id.is_nil() {
        return Err(storage_error("恢复扫描标识不能为空"));
    }
    if actor_id.is_empty()
        || actor_id.len() > 128
        || actor_id != actor_id.trim()
        || actor_id.chars().any(char::is_control)
    {
        return Err(storage_error("恢复核对操作者标识无效"));
    }
    Ok(())
}

impl ExternalRecoveryStore for DatabaseStore {
    fn pending_claimed_send_expectations(
        &self,
    ) -> auction_application::core::ApplicationFuture<'_, Vec<ExternalRecoveryDeliveryExpectation>>
    {
        Box::pin(async move {
            let store = self;
            read_expectations(store.pool()).await
        })
    }

    fn known_inbound_mail_ids(
        &self,
        candidates: Vec<(String, String)>,
    ) -> auction_application::core::ApplicationFuture<'_, Vec<(String, String)>> {
        Box::pin(async move {
            if candidates.len() > MAX_EXTERNAL_RECOVERY_DELIVERIES * 4 {
                return Err(storage_error("已知入站邮件核对候选过多"));
            }
            let mut worlds = Vec::with_capacity(candidates.len());
            let mut mail_ids = Vec::with_capacity(candidates.len());
            for (world, mail_id) in &candidates {
                if !World::is_code(world.as_str())
                    || !auction_domain::valid_positive_decimal(mail_id, 64)
                {
                    return Err(storage_error("已知入站邮件核对候选无效"));
                }
                worlds.push(world.clone());
                mail_ids.push(mail_id.clone());
            }
            let store = self;
            let rows = sqlx::query(
                "WITH wanted(world_id, external_mail_id) AS (
                     SELECT * FROM unnest($1::text[], $2::text[])
                 )
                 SELECT DISTINCT wanted.world_id, wanted.external_mail_id
                 FROM wanted
                 WHERE EXISTS (
                         SELECT 1 FROM public.inbound_mail AS mail
                         WHERE mail.world_id = wanted.world_id
                           AND mail.external_mail_id = wanted.external_mail_id)
                    OR EXISTS (
                         SELECT 1 FROM public.mail_poll_pending_reads AS pending
                         WHERE pending.world_id = wanted.world_id
                           AND pending.external_mail_id = wanted.external_mail_id)
                    OR EXISTS (
                         SELECT 1
                         FROM public.auction_submissions AS submission
                         JOIN public.auctions AS auction ON auction.id = submission.auction_id
                         WHERE auction.world_id = wanted.world_id
                           AND submission.external_mail_id = wanted.external_mail_id)",
            )
            .bind(&worlds)
            .bind(&mail_ids)
            .fetch_all(store.pool())
            .await
            .sql_context("读取已知入站邮件失败")?;
            let mut known = Vec::with_capacity(rows.len());
            for row in rows {
                let world: String = row.field("world_id", "读取已知入站邮件世界失败")?;
                let mail_id: String = row.field("external_mail_id", "读取已知入站邮件标识失败")?;
                known.push((world, mail_id));
            }
            Ok(known)
        })
    }

    fn published_forum_threads(
        &self,
        limit: u16,
    ) -> auction_application::core::ApplicationFuture<'_, Vec<ExternalRecoveryForumThread>> {
        Box::pin(async move {
            if limit == 0
                || limit > auction_application::recovery::MAX_EXTERNAL_RECOVERY_FORUM_THREADS
            {
                return Err(storage_error("论坛恢复核对主题上限无效"));
            }
            let store = self;
            let rows = sqlx::query(
                "SELECT sync.auction_id, auction.world_id, sync.thread_id,
                        sync.processed_through_post_number
                 FROM public.auction_forum_sync AS sync
                 JOIN public.auctions AS auction ON auction.id = sync.auction_id
                 WHERE sync.status = 'published'
                   AND sync.thread_id IS NOT NULL
                 ORDER BY sync.updated_at DESC, sync.auction_id
                 LIMIT $1",
            )
            .bind(i64::from(limit))
            .fetch_all(store.pool())
            .await
            .sql_context("读取已发布论坛主题失败")?;
            let mut threads = Vec::with_capacity(rows.len());
            for row in rows {
                let thread =
                    ExternalRecoveryForumThread {
                        auction_id: row.field("auction_id", "读取论坛主题拍卖标识失败")?,
                        world_id: row.field("world_id", "读取论坛主题世界失败")?,
                        thread_id: row.field("thread_id", "读取论坛主题标识失败")?,
                        after_post_number: u32::try_from(row.field::<i32>(
                            "processed_through_post_number",
                            "读取论坛已处理楼层失败",
                        )?)
                        .map_err(|_: std::num::TryFromIntError| {
                            storage_error("论坛已处理楼层超出范围")
                        })?,
                    };
                if !thread.validate() {
                    return Err(storage_error("已发布论坛主题投影无效"));
                }
                threads.push(thread);
            }
            Ok(threads)
        })
    }

    fn quarantine_external_sent_matches(
        &self,
        scan_id: Uuid,
        actor_id: String,
        matches: Vec<ExternalRecoveryQuarantineMatch>,
    ) -> auction_application::core::ApplicationFuture<'_, Vec<ExternalRecoveryQuarantineOutcome>>
    {
        Box::pin(async move {
            validate_scan_actor(scan_id, &actor_id)?;
            if matches.len() > MAX_EXTERNAL_RECOVERY_DELIVERIES {
                return Err(storage_error("恢复核对隔离批次过大"));
            }
            if matches.iter().any(|m| !m.validate()) {
                return Err(storage_error("恢复核对隔离匹配无效"));
            }
            let mut seen = BTreeSet::new();
            if matches.iter().any(|m| !seen.insert((m.delivery_id, m.fencing_version))) {
                return Err(storage_error("恢复核对隔离匹配重复"));
            }
            let store = self;
            let now = Timestamp::now();
            let mut transaction = store
                .pool()
                .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                .await
                .sql_context("开启恢复隔离事务失败")?;
            let mut outcomes = Vec::with_capacity(matches.len());
            let mut consignment_contracts = BTreeSet::new();
            for candidate in matches {
                let outcome = quarantine_one(
                    &mut transaction,
                    scan_id,
                    &actor_id,
                    &candidate,
                    now,
                    &mut consignment_contracts,
                )
                .await?;
                outcomes.push(outcome);
            }
            record_consignment_order_stages(&mut transaction, consignment_contracts).await?;
            transaction.commit().await.sql_context("提交恢复隔离事务失败")?;
            Ok(outcomes)
        })
    }

    fn block_unresolved_send_deliveries(
        &self,
        scan_id: Uuid,
        actor_id: String,
        blocks: Vec<ExternalRecoveryUnresolvedBlock>,
    ) -> auction_application::core::ApplicationFuture<'_, Vec<ExternalRecoveryQuarantineOutcome>>
    {
        Box::pin(async move {
            validate_scan_actor(scan_id, &actor_id)?;
            if blocks.len() > MAX_EXTERNAL_RECOVERY_DELIVERIES {
                return Err(storage_error("恢复核对阻塞批次过大"));
            }
            if blocks.iter().any(|block| !block.validate()) {
                return Err(storage_error("恢复核对未决阻塞无效"));
            }
            let mut seen = BTreeSet::new();
            if blocks.iter().any(|block| !seen.insert((block.delivery_id, block.fencing_version))) {
                return Err(storage_error("恢复核对未决阻塞重复"));
            }
            let store = self;
            let now = Timestamp::now();
            let mut transaction = store
                .pool()
                .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                .await
                .sql_context("开启恢复阻塞事务失败")?;
            let mut outcomes = Vec::with_capacity(blocks.len());
            let mut consignment_contracts = BTreeSet::new();
            for block in blocks {
                let outcome = block_unresolved_one(
                    &mut transaction,
                    scan_id,
                    &actor_id,
                    &block,
                    now,
                    &mut consignment_contracts,
                )
                .await?;
                outcomes.push(outcome);
            }
            record_consignment_order_stages(&mut transaction, consignment_contracts).await?;
            transaction.commit().await.sql_context("提交恢复阻塞事务失败")?;
            Ok(outcomes)
        })
    }
}

async fn read_expectations(
    pool: &TrackedPool<Postgres>,
) -> Result<Vec<ExternalRecoveryDeliveryExpectation>, ApplicationError> {
    let sql = expectation_sql("ORDER BY delivery.created_at, delivery.id LIMIT $1");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(i64::try_from(MAX_EXTERNAL_RECOVERY_DELIVERIES + 1).unwrap_or(i64::MAX))
        .fetch_all(pool)
        .await
        .sql_context("读取待核对投递发送身份失败")?;
    if rows.len() > MAX_EXTERNAL_RECOVERY_DELIVERIES {
        return Err(storage_error("待核对投递超过单次恢复上限；存在未读取候选"));
    }
    rows.iter().map(expectation_from_row).collect()
}

/// 单条投递的恢复身份；调用方必须已在同一事务内锁定该投递。
pub(super) async fn load_expectation(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    delivery_id: Uuid,
) -> Result<Option<ExternalRecoveryDeliveryExpectation>, ApplicationError> {
    let sql = expectation_sql("AND delivery.id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(delivery_id)
        .fetch_optional(&mut **transaction)
        .await
        .sql_context("读取投递恢复发送身份失败")?;
    row.as_ref().map(expectation_from_row).transpose()
}

/// pending/claimed Send 投递的恢复身份查询；批量读取与单条复核共用同一语句。
///
/// 当前 fence 存在冻结发送尝试时优先冻结身份；恢复库没有这次 `sending` 写入时（备份点仍是
/// pending/claimed，旧 Worker 在快照之后才进入 sending），用恢复库自己的 payload 重建世界、
/// 收件人、金额与装备身份。payload 重建身份没有渲染标题与正文摘要，不是精确证明。
///
/// 已作废的寄售尝试（不变量 4、6）：寄售派发作废把轮投递退回 `pending` 并清空 `sending_at`，
/// `delivery_current_send_attempt` 因此没有结果；但该投递的冻结身份是已知的，旧 Worker 在快照之后
/// 重发的正是同一封信。此时取最新一次起写（已有作废行、其后没有更新的寄售尝试）的冻结预期，命令、
/// 摘要、世界与收件人的一致条件与该函数相同，证据等级保持冻结身份：已领取的匹配邮件仍走隔离而不是
/// 未决阻塞，Admin 对账重试继续被拒。只限寄售轮投递的已作废尝试；Admin 重排后清空 `sending_at` 的
/// 通用投递不在此列，旧尝试不得关联到新的发送窗口（迁移 `000061` 的约定）。
///
/// 装备身份按载荷形状取：寄售轮读冻结的 `equipment_ids`，拍卖结算经 `equipment_secret_refs`
/// 解析，其余来源读 `attachment_ids`；无法完整重建时是 JSON null（未知），不是空数组。
fn expectation_sql(tail: &str) -> String {
    format!(
        r#"SELECT delivery.id,
                  delivery.fencing_version,
                  delivery.recipient,
                  COALESCE(delivery.payload_world, 'main') AS world_id,
                  COALESCE(attempt.expectation, voided.expectation) AS frozen_expectation,
                  CASE
                      WHEN (delivery.payload ->> 'credits') ~ '^-?[0-9]{{1,19}}$'
                      THEN CASE
                          WHEN (delivery.payload ->> 'credits')::numeric BETWEEN -9223372036854775808 AND 9223372036854775807
                          THEN (delivery.payload ->> 'credits')::bigint ELSE NULL END
                      ELSE NULL END AS payload_credits,
                  CASE
                      WHEN (delivery.payload ->> 'cod') ~ '^-?[0-9]{{1,19}}$'
                      THEN CASE
                          WHEN (delivery.payload ->> 'cod')::numeric BETWEEN -9223372036854775808 AND 9223372036854775807
                          THEN (delivery.payload ->> 'cod')::bigint ELSE NULL END
                      ELSE NULL END AS payload_cod,
                  CASE
                      -- 寄售轮投递同样以 settlement 来源入队，但载荷直接冻结外部装备 ID
                      -- （equipment_ids，文本数组），没有 equipment_secret_refs。必须先认这个键：
                      -- 否则缺 refs 时 0 = 0 成立，已寄出的寄售装备邮件会被当成“明确无装备”而判
                      -- 资产不符并放行重发（不变量 4、6）。排序用字节序，与 Sent 详情解析端一致；
                      -- 形状异常输出 null（未知，跳过装备比较），不得当作空数组。
                      WHEN delivery.origin_kind = 'settlement' AND delivery.payload ? 'equipment_ids' THEN
                          CASE WHEN jsonb_typeof(delivery.payload -> 'equipment_ids') = 'array' THEN (
                              SELECT CASE
                                  WHEN bool_and(jsonb_typeof(item.value) = 'string') IS NOT FALSE
                                  THEN COALESCE(
                                      jsonb_agg(item.value
                                                ORDER BY (item.value #>> '{{}}') COLLATE "C"),
                                      '[]'::jsonb)
                                  ELSE 'null'::jsonb END
                              FROM jsonb_array_elements(delivery.payload -> 'equipment_ids')
                                       AS item(value))
                          ELSE 'null'::jsonb END
                      WHEN delivery.origin_kind = 'settlement' THEN (
                          SELECT CASE
                              WHEN count(equipment.id) = jsonb_array_length(
                                       COALESCE(delivery.payload -> 'equipment_secret_refs',
                                                '[]'::jsonb))
                              THEN COALESCE(
                                  jsonb_agg(equipment.external_equipment_id
                                            ORDER BY equipment.external_equipment_id)
                                  FILTER (WHERE equipment.id IS NOT NULL), '[]'::jsonb)
                              ELSE 'null'::jsonb END
                          FROM jsonb_array_elements(
                                   COALESCE(delivery.payload -> 'equipment_secret_refs',
                                            '[]'::jsonb)) AS reference
                          LEFT JOIN public.equipment AS equipment
                              ON equipment.id::text = reference ->> 'id'
                             AND reference ->> 'kind' = 'auction_equipment_key'
                             AND equipment.world_id = COALESCE(delivery.payload_world, 'main')
                      )
                      ELSE COALESCE(delivery.payload -> 'attachment_ids', '[]'::jsonb)
                  END AS payload_equipment_ids
           FROM public.deliveries AS delivery
           LEFT JOIN LATERAL public.delivery_current_send_attempt(delivery.id) AS attempt ON true
           LEFT JOIN LATERAL (
               SELECT frozen.expectation
               FROM public.delivery_send_attempts AS frozen
               WHERE frozen.delivery_id = delivery.id
                 AND attempt.sending_fencing_version IS NULL
                 AND delivery.sending_at IS NULL
                 AND frozen.command_id = delivery.command_id
                 AND frozen.request_digest = delivery.request_digest
                 AND frozen.world_id = COALESCE(delivery.payload ->> 'world', 'main')
                 AND frozen.expectation ->> 'recipient' = delivery.recipient
                 AND frozen.fencing_version <= delivery.fencing_version
                 AND EXISTS (
                     SELECT 1 FROM public.consignment_dispatch_rounds AS round
                     WHERE round.delivery_id = delivery.id)
                 AND EXISTS (
                     SELECT 1 FROM public.consignment_dispatch_voids AS void
                     WHERE void.delivery_id = frozen.delivery_id
                       AND void.fence = frozen.fencing_version)
                 AND NOT EXISTS (
                     SELECT 1 FROM public.consignment_dispatch_attempts AS newer
                     WHERE newer.delivery_id = frozen.delivery_id
                       AND newer.fence > frozen.fencing_version)
           ) AS voided ON true
           WHERE delivery.status IN ('pending', 'claimed')
             AND delivery.payload_operation = 'send'
           {tail}"#
    )
}

/// 单行恢复身份；payload 无法完整重建资产时降级为“资产未知”，不拒绝整次核对。
fn expectation_from_row(
    row: &sqlx::postgres::PgRow,
) -> Result<ExternalRecoveryDeliveryExpectation, ApplicationError> {
    let delivery_id: Uuid = row.field("id", "读取投递标识失败")?;
    let fencing_version: i64 = row.field("fencing_version", "读取投递 fence 失败")?;
    let recipient: String = row.field("recipient", "读取投递收件人失败")?;
    let world_id: String = row.field("world_id", "读取投递世界失败")?;
    let frozen: Option<serde_json::Value> =
        row.field("frozen_expectation", "读取投递发送预期失败")?;
    let (evidence, subject, credits, cod, equipment_ids) = match frozen {
        Some(value) => {
            let expectation: DeliverySendExpectation = serde_json::from_value(value)
                .map_err(|_: serde_json::Error| storage_error("投递发送预期格式无效"))?;
            if !expectation.validate() {
                return Err(storage_error("投递发送预期违反发送不变量"));
            }
            if !recipient.eq_ignore_ascii_case(&expectation.recipient)
                || expectation.world_id != world_id
            {
                return Err(storage_error("投递收件人或世界与冻结发送预期不一致"));
            }
            (
                ExternalRecoverySendEvidence::Frozen,
                Some(expectation.subject),
                expectation.credits,
                expectation.cod,
                Some(expectation.equipment_ids),
            )
        }
        None => {
            let payload_credits: Option<i64> =
                row.field("payload_credits", "读取投递恢复金额失败")?;
            let payload_cod: Option<i64> = row.field("payload_cod", "读取投递恢复 COD 失败")?;
            let (Some(payload_credits), Some(payload_cod)) = (payload_credits, payload_cod) else {
                return Err(storage_error("投递恢复金额缺失或非法"));
            };
            let payload_equipment: serde_json::Value =
                row.field("payload_equipment_ids", "读取投递恢复装备身份失败")?;
            (
                ExternalRecoverySendEvidence::RestoredPayload,
                None,
                payload_credits,
                payload_cod,
                serde_json::from_value::<Vec<String>>(payload_equipment).ok(),
            )
        }
    };
    let expectation = ExternalRecoveryDeliveryExpectation {
        delivery_id,
        fencing_version,
        evidence,
        world_id,
        recipient,
        subject,
        credits,
        cod,
        equipment_ids,
    };
    if expectation.validate() {
        return Ok(expectation);
    }
    // 装备引用无法完整解析时只失去资产区分能力：仍然阻塞，而不是继续可领取。
    if expectation.evidence == ExternalRecoverySendEvidence::RestoredPayload
        && expectation.equipment_ids.is_some()
    {
        let degraded = ExternalRecoveryDeliveryExpectation { equipment_ids: None, ..expectation };
        if degraded.validate() {
            return Ok(degraded);
        }
    }
    Err(storage_error("投递恢复发送身份违反发送不变量"))
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        ExternalRecoveryDeliveryExpectation, ExternalRecoverySendEvidence, expectation_sql,
    };

    /// 恢复库没有冻结尝试是常态（claim 之后、sending 之前都在当前 fence 没有 attempt）。
    /// 这种投递必须仍然产出候选，不能把整次核对打回失败。
    #[test]
    fn restored_payload_expectation_is_accepted_without_attempt() {
        let expectation = ExternalRecoveryDeliveryExpectation {
            delivery_id: Uuid::from_u128(1),
            fencing_version: 3,
            evidence: ExternalRecoverySendEvidence::RestoredPayload,
            world_id: "main".to_owned(),
            recipient: "Sample﹒Fixture".to_owned(),
            subject: None,
            credits: 300_000,
            cod: 0,
            equipment_ids: Some(vec!["317632875".to_owned()]),
        };
        assert!(expectation.validate());
    }

    #[test]
    fn expectation_sql_does_not_require_a_sending_attempt() {
        let sql = expectation_sql("ORDER BY delivery.created_at, delivery.id LIMIT $1");
        assert!(sql.contains("delivery.status IN ('pending', 'claimed')"));
        assert!(sql.contains("delivery.payload_operation = 'send'"));
        // 备份点之后才进入 sending 的投递在恢复库没有 attempt 行；内连接会整体漏检。
        assert!(!sql.contains("JOIN public.delivery_send_attempts"));
        assert!(sql.contains("payload_equipment_ids"));
    }

    /// 已作废寄售尝试的冻结预期只在没有当前尝试、行上没有发送时间时兜底，且必须有轮行与作废行。
    #[test]
    fn expectation_sql_falls_back_to_voided_consignment_attempt_only() {
        let sql = expectation_sql("AND delivery.id = $1");
        assert!(sql.contains("COALESCE(attempt.expectation, voided.expectation)"));
        for guard in [
            "attempt.sending_fencing_version IS NULL",
            "delivery.sending_at IS NULL",
            "public.consignment_dispatch_rounds AS round",
            "public.consignment_dispatch_voids AS void",
            "newer.fence > frozen.fencing_version",
        ] {
            assert!(sql.contains(guard), "{guard}");
        }
    }

    /// 寄售轮载荷的装备键是 `equipment_ids`；这一支必须排在按 `equipment_secret_refs` 重建的
    /// 分支之前，否则缺 refs 的寄售轮会被重建为“明确无装备”。
    #[test]
    fn expectation_sql_reads_consignment_round_equipment_before_secret_refs() {
        let sql = expectation_sql("AND delivery.id = $1");
        let consignment =
            sql.find("delivery.payload ? 'equipment_ids'").expect("寄售轮装备分支存在");
        let auction =
            sql.find("delivery.payload -> 'equipment_secret_refs'").expect("拍卖结算装备分支存在");
        assert!(consignment < auction, "寄售轮分支必须先于 refs 分支");
        // format! 转义后的路径字面量必须是空路径，排序固定为字节序。
        assert!(sql.contains(r#"(item.value #>> '{}') COLLATE "C""#));
    }
}
