//! 订单阶段事件与订单持久行：与资金事实或购买事实同事务写入 `realtime_events`（流
//! `consignment_order:<contract_id>`）与 `consignment_order_heads`。
//!
//! 保护不变量 3：事件、持久行与它们所描述的订单事实在同一事务内提交，事务回滚则都不落库。同一入口还在
//! 同事务里按新阶段刷新该合同的买卖双方权利状态，所以权利的动作子集与事件描述的阶段一同提交、一同
//! 回滚。事件只是“订单阶段变了”的内部通知，负载只有合同 ID 与阶段码；Public relay 只扫描 `auction:` 前缀的流，
//! 这个流没有公开订阅与回放，不含金额、预约码、装备 key 与对方账号。持久行只是按订单态筛选的候选入口
//! （不变量 9），订单态仍由同一份投影得出。

use auction_application::consignment::ConsignmentError;
use auction_domain::consignment::OrderStages;
use auction_time::Timestamp;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{ORDER_PROJECTION_VERSION, ORDER_STREAM_PREFIX, load_orders, protocol};
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::reads::storage_error;
use crate::database::consignment::rights::{
    contract_right_ids_in_tx, lock_right_in_tx, refresh_right_state_in_tx,
};
use crate::database::realtime::{SequencedEvent, append_sequenced_event};

/// 事件 kind；负载字段见 `docs/contracts/realtime.md` 的“订单阶段事件”。
const ORDER_STAGE_KIND: &str = "consignment.order_stage_changed";

/// 一次订单持久行写入相对写入前的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrderHeadRefresh {
    /// 合同原来没有持久行，本次新建。
    Created,
    /// 原有持久行的订单态或投影口径版本与本次投影不同，已改正。
    Corrected,
    /// 原有持久行与本次投影一致。
    Unchanged,
}

/// 订单阶段变更的唯一同事务入口：先占住并重写该合同的订单持久行，再追加一条订单阶段事件，最后对该合同
/// 名下的权利（买方 / 卖方）逐个刷新状态。调用方必须已在持锁的事务里写完本次变化，且由调用方提交或回滚
/// 整笔事务。
///
/// 保护不变量 2、3、8：持久行、事件与权利新版本都读自同一事务内的最新事实，与本次变化同提交、同回滚；
/// 权利状态只追加新版本，终态不再改动（见 `refresh_right_state_in_tx`）。
///
/// 锁序：业务行（调用方已持有）→ 订单持久行 → 流计数行（追加事件）→ 权利锁（按 `right_id` 升序，与
/// `refresh_contract_rights`、续办同一把 advisory 锁）。先占持久行再投影：READ COMMITTED 下同一合同的
/// 并发入口在持久行上排队，后到者在前者提交后才投影，读得到对方已提交的事实；REPEATABLE READ /
/// SERIALIZABLE 下并发改这一行得到序列化失败，交调用方的冲突重试。先取齐该合同全部权利锁再刷新，所以
/// “读最新版本 → 追加下一版本”不会与并发刷新交错，不会重号，也不会因同版本主键冲突而丢掉本次刷新；
/// 权利事务持锁后只读不锁业务行，不成环。
///
/// 同一事务为多个合同调用时，按 `contract_id` 升序且每合同一次：调用方先收集、去重，在全部业务行锁取齐
/// 之后再逐个调用（派发领取转人工、恢复核对隔离 / 阻塞）。本事务刚建立的合同（撤回合同建立）的持久行、
/// 流与权利只有本事务可见，不参与排序。
pub(crate) async fn record_order_stage_change_in_tx(
    conn: &mut PgConnection,
    contract_id: Uuid,
    now: Timestamp,
) -> Result<(), WriteError> {
    let (stages, _) = write_order_head_in_tx(&mut *conn, contract_id).await?;
    append_order_stage_event_in_tx(&mut *conn, contract_id, stages).await?;
    // 已按 right_id 升序列出。
    let rights = contract_right_ids_in_tx(&mut *conn, contract_id).await?;
    for right in &rights {
        lock_right_in_tx(&mut *conn, *right).await?;
    }
    for right in rights {
        refresh_right_state_in_tx(&mut *conn, right, now).await?;
    }
    Ok(())
}

/// 占行 + 投影 + 写持久行：入口与 `refresh_order_heads` 共用。
///
/// 先无条件 upsert 占住该合同的持久行（值不变也产生新行版本，取得行锁），再在同一事务里重新投影，把订单态
/// 与当前投影口径版本写回该行。占位值只在本事务内可见，随后即被投影值覆盖；出错时调用方必须整笔回滚，
/// 占位值才不会被提交。
async fn write_order_head_in_tx(
    conn: &mut PgConnection,
    contract_id: Uuid,
) -> Result<(OrderStages, OrderHeadRefresh), sqlx::Error> {
    // RETURNING old.*（PostgreSQL 18）：新插入时为 NULL，冲突更新时是写入前的值。
    let (previous_state, previous_version): (Option<String>, Option<i16>) = sqlx::query_as(
        "INSERT INTO public.consignment_order_heads AS head
            (contract_id, order_state, projection_version)
         VALUES ($1, 'reconcile', $2)
         ON CONFLICT (contract_id) DO UPDATE
         SET order_state = head.order_state, projection_version = head.projection_version
         RETURNING old.order_state, old.projection_version",
    )
    .bind(contract_id)
    .bind(ORDER_PROJECTION_VERSION)
    .fetch_one(&mut *conn)
    .await?;
    let mut orders = load_orders(&mut *conn, &[contract_id]).await?;
    let Some(order) = orders.pop() else {
        return Err(protocol("订单阶段事件的合同不存在"));
    };
    let stages = order.core.stages;
    let order_state = stages.order_state.as_str();
    sqlx::query(
        "UPDATE public.consignment_order_heads
         SET order_state = $2, projection_version = $3
         WHERE contract_id = $1",
    )
    .bind(contract_id)
    .bind(order_state)
    .bind(ORDER_PROJECTION_VERSION)
    .execute(&mut *conn)
    .await?;
    let refresh = match (previous_state, previous_version) {
        (Some(state), Some(version))
            if state == order_state && version == ORDER_PROJECTION_VERSION =>
        {
            OrderHeadRefresh::Unchanged
        }
        (Some(_), Some(_)) => OrderHeadRefresh::Corrected,
        _ => OrderHeadRefresh::Created,
    };
    Ok((stages, refresh))
}

/// 按投影出的阶段追加一条事件。调用方必须已在持锁的事务里写完本次变化并刚投影过：阶段读自同一事务内的
/// 最新事实。
async fn append_order_stage_event_in_tx(
    conn: &mut PgConnection,
    contract_id: Uuid,
    stages: OrderStages,
) -> Result<(), sqlx::Error> {
    let stream_key = format!("{ORDER_STREAM_PREFIX}{contract_id}");
    // 事件的 state_version 记录取号前的流头部加一，只作排序提示；序号本身由流计数行锁串行分配。
    let head: Option<i64> = sqlx::query_scalar(
        "SELECT next_sequence - 1 FROM public.realtime_streams WHERE stream_key = $1",
    )
    .bind(&stream_key)
    .fetch_optional(&mut *conn)
    .await?;
    append_sequenced_event(
        conn,
        SequencedEvent {
            event_id: Uuid::new_v4(),
            stream_key: &stream_key,
            kind: ORDER_STAGE_KIND,
            schema_version: 1,
            payload: json!({
                "contract_id": contract_id,
                "order_state": stages.order_state.as_str(),
                "delivery_stage": stages.delivery.as_str(),
                "payment_stage": stages.payment.as_str(),
                "payout_stage": stages.payout.as_str(),
                "refund_stage": stages.refund.as_str(),
            }),
            state_version: head.unwrap_or(0) + 1,
            origin_command_id: None,
            created_at: None,
        },
    )
    .await
}

/// `refresh_order_heads` 每批按 `contract_id` 取的合同数。
const REFRESH_BATCH: i64 = 500;

/// 订单持久行补齐 / 重算的汇总；输出口径见 `auction-cli consignment refresh-order-heads`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrderHeadsRefresh {
    /// 开始时的合同总数。
    pub contracts_total: u64,
    /// 本次逐个重算过的合同数。
    pub contracts_refreshed: u64,
    /// 新建的持久行数。
    pub heads_created: u64,
    /// 订单态或投影口径版本被改正的持久行数。
    pub heads_corrected: u64,
    /// 重算失败、遍历在此停下的合同；遍历完全部合同时为 `None`。失败原因只记在存储层日志。
    pub failed_contract_id: Option<Uuid>,
}

impl DatabaseStore {
    /// 补齐或重算全部合同的订单持久行：按 `contract_id` 升序分批列出合同，每份合同在各自的
    /// READ COMMITTED 事务里占行、投影、写持久行。
    ///
    /// 不追加订单阶段事件、不刷新权利，所以订单的 `version` 与 `updated_at` 不跳变；与入口在同一持久行上
    /// 排队，并发的阶段变化不会被本次写入覆盖成旧投影。合同只增不删：开始时已存在的合同都会被遍历到，
    /// 遍历期间新建的合同由入口在建立时写好持久行。用途：历史合同补齐、投影口径版本递增后重算、核对漂移。
    ///
    /// 某份合同重算失败（锁等待超时、订单事实不自洽等）时在该合同处停下，返回已处理的计数并在
    /// `failed_contract_id` 报出它，不跳过它继续；列出合同本身失败时返回错误。重跑从头遍历，已一致的行不变。
    pub async fn refresh_order_heads(&self) -> Result<OrderHeadsRefresh, ConsignmentError> {
        let mut report = OrderHeadsRefresh {
            contracts_total: self.contract_total().await?,
            ..Default::default()
        };
        // 合同 ID 都是非零 UUID，nil 小于全部合同。
        let mut after = Uuid::nil();
        loop {
            let contract_ids = self.contract_ids_after(after, REFRESH_BATCH).await?;
            let Some(last) = contract_ids.last() else { break };
            after = *last;
            for contract_id in contract_ids {
                let refresh = match self.refresh_order_head(contract_id).await {
                    Ok(refresh) => refresh,
                    Err(error) => {
                        // 原因已由存储错误映射记入日志；这里只记停下的合同，交运维按合同 ID 排查或重跑。
                        tracing::warn!(%contract_id, %error, "订单持久行重算失败，遍历在此合同停下");
                        report.failed_contract_id = Some(contract_id);
                        return Ok(report);
                    }
                };
                match refresh {
                    OrderHeadRefresh::Created => report.heads_created += 1,
                    OrderHeadRefresh::Corrected => report.heads_corrected += 1,
                    OrderHeadRefresh::Unchanged => {}
                }
                report.contracts_refreshed += 1;
            }
        }
        Ok(report)
    }

    /// 合同总数；运维遍历（订单持久行重算、权利补刷）在开始时取一次作基线。
    pub async fn contract_total(&self) -> Result<u64, ConsignmentError> {
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM public.consignment_contracts")
            .fetch_one(self.pool())
            .await
            .map_err(storage_error)?;
        Ok(total.cast_unsigned())
    }

    /// 按 `contract_id` 升序的键集遍历：返回大于 `after` 的至多 `limit` 个合同 ID，不受订单读口分页窗口约束。
    pub async fn contract_ids_after(
        &self,
        after: Uuid,
        limit: i64,
    ) -> Result<Vec<Uuid>, ConsignmentError> {
        sqlx::query_scalar(
            "SELECT contract_id FROM public.consignment_contracts
             WHERE contract_id > $1 ORDER BY contract_id LIMIT $2",
        )
        .bind(after)
        .bind(limit)
        .fetch_all(self.pool())
        .await
        .map_err(storage_error)
    }

    /// 一份合同的占行 + 投影 + 写持久行，独立事务。
    async fn refresh_order_head(
        &self,
        contract_id: Uuid,
    ) -> Result<OrderHeadRefresh, ConsignmentError> {
        let mut tx = self.pool().begin().await.map_err(storage_error)?;
        let (_, refresh) =
            write_order_head_in_tx(&mut tx, contract_id).await.map_err(storage_error)?;
        tx.commit().await.map_err(storage_error)?;
        Ok(refresh)
    }
}
