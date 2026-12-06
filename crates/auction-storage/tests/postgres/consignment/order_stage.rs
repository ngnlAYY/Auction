//! 订单阶段统一入口的测试辅助：流头部、最新事件里的订单态、即时投影与事件写入失败注入。

use auction_application::consignment::AdminOrderRead;
use auction_storage::DatabaseStore;
use sqlx::PgPool;
use uuid::Uuid;

fn stream_key(contract_id: Uuid) -> String {
    format!("consignment_order:{contract_id}")
}

/// 合同订单阶段流的头部（已分配的最大序号）；还没有流为 0。
pub(in crate::consignment) async fn stage_head(pool: &PgPool, contract_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(
             (SELECT next_sequence - 1 FROM public.realtime_streams WHERE stream_key = $1), 0)",
    )
    .bind(stream_key(contract_id))
    .fetch_one(pool)
    .await
    .expect("读取订单阶段流头部")
}

/// 全库订单阶段事件的条数。
pub(in crate::consignment) async fn stage_event_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.realtime_events WHERE kind = 'consignment.order_stage_changed'",
    )
    .fetch_one(pool)
    .await
    .expect("读取订单阶段事件条数")
}

/// 合同最新一条订单阶段事件里的订单态。
async fn latest_stage_state(pool: &PgPool, contract_id: Uuid) -> Option<String> {
    sqlx::query_scalar(
        "SELECT public_payload ->> 'order_state' FROM public.realtime_events
         WHERE stream_key = $1 ORDER BY stream_sequence DESC LIMIT 1",
    )
    .bind(stream_key(contract_id))
    .fetch_optional(pool)
    .await
    .expect("读取最新订单阶段事件")
    .flatten()
}

/// 即时投影出的订单态（经 Admin 订单读端口，读时投影）。
pub(in crate::consignment) async fn projected_state(
    store: &DatabaseStore,
    contract_id: Uuid,
) -> String {
    store
        .admin_order(contract_id)
        .await
        .expect("读取订单")
        .expect("订单存在")
        .core
        .stages
        .order_state
        .as_str()
        .to_owned()
}

/// 断言一次阶段变更已记入：流头部较 `before` 恰好前进一条，最新事件的订单态等于即时投影；返回该订单态。
pub(in crate::consignment) async fn assert_stage_recorded(
    pool: &PgPool,
    store: &DatabaseStore,
    contract_id: Uuid,
    before: i64,
) -> String {
    assert_eq!(stage_head(pool, contract_id).await, before + 1, "流头部恰好前进一条");
    let projected = projected_state(store, contract_id).await;
    assert_eq!(
        latest_stage_state(pool, contract_id).await.as_deref(),
        Some(projected.as_str()),
        "事件里的订单态等于即时投影"
    );
    projected
}

/// 一项权利（`buyer` / `seller`）的全部状态版本：(版本, 状态, 动作子集)，按版本升序。
pub(in crate::consignment) async fn right_history(
    pool: &PgPool,
    contract_id: Uuid,
    role: &str,
) -> Vec<(i64, String, Vec<String>)> {
    sqlx::query_as(
        "SELECT version, state, allowed_actions FROM public.consignment_right_states
         WHERE right_id = public.c7_right_id($1, $2) ORDER BY version",
    )
    .bind(contract_id)
    .bind(role)
    .fetch_all(pool)
    .await
    .expect("读取权利状态")
}

/// 注入订单阶段事件写入失败（维护账号执行）；`remove_stage_event_failure` 撤掉。
pub(in crate::consignment) async fn inject_stage_event_failure(owner: &PgPool) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        "CREATE FUNCTION public.fake_fail_order_stage_event() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'fake injected failure'; END $$;
         CREATE TRIGGER fake_fail_order_stage_event
         BEFORE INSERT ON public.realtime_events
         FOR EACH ROW WHEN (NEW.kind = 'consignment.order_stage_changed')
         EXECUTE FUNCTION public.fake_fail_order_stage_event();"
            .to_owned(),
    ))
    .execute(owner)
    .await
    .expect("注入订单阶段事件写入失败");
}

pub(in crate::consignment) async fn remove_stage_event_failure(owner: &PgPool) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        "DROP TRIGGER fake_fail_order_stage_event ON public.realtime_events;".to_owned(),
    ))
    .execute(owner)
    .await
    .expect("撤掉注入");
}
