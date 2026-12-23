//! 恢复 Take 取得系统领取回执证明后恢复动作的 PostgreSQL 18 用例。
//!
//! - 三种 Take 各自按执行世界核对回执引用：main 的装备收回、isekai 记录在 main 领取的载体 COD
//!   退件、isekai 的装备收回；恢复后动作回到 enqueued、父记录阻断解除，重复调用不再写入。
//! - 回执引用的世界、目标邮件或证明理由不符时不恢复，动作与父记录保持人工核对。
//!
//! 夹具取“回收中、Take 已满足”的成交，用 SQL 改成“Take 结果未知、巡检已把投递证明为成功”的形态；
//! 被测函数经 `test-db` 入口在独立事务里调用。

use auction_storage::{DatabaseStore, test_resume_after_take_proof};
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_confirm::fixture::{Sale, SaleSpec, insert_reclaiming_sale};
use crate::support;
use crate::support::query_ext::{FetchExt, RunExt};

/// 结果未知、已被巡检证明的 Take：(投递 ID, 动作 ID, 目标邮件 MID)。
struct ProvenTake {
    sale: Sale,
    delivery_id: Uuid,
    action_id: Uuid,
    mid: String,
}

/// 回收中的成交（退回一次、上限三次，没有拉黑动作），Take 停在结果未知而投递已带领取回执证明。
async fn seed_proven_take(pool: &PgPool, world: &'static str, sequence: i64) -> ProvenTake {
    let sale = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world,
            sequence,
            cod_return_count: 1,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    let (action_id, delivery_id, mid): (Uuid, Uuid, String) = sqlx::query_as(
        "SELECT action.id, action.delivery_id, inbound.external_mail_id
         FROM public.settlement_recovery_actions AS action
         INNER JOIN public.inbound_mail AS inbound ON inbound.id = action.source_mail_id
         WHERE action.recovery_id = $1 AND action.ordinal = 1",
    )
    .bind(sale.recovery_id)
    .one(pool, "读取 Take 动作")
    .await;
    sqlx::query(
        "UPDATE public.deliveries
         SET activation_command_id = $2,
             activation_request_digest = decode(repeat('b2', 32), 'hex'),
             activated_at = created_at,
             result_metadata = jsonb_build_object(
                 'operation', 'take', 'proof', 'action_recovered_inbox_v1',
                 'reason', 'take_receipt_proven', 'external_reference_proven', true,
                 'recovered_mid', $3::text)
         WHERE id = $1",
    )
    .bind(delivery_id)
    .bind(Uuid::new_v4())
    .bind(&mid)
    .run(pool, "投递改为巡检证明的成功")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recovery_actions AS action
         SET execution_state = 'manual_reconcile', last_error_code = 'recovery_outcome_unknown',
             proof_kind = NULL, proof_reference = NULL, proof_digest = NULL,
             proof_observed_at = NULL,
             prepare_command_id = delivery.command_id,
             prepare_request_digest = delivery.request_digest,
             activate_command_id = delivery.activation_command_id,
             activate_request_digest = delivery.activation_request_digest
         FROM public.deliveries AS delivery
         WHERE action.id = $1 AND delivery.id = action.delivery_id",
    )
    .bind(action_id)
    .run(pool, "Take 动作改为结果未知")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET blocking_code = 'recovery_outcome_unknown', manual_reconcile_delivery_id = $2,
             custody_proof_kind = NULL, custody_proof_reference = NULL,
             custody_proof_digest = NULL, custody_proof_observed_at = NULL
         WHERE id = $1",
    )
    .bind(sale.recovery_id)
    .bind(delivery_id)
    .run(pool, "恢复记录带上未知结果的阻断")
    .await;
    ProvenTake { sale, delivery_id, action_id, mid }
}

/// isekai 的载体 COD 退件 Take 改成装备收回：退件在 isekai 收件箱，投递在 isekai 执行并取得回执。
async fn into_isekai_equipment_take(pool: &PgPool, take: &ProvenTake) {
    sqlx::query("UPDATE public.inbound_mail SET world_id = 'isekai' WHERE external_mail_id = $1")
        .bind(&take.mid)
        .run(pool, "退件改在 isekai 收件箱")
        .await;
    sqlx::query(
        "UPDATE public.settlement_recovery_actions SET kind = 'recover_equipment_take'
         WHERE id = $1",
    )
    .bind(take.action_id)
    .run(pool, "改写为装备收回动作")
    .await;
    sqlx::query(
        "UPDATE public.deliveries
         SET payload = payload || jsonb_build_object('world', 'isekai'),
             external_reference = 'mooglemail:isekai:take:' || $2
         WHERE id = $1",
    )
    .bind(take.delivery_id)
    .bind(&take.mid)
    .run(pool, "Take 投递在 isekai 取回")
    .await;
}

/// (动作状态, 动作错误码, fencing, 父记录阻断码, 父记录人工核对指针)。
type TakeState = (String, Option<String>, i64, Option<String>, Option<Uuid>);

async fn take_state(pool: &PgPool, take: &ProvenTake) -> TakeState {
    sqlx::query_as(
        "SELECT action.execution_state, action.last_error_code, action.claim_fencing,
                recovery.blocking_code, recovery.manual_reconcile_delivery_id
         FROM public.settlement_recovery_actions AS action
         INNER JOIN public.settlement_recoveries AS recovery ON recovery.id = action.recovery_id
         WHERE action.id = $1",
    )
    .bind(take.action_id)
    .one(pool, "读取 Take 动作与父记录")
    .await
}

async fn proven_audits(pool: &PgPool, take: &ProvenTake) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'auction.recovery.delivery_proven' AND entity_id = $1",
    )
    .bind(take.action_id.to_string())
    .one(pool, "统计证明审计")
    .await
}

async fn resume(store: &DatabaseStore, take: &ProvenTake) -> Option<Uuid> {
    test_resume_after_take_proof(store, take.delivery_id).await.expect("恢复 Take 动作")
}

#[tokio::test]
async fn postgres_take_proof_resumes_each_recovery_take_in_its_execution_world() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    // main 装备收回；isekai 记录的载体 COD 退件在 main 领取（回执引用是 main）；isekai 装备收回。
    let reclaim = seed_proven_take(pool, "main", 7_970_001).await;
    let carrier = seed_proven_take(pool, "isekai", 7_970_002).await;
    let equipment = seed_proven_take(pool, "isekai", 7_970_003).await;
    into_isekai_equipment_take(pool, &equipment).await;
    let carrier_reference: String =
        sqlx::query_scalar("SELECT external_reference FROM public.deliveries WHERE id = $1")
            .bind(carrier.delivery_id)
            .one(pool, "读取载体 Take 回执")
            .await;
    assert_eq!(carrier_reference, format!("mooglemail:main:take:{}", carrier.mid));

    for (label, take) in
        [("reclaim", &reclaim), ("cancel_carrier", &carrier), ("recover", &equipment)]
    {
        let before = take_state(pool, take).await;
        assert_eq!(
            (before.0.as_str(), before.3.as_deref(), before.4),
            ("manual_reconcile", Some("recovery_outcome_unknown"), Some(take.delivery_id)),
            "{label}"
        );
        assert_eq!(resume(&store, take).await, Some(take.action_id), "{label}：应恢复动作");
        assert_eq!(
            take_state(pool, take).await,
            ("enqueued".to_owned(), None, before.2 + 1, None, None),
            "{label}：动作回到 enqueued、旧领取失效、父记录阻断解除"
        );
        assert_eq!(proven_audits(pool, take).await, 1, "{label}");

        // 幂等：动作已不在结果未知，重复调用不恢复、不追加审计。
        assert_eq!(resume(&store, take).await, None, "{label}：重复调用");
        assert_eq!(proven_audits(pool, take).await, 1, "{label}");
        assert_eq!(take_state(pool, take).await.2, before.2 + 1, "{label}");
    }
    let stage: String =
        sqlx::query_scalar("SELECT stage FROM public.settlement_recoveries WHERE id = $1")
            .bind(carrier.sale.recovery_id)
            .one(pool, "读取阶段")
            .await;
    assert_eq!(stage, "reclaiming", "恢复动作不推进阶段");
}

#[tokio::test]
async fn postgres_take_proof_rejects_a_receipt_that_does_not_match_the_take() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    // 每个反例各用一条成交，改坏一项后都不得恢复，动作与父记录保持人工核对。
    let mutations = [
        // 载体 Take 的回执写成恢复记录的世界（isekai）而不是执行世界（main）。
        (
            "isekai",
            "UPDATE public.deliveries
             SET external_reference = replace(external_reference, ':main:', ':isekai:')
             WHERE id = $1",
        ),
        // 载体 Take 的投递在 isekai 执行：退件在 main 收件箱，世界不符。
        (
            "isekai",
            "UPDATE public.deliveries
             SET payload = payload || jsonb_build_object('world', 'isekai'),
                 external_reference = replace(external_reference, ':main:', ':isekai:')
             WHERE id = $1",
        ),
        // 回执指向另一封邮件。
        (
            "main",
            "UPDATE public.deliveries SET external_reference = external_reference || '9'
             WHERE id = $1",
        ),
        // 不是领取回执证明（例如“附件为空”的弱观察）。
        (
            "main",
            "UPDATE public.deliveries
             SET result_metadata = result_metadata || jsonb_build_object('reason', 'inbox_assets')
             WHERE id = $1",
        ),
        // 投递仍未被证明成功。
        (
            "isekai",
            "UPDATE public.deliveries
             SET status = 'manual_reconcile', external_reference = NULL,
                 failure_code = 'write_unknown'
             WHERE id = $1",
        ),
    ];
    for (index, (world, mutation)) in mutations.into_iter().enumerate() {
        let take = seed_proven_take(pool, world, 7_970_010 + index as i64).await;
        sqlx::query(mutation).bind(take.delivery_id).run(pool, "改坏回执").await;
        let before = take_state(pool, &take).await;
        assert_eq!(resume(&store, &take).await, None, "反例 {index} 不得恢复");
        assert_eq!(take_state(pool, &take).await, before, "反例 {index}");
        assert_eq!(proven_audits(pool, &take).await, 0, "反例 {index}");
    }
}
