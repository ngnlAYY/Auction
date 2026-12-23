//! 寄售派发 executor 的义务领取：只领寄售（`contract_id IS NOT NULL`）且最新轮尚待起写的义务，
//! 返回履约 claim、轮键与轮上冻结的身份。
//!
//! 保护不变量 2、4、5、6：
//! - 与通用拍卖领取同机制、同锁序（先义务后履约行，`FOR UPDATE SKIP LOCKED`，锁后同一谓词复核，
//!   条件更新写 claim 与 fence，短事务先提交释放）；通用领取以 `contract_id IS NULL` 排除寄售行，
//!   本领取以 `contract_id IS NOT NULL` 排除拍卖行，两条路径互不越界。
//! - 只领“有事可做”的义务：最新轮的投递仍在 `prepared` / `pending`，或 `claimed` 但租约已过；
//!   履约行要么仍是初始 `pending` 且不指向投递，要么已指向这一轮的投递（衔接只会推进，绝不改指）。
//!   已起写、已终结或结果未知的投递不会再被领取，executor 不会对它们空转。
//! - 先到先服务加持久退避：候选与领取都按义务创建顺序；起写提交前失败的义务由持有者凭 token 与 fence
//!   释放 claim 并写 `next_attempt_at`（见 `defer_dispatch_obligation`），失败项让出有界候选窗口，
//!   持续失败的现金腿不会饿死后面的装备交割。退避只延后同一封信的下一次领取，不产生任何外写。
//! - 轮上冻结身份与投递载荷的身份摘要不一致说明来源被改坏：转人工对账、不派发、不自动重试；转人工即
//!   订单阶段变为未知，经统一入口同事务追加订单阶段事件并刷新权利（不变量 3）。
//! - 只锁义务与履约行；合同、轮与投递只读。转人工的腿所属合同先收集、去重，循环结束、提交之前才按
//!   `contract_id` 升序每合同调用一次订单阶段入口：入口的锁都在这些业务行锁之后取，与恢复核对的取锁次序一致。

use std::collections::BTreeSet;

use auction_application::consignment::{ConsignmentError, DispatchWorkClaim};
use auction_domain::SettlementObligationId;
use auction_time::Timestamp;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::eligibility::{cod_original_open_sql, generation_open_sql, sale_open_sql};
use super::first_dispatch::{payload_equipment_ids, payload_matches};
use super::round::load_by_delivery;
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::reads::orders::record_order_stage_change_in_tx;
use crate::database::mail::originals::work_claim::claim_lease_micros;
use crate::database::settlement::fulfillment::manual_reconcile_in_transaction;

/// 一次最多锁定的候选数；只领取其中第一个可领的，其余在提交时释放留给下一次。
const CANDIDATES: i64 = 16;

/// 可领取的寄售派发义务谓词（要求外层物化 `sql_clock`）；别名 `o` 义务、`f` 履约行、`prerequisite`
/// 前置履约行、`d` 最新轮的投递。
macro_rules! dispatchable {
    () => {
        concat!(
            "o.contract_id IS NOT NULL
    AND o.business_state = 'ready'
    AND f.execution_state IN ('pending', 'prepared', 'enqueued')
    AND ((f.claim_token IS NULL AND (f.next_attempt_at IS NULL OR f.next_attempt_at <= (SELECT at FROM sql_clock)))
         OR f.claim_expires_at <= (SELECT at FROM sql_clock))
    AND (o.prerequisite_obligation_id IS NULL OR prerequisite.execution_state = 'satisfied')
    AND (d.status IN ('prepared', 'pending')
         OR (d.status = 'claimed' AND d.lease_expires_at <= (SELECT at FROM sql_clock)))
    AND ((f.delivery_id IS NULL AND f.execution_state = 'pending') OR f.delivery_id = d.id)
    AND (
        o.obligation_kind = 'buyer_refund'
        OR NOT EXISTS (
            SELECT 1 FROM public.consignment_funded_sales AS funded
            WHERE funded.contract_id = o.contract_id
              AND funded.disposition = 'refund_converted')
    )
    AND NOT EXISTS (
        SELECT 1 FROM public.consignment_sale_closures AS closure
        WHERE closure.contract_id = o.contract_id
          AND closure.closure_kind = 'cancelled_unpaid')
    AND (
        o.obligation_kind IN ('buyer_refund', 'seller_payout')
        OR EXISTS (
            SELECT 1
            FROM public.consignment_contracts AS contract
            JOIN public.consignment_custody_positions AS position
              ON position.id = contract.position_id
            WHERE contract.contract_id = o.contract_id
              AND position.current_generation = contract.generation
              AND position.state NOT IN ('lost', 'season_ended')
              AND ",
            generation_open_sql!(),
            "
              AND (
                  (o.obligation_kind = 'withdrawn_return' AND contract.kind = 'withdrawal')
                  OR (
                      o.obligation_kind IN (
                          'winner_equipment_cod',
                          'winner_equipment_handoff',
                          'winner_payment_carrier_cod'
                      )
                      AND contract.kind = 'sale'
                      AND ",
            sale_open_sql!(),
            "
                      AND (o.obligation_kind <> 'winner_equipment_cod' OR (",
            cod_original_open_sql!(),
            "))
                  )
              )
        )
    )"
        )
    };
}

/// 失败退避秒数的 SQL 片段：按写入前的 `retry_count` 取 15、30、60、120、240、480 秒，之后封顶 900 秒。
/// 起写前失败的释放与作废后的释放共用，别名取被更新的履约行自身。
macro_rules! defer_backoff_seconds_sql {
    () => {
        "LEAST(15 * power(2, LEAST(retry_count, 6)), 900)"
    };
}
pub(super) use defer_backoff_seconds_sql;

/// 义务、履约行、前置与最新轮投递的连接；最新轮取该义务轮号最大的一轮。
macro_rules! dispatch_sources {
    () => {
        "public.settlement_obligations AS o
     JOIN public.settlement_obligation_fulfillments AS f ON f.obligation_id = o.id
     LEFT JOIN public.settlement_obligation_fulfillments AS prerequisite
         ON prerequisite.obligation_id = o.prerequisite_obligation_id
     JOIN LATERAL (
         SELECT latest.delivery_id FROM public.consignment_dispatch_rounds AS latest
         WHERE latest.contract_id = o.contract_id AND latest.obligation_id = o.id
         ORDER BY latest.round DESC LIMIT 1
     ) AS round_row ON true
     JOIN public.deliveries AS d ON d.id = round_row.delivery_id"
    };
}

/// 领取第一步的语句：候选 CTE 用 `dispatchable!` 过滤后按创建顺序截取 `$1` 条，再按 UUID 锁义务行。
/// 提为常量供领取与单测共用：先到先服务与“退避项不占候选窗口”都由候选 CTE 的谓词、排序与截断决定。
const LOCK_CANDIDATES_SQL: &str = concat!(
    "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at),
                  candidates AS MATERIALIZED (
                 SELECT o.id FROM ",
    dispatch_sources!(),
    "
                 WHERE ",
    dispatchable!(),
    "
                 ORDER BY o.created_at, o.id
                 LIMIT $1
             )
             SELECT o.id FROM public.settlement_obligations AS o
             JOIN candidates ON candidates.id = o.id
             WHERE o.business_state = 'ready' AND o.contract_id IS NOT NULL
             ORDER BY o.id FOR UPDATE OF o SKIP LOCKED"
);

impl DatabaseStore {
    /// 领取一项待派发的寄售义务（见模块说明）；没有时返回 `None`。
    pub(super) async fn claim_dispatch_obligation(
        &self,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> Result<Option<DispatchWorkClaim>, WriteError> {
        let lease_micros = claim_lease_micros("consignment-dispatch", now, lease_until)?;
        let mut transaction = self.pool().begin().await?;
        // 先按创建顺序截取有界候选，再按 UUID 锁义务；被他人锁住的候选直接跳过。
        // 统一使用单次物化 `clock_timestamp()`，与 `lease.rs`/`attempt.rs` 租约判据同源（[ST-P1-13]）。
        let obligation_ids = sqlx::query_scalar::<_, Uuid>(LOCK_CANDIDATES_SQL)
            .bind(CANDIDATES)
            .fetch_all(&mut *transaction)
            .await?;

        // 再锁履约行（先义务后履约，与拍卖领取同锁序）；锁后用同一谓词复核。按创建顺序迭代：义务行已在
        // 上一步按 UUID 锁定，这里的排序只决定先领哪一个，锁序不变。
        let rows = sqlx::query(concat!(
            "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
             SELECT f.obligation_id, f.execution_state, f.claim_fencing, f.state_version,
                    d.id AS delivery_id, d.payload
             FROM ",
            dispatch_sources!(),
            "
             WHERE o.id = ANY($1) AND ",
            dispatchable!(),
            "
             ORDER BY o.created_at, f.obligation_id
             FOR UPDATE OF f SKIP LOCKED"
        ))
        .bind(&obligation_ids)
        .fetch_all(&mut *transaction)
        .await?;

        let mut claimed = None;
        // 来源不一致转人工的腿所属合同；集合自带 `contract_id` 升序并去重。
        let mut reconciled_contracts = BTreeSet::new();
        for row in rows {
            let obligation_id: Uuid = row.try_get("obligation_id")?;
            let execution_state: String = row.try_get("execution_state")?;
            let old_fencing: i64 = row.try_get("claim_fencing")?;
            let state_version: i64 = row.try_get("state_version")?;
            let delivery_id: Uuid = row.try_get("delivery_id")?;
            let payload: Value = row.try_get("payload")?;
            let (Some(claim_fencing), Some(next_state_version)) = (
                old_fencing.checked_add(1),
                state_version.checked_add(1).and_then(|value| u64::try_from(value).ok()),
            ) else {
                return Err(WriteError::invariant("consignment_fulfillment_counters"));
            };
            let claim_token = Uuid::new_v4();
            // 条件更新：只接管空闲或已过期的 claim；并发领取者在行锁后看到新 claim 即放弃。
            let updated = sqlx::query(
                "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
                 UPDATE public.settlement_obligation_fulfillments
                 SET claim_token = $2, claimed_at = (SELECT at FROM sql_clock),
                     claim_expires_at = (SELECT at FROM sql_clock) + ($3 * interval '1 microsecond'),
                     claim_fencing = $4, state_version = state_version + 1, next_attempt_at = NULL,
                     updated_at = (SELECT at FROM sql_clock)
                 WHERE obligation_id = $1
                   AND execution_state IN ('pending', 'prepared', 'enqueued')
                   AND ((claim_token IS NULL AND (next_attempt_at IS NULL OR next_attempt_at <= (SELECT at FROM sql_clock)))
                        OR claim_expires_at <= (SELECT at FROM sql_clock))",
            )
            .bind(obligation_id)
            .bind(claim_token)
            .bind(lease_micros)
            .bind(claim_fencing)
            .execute(&mut *transaction)
            .await?;
            if updated.rows_affected() != 1 {
                continue;
            }
            let round = load_by_delivery(&mut transaction, delivery_id)
                .await?
                .ok_or_else(|| WriteError::invariant("consignment_dispatch_round_missing"))?;
            let frozen = payload_equipment_ids(&payload)
                .map(|equipment_ids| round.frozen(equipment_ids))
                .transpose()?
                .filter(|frozen| payload_matches(&payload, frozen));
            let Some(frozen) = frozen else {
                // 不变量 6：轮与投递载荷不是同一封，不能派发；转人工对账、不自动重试。
                manual_reconcile_in_transaction(
                    &mut transaction,
                    SettlementObligationId::from_uuid(obligation_id),
                    &execution_state,
                    next_state_version,
                    claim_token,
                    claim_fencing,
                    "consignment_dispatch_identity_mismatch",
                )
                .await
                .map_err(|error| {
                    tracing::warn!(%error, "寄售派发来源不一致转人工失败");
                    WriteError::from(ConsignmentError::Unavailable)
                })?;
                reconciled_contracts.insert(round.key.contract_id);
                continue;
            };
            claimed = Some(DispatchWorkClaim {
                obligation_id,
                claim_token,
                claim_fencing,
                key: round.key,
                frozen,
            });
            break;
        }
        // 不变量 3：转人工使该腿阶段变为未知，事件与权利刷新与转人工同事务；锁序见模块说明。
        for contract_id in reconciled_contracts {
            let now = database_now(&mut transaction).await?;
            record_order_stage_change_in_tx(&mut transaction, contract_id, now).await?;
        }
        transaction.commit().await?;
        Ok(claimed)
    }

    /// 起写提交前失败的释放：清空履约 claim、记原因码；`penalize` 为真时累加 `retry_count` 并按退避序列
    /// 写 `next_attempt_at`，为假（停机让出）只释放、立即可领。返回是否改到了行。
    ///
    /// 保护不变量 4、5：只认调用方持有的 token 与 fence，被他人接管或已转终态的行影响零行；只动履约行的
    /// claim 与退避，不动投递——投递若已 `claimed`，在自身租约到期前本就不可领；若起写其实已提交，
    /// `sending` 的投递也不满足领取谓词，释放不会带来第二次外写。
    pub async fn defer_dispatch_obligation(
        &self,
        obligation_id: Uuid,
        claim_token: Uuid,
        claim_fencing: i64,
        code: &str,
        penalize: bool,
    ) -> Result<bool, ConsignmentError> {
        let updated = sqlx::query(concat!(
            "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
             UPDATE public.settlement_obligation_fulfillments
             SET claim_token = NULL, claimed_at = NULL, claim_expires_at = NULL,
                 retry_count = retry_count + CASE WHEN $5 THEN 1 ELSE 0 END,
                 next_attempt_at = (SELECT at FROM sql_clock) + CASE WHEN $5
                     THEN ",
            defer_backoff_seconds_sql!(),
            " * interval '1 second'
                     ELSE interval '0' END,
                 last_error_code = $4, state_version = state_version + 1,
                 updated_at = (SELECT at FROM sql_clock)
             WHERE obligation_id = $1 AND claim_token = $2 AND claim_fencing = $3
               AND execution_state IN ('pending', 'prepared', 'enqueued')"
        ))
        .bind(obligation_id)
        .bind(claim_token)
        .bind(claim_fencing)
        .bind(code)
        .bind(penalize)
        .execute(self.pool())
        .await
        .map_err(|error| WriteError::from(error).into_application())?;
        Ok(updated.rows_affected() == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::LOCK_CANDIDATES_SQL;
    use crate::database::consignment::dispatch::eligibility::{
        cod_original_open_sql, generation_open_sql, sale_open_sql,
    };

    /// R18 守卫（不变量 5）：退避未到期与仍被持有的 claim 必须在候选窗口与锁后复核共用的谓词里排除。
    /// 条件若只留在锁后一步，持续失败的较早义务会重新占满 16 条候选窗口，后面的义务连候选都进不去；
    /// 窗口溢出本身在 PG 夹具上搭不出（一个库只有一份合同、每份合同每种义务至多一条），由本用例钉住。
    #[test]
    fn candidate_predicate_excludes_deferred_and_claimed_fulfillments() {
        let predicate = dispatchable!();
        assert!(predicate.contains(
            "(f.claim_token IS NULL AND (f.next_attempt_at IS NULL OR f.next_attempt_at <= (SELECT at FROM sql_clock)))"
        ));
        assert!(predicate.contains("OR f.claim_expires_at <= (SELECT at FROM sql_clock)"));
    }

    /// R18 守卫（不变量 5）：领取语句的候选 CTE 必须就地使用整份 `dispatchable!` 谓词，并按创建顺序
    /// 截断。谓词换成另一份、排序改回按 UUID，或截断移到 CTE 之外，都会让较晚的义务进不了候选窗口。
    #[test]
    fn candidate_window_filters_before_truncating_in_creation_order() {
        let normalize = |sql: &str| sql.split_whitespace().collect::<Vec<_>>().join(" ");
        let statement = normalize(LOCK_CANDIDATES_SQL);
        let (_, after_header) = statement
            .split_once("candidates AS MATERIALIZED ( SELECT o.id FROM ")
            .expect("领取语句应有候选 CTE");
        let (candidates, locking) = after_header
            .split_once(" ) SELECT o.id FROM public.settlement_obligations AS o JOIN candidates ")
            .expect("候选 CTE 之后应只锁候选义务");
        let window = concat!(" WHERE ", dispatchable!(), " ORDER BY o.created_at, o.id LIMIT $1");
        assert!(candidates.ends_with(&normalize(window)));
        assert!(!locking.contains("LIMIT"));
    }
}
