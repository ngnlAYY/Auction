//! 同 EID 的业务锁；world 锁前缀由 `settlement_funding::lock_funding_worlds` 统一拥有，
//! 外部观察在调用本模块之前已完成。
//! 仅加锁的查询完整执行但不收集行；需要检查数量的 delivery 冲突探针仍保留有界结果。
//!
//! 这些语句都在 world 排他锁内执行，出价取 world 共享锁时会等待它们，因此只允许按索引定位：
//! 同 EID 的候选先由 `ARRAY(子查询)` 求成一次性集合，再用 `= ANY` 命中索引。改写成
//! `IN (子查询)` 或关联 `EXISTS` 会退回整表扫描。所需索引见迁移 `000168`。

use std::sync::LazyLock;

use auction_application::settlement::{FundingError, SettlementFulfillmentClaim};
use sqlx::Postgres;

use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::storage as sql_error;

/// 同 EID/world 全部本地 equipment 行的 ID；`$2` 为外部 EID，`$3` 为世界。
/// 同一外部 EID 可能有多个本地 equipment 行，不能只锁 claim 中的 UUID。
macro_rules! same_asset_equipment {
    () => {
        "ARRAY(
                  SELECT e.id
                  FROM public.equipment e
                  WHERE e.external_equipment_id=$2
                    AND e.world_id=$3
              )"
    };
}

/// 同 EID/world 全部义务的指定列。
macro_rules! same_asset_obligations {
    ($column:literal) => {
        concat!(
            "ARRAY(
                  SELECT o.",
            $column,
            "
                  FROM public.settlement_obligations o
                  WHERE o.equipment_id = ANY(",
            same_asset_equipment!(),
            ")
              )"
        )
    };
}

// 语句由片段拼接，行锁一律写 `OF 表名`：`runtime-grants` 门禁据此核对运行账号的行锁权限。
const LOCK_AUCTIONS: &str = concat!(
    "SELECT auctions.id
           FROM public.auctions
           WHERE auctions.id=$1
              OR auctions.id = ANY(",
    same_asset_obligations!("auction_id"),
    ")
           ORDER BY auctions.id
           FOR UPDATE OF auctions"
);

const LOCK_RECOVERIES: &str = concat!(
    "SELECT settlement_recoveries.id
           FROM public.settlement_recoveries
           WHERE settlement_recoveries.auction_id=$1
              OR settlement_recoveries.lot_id = ANY(",
    same_asset_obligations!("lot_id"),
    ")
           ORDER BY settlement_recoveries.id
           FOR UPDATE OF settlement_recoveries"
);

const LOCK_LOTS: &str = concat!(
    "SELECT lots.id
           FROM public.lots
           WHERE lots.auction_id=$1
              OR lots.id = ANY(",
    same_asset_obligations!("lot_id"),
    ")
           ORDER BY lots.id
           FOR UPDATE OF lots"
);

const LOCK_OBLIGATIONS: &str = concat!(
    "SELECT settlement_obligations.id
           FROM public.settlement_obligations
           WHERE settlement_obligations.auction_id=$1
              OR settlement_obligations.equipment_id = ANY(",
    same_asset_equipment!(),
    ")
           ORDER BY settlement_obligations.id
           FOR UPDATE OF settlement_obligations"
);

const LOCK_ACTIONS: &str = concat!(
    "SELECT settlement_recovery_actions.id
           FROM public.settlement_recovery_actions
           JOIN public.settlement_recoveries r ON r.id=settlement_recovery_actions.recovery_id
           WHERE r.auction_id=$1
              OR r.lot_id = ANY(",
    same_asset_obligations!("lot_id"),
    ")
           ORDER BY settlement_recovery_actions.id
           FOR UPDATE OF settlement_recovery_actions"
);

const LOCK_FULFILLMENTS: &str = concat!(
    "SELECT settlement_obligation_fulfillments.obligation_id
           FROM public.settlement_obligation_fulfillments
           JOIN public.settlement_obligations o
             ON o.id=settlement_obligation_fulfillments.obligation_id
           WHERE o.auction_id=$1
              OR o.equipment_id = ANY(",
    same_asset_equipment!(),
    ")
           ORDER BY settlement_obligation_fulfillments.obligation_id
           FOR UPDATE OF settlement_obligation_fulfillments"
);

/// 当前投递（`$1`）与同 EID/world 尚未闭合的投递，按 ID 有序加锁。
///
/// 候选按来源各走一条索引后取并集，再回表套用排除条件，与逐行判断全表的结果相同：
/// - 结算来源：`origin_id` 是义务 ID；
/// - 恢复动作来源：只匹配 `origin_id` 为裸动作 ID 的行，沿用改写前的条件。现行生产写入的是
///   `recovery:<recovery_id>`（`MailDeliveryShape::check` 也只接受这种形状），本分支不命中：带附件的
///   恢复投递由下面的 `attachment_ids` 分支加锁，不带附件的付款提醒不在加锁集合内；
/// - `attachment_ids` 直接引用外部 EID、`equipment_secret_refs` 引用本地 equipment 行：
///   `<> '[]'` 由包含条件蕴含，写出来只为匹配部分 GIN 索引。
///
/// 幻行保护：四条候选都是索引扫描，Serializable 在命中的索引页上留 SIREAD，并发插入同 EID
/// 投递仍会与本事务形成读写依赖。
static LOCK_DELIVERIES: LazyLock<String> = LazyLock::new(|| {
    concat!(
        "SELECT d.id
           FROM public.deliveries d
           WHERE d.id=$1
              OR (
                  d.id = ANY(ARRAY(
                      SELECT x.id
                      FROM public.deliveries x
                      WHERE x.origin_kind='settlement'
                        AND x.origin_id = ANY(",
        same_asset_obligations!("id::text"),
        ")
                      UNION
                      SELECT x.id
                      FROM public.deliveries x
                      WHERE x.origin_kind='settlement_recovery_action'
                        AND x.origin_id = ANY(ARRAY(
                            SELECT a.id::text
                            FROM public.settlement_recovery_actions a
                            JOIN public.settlement_recoveries r ON r.id=a.recovery_id
                            WHERE r.payment_obligation_id = ANY(",
        same_asset_obligations!("id"),
        ")
                        ))
                      UNION
                      SELECT x.id
                      FROM public.deliveries x
                      WHERE x.payload_world=$3
                        AND x.payload->'attachment_ids' <> '[]'::jsonb
                        AND x.payload->'attachment_ids' @> jsonb_build_array($2::text)
                      UNION
                      SELECT x.id
                      FROM public.deliveries x
                      WHERE x.payload_world=$3
                        AND x.payload->'equipment_secret_refs' <> '[]'::jsonb
                        AND x.payload->'equipment_secret_refs' @> ANY(ARRAY(
                            SELECT jsonb_build_array(jsonb_build_object('id',e.id::text))
                            FROM public.equipment e
                            WHERE e.external_equipment_id=$2
                              AND e.world_id=$3
                        ))
                  ))
                  AND NOT EXISTS(
                      SELECT 1
                      FROM public.settlement_obligation_fulfillments f
                      WHERE f.delivery_id=d.id
                        AND f.execution_state='satisfied'
                        AND f.proof_digest IS NOT NULL
                  )
                  AND NOT EXISTS(
                      SELECT 1
                      FROM public.settlement_recovery_actions a
                      WHERE a.delivery_id=d.id
                        AND a.execution_state='satisfied'
                        AND a.proof_digest IS NOT NULL
                  )
                  AND NOT EXISTS(
                      SELECT 1
                      FROM public.settlement_return_takes t
                      WHERE t.take_delivery_id=d.id
                         OR t.original_delivery_id=d.id
                  )
                  AND NOT EXISTS(
                      SELECT 1
                      FROM public.settlement_legacy_self_reconciliations r
                      WHERE /* trusted_legacy_self */
                  )
              )
           ORDER BY d.id
           LIMIT 257
           FOR UPDATE OF d"
    )
    .replace(
        "/* trusted_legacy_self */",
        crate::database::delivery::legacy_self_proof::TRUSTED_DELIVERY_PREDICATE,
    )
});

/// 集成测试入口：按加锁顺序返回本模块的同资产语句原文，用于核对命中集合与执行计划。
/// 除投递语句的 `$1` 是当前投递外，其余语句的 `$1` 都是场次。
#[cfg(feature = "test-db")]
pub fn fulfillment_lock_statements() -> Vec<(&'static str, &'static str)> {
    vec![
        ("auctions", LOCK_AUCTIONS),
        ("settlement_recoveries", LOCK_RECOVERIES),
        ("lots", LOCK_LOTS),
        ("settlement_obligations", LOCK_OBLIGATIONS),
        ("settlement_recovery_actions", LOCK_ACTIONS),
        ("deliveries", LOCK_DELIVERIES.as_str()),
        ("settlement_obligation_fulfillments", LOCK_FULFILLMENTS),
    ]
}

/// 执行一条以场次、外部 EID 与世界为参数的有序加锁语句。
async fn lock_asset_rows(
    tx: &mut Transaction<'_, Postgres>,
    claim: &SettlementFulfillmentClaim,
    query: &'static str,
) -> Result<(), FundingError> {
    sqlx::query(query)
        .bind(claim.auction_id.as_uuid())
        .bind(&claim.external_equipment_id)
        .bind(claim.equipment_world.as_str())
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    Ok(())
}

pub(super) async fn before_credentials(
    tx: &mut Transaction<'_, Postgres>,
    claim: &SettlementFulfillmentClaim,
) -> Result<(), FundingError> {
    for query in [LOCK_AUCTIONS, LOCK_RECOVERIES, LOCK_LOTS] {
        lock_asset_rows(tx, claim, query).await?;
    }
    sqlx::query(
        r#"SELECT id
           FROM public.equipment
           WHERE id=$1
              OR (external_equipment_id=$2 AND world_id=$3)
           ORDER BY id
           FOR UPDATE"#,
    )
    .bind(claim.equipment_id.as_uuid())
    .bind(&claim.external_equipment_id)
    .bind(claim.equipment_world.as_str())
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

pub(super) async fn after_credentials(
    tx: &mut Transaction<'_, Postgres>,
    claim: &SettlementFulfillmentClaim,
) -> Result<(), FundingError> {
    // users→obligations→actions→deliveries→fulfillments；直接依赖与同资产上下文均在同一序列。
    sqlx::query("SELECT id FROM public.users WHERE id=$1 FOR UPDATE")
        .bind(claim.recipient_user_id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    lock_asset_rows(tx, claim, LOCK_OBLIGATIONS).await?;
    lock_asset_rows(tx, claim, LOCK_ACTIONS).await?;
    // 只锁当前投递及同 EID/world 的显式资产引用/owner 关联，历史通知不占行锁。
    // 上限包含一条溢出探针；超过上限整事务拒绝，绝不截断后声称已排除冲突。
    // 未知 schema/孤儿仍由 conflicts 的完整谓词读失败关闭；Serializable 的 SIREAD
    // 保留这些负向证明的幻行保护，world 前缀与同资产业务锁继续串行化写入。
    let deliveries =
        sqlx::query_scalar::<_, uuid::Uuid>(sqlx::AssertSqlSafe(LOCK_DELIVERIES.as_str()))
            .bind(claim.delivery_id)
            .bind(&claim.external_equipment_id)
            .bind(claim.equipment_world.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?;
    if deliveries.len() > 256 {
        return Err(FundingError::Unproven);
    }
    lock_asset_rows(tx, claim, LOCK_FULFILLMENTS).await
}
