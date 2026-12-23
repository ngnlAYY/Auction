//! 寄售派发作废之后投递行形态与 Admin 投递读模型的 PG18 回归用例。
//!
//! 作废把轮投递从 sending 退回 pending 时连同 claimed_at、sending_at 一并清空，寄售领取不携带旧发送
//! 时间；Admin 投递读模型按“pending / claimed 不带发送时间”失败关闭，这份校验不放宽。用例断言作废后、
//! 重新领取后、累计第 5 次作废后与迟到证据转人工后，投递列表、详情与玩家支持汇总都读得到该投递；
//! 反例用 SQL 注入残留列，证明读模型仍然拒绝不合法的形态。另含履约已转人工时首次起写被拒的用例。
//!
//! 保护不变量 4、6：行形态与读模型契约一致，失败关闭不被削弱；履约转人工后不再发出起写许可。
//!
//! 领取、衔接、登记尝试、起写、作废、迟到证据与 Admin 读取、动作全部走生产端口。用到维护账号 SQL 的
//! 只有：读取投递行的原始列做形态断言（只读）；把履约退避拨到已到期（沿用 void.rs 的 make_due）；
//! 反例与存量行夹具对两列时间的注入；以及个别用例注明的履约状态、租约时刻夹具。

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, VOID_ESCALATION_COUNT, VoidReceipt, WriteStart,
};
use auction_application::core::ApplicationError;
use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminError, DeliveryAdminListRequest,
    DeliveryAdminPage, DeliveryAdminPort, PlayerSupportBundle, PlayerSupportRequest,
    PlayerSupportSelector,
};
use auction_domain::DeliveryStatus;
use auction_storage::DatabaseStore;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::OBLIGATION_1;
use super::super::deposit::support::USER_2;
use super::fixture::{Seeded, binding};
use super::void::{fulfillment, lease, make_due, sent, start, started, void};
use crate::support::query_ext::{FetchExt, RunExt};

/// 一次 Admin 读取的结论：读到的该投递状态（不在结果里为 None），或失败且是否为
/// StoredResultCorrupt。
type Read = Result<Option<DeliveryStatus>, bool>;

/// 六个读取入口全部以 StoredResultCorrupt 失败。
const ALL_CORRUPT: [Read; 6] = [Err(true); 6];

fn read<T>(
    result: Result<T, ApplicationError>,
    pick: impl FnOnce(T) -> Option<DeliveryStatus>,
) -> Read {
    match result {
        Ok(value) => Ok(pick(value)),
        Err(error) => Err(matches!(
            error,
            ApplicationError::DeliveryAdmin(DeliveryAdminError::StoredResultCorrupt)
        )),
    }
}

/// 投递行的（状态, 是否持租约, claimed_at 非空, sending_at 非空）。维护账号只读。
pub(super) async fn shape(pool: &PgPool, delivery_id: Uuid) -> (String, bool, bool, bool) {
    sqlx::query_as(
        "SELECT status, lease_token IS NOT NULL, claimed_at IS NOT NULL, sending_at IS NOT NULL
         FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "投递行形态")
    .await
}

/// Admin 投递页与玩家支持页的六个读取入口，依次为：不带筛选的列表（整页）、按参考编号的列表、详情、
/// 带守卫的详情、玩家支持汇总按参考编号、玩家支持汇总按买方用户（付款腿的收件用户，该投递经履约行
/// 进入投递分区）。
pub(super) async fn admin_reads(store: &DatabaseStore, delivery_id: Uuid) -> [Read; 6] {
    let in_page = |page: DeliveryAdminPage| {
        page.entries.iter().find(|entry| entry.id == delivery_id).map(|entry| entry.status)
    };
    let in_bundle = |bundle: PlayerSupportBundle| {
        bundle.deliveries.iter().find(|entry| entry.id == delivery_id).map(|entry| entry.status)
    };
    let whole_page = DeliveryAdminPort::list(
        store,
        DeliveryAdminListRequest { limit: 100, offset: 0, ..DeliveryAdminListRequest::default() },
    )
    .await;
    let by_reference = DeliveryAdminPort::list(
        store,
        DeliveryAdminListRequest {
            reference: Some(delivery_id),
            limit: 50,
            offset: 0,
            ..DeliveryAdminListRequest::default()
        },
    )
    .await;
    let detail = DeliveryAdminPort::detail(store, delivery_id).await;
    let guarded = DeliveryAdminPort::detail_with_guard(store, delivery_id).await;
    let support = |selector| {
        DeliveryAdminPort::player_support(
            store,
            PlayerSupportRequest { selector, include_settlement_return_actions: false },
        )
    };
    let support_by_reference = support(PlayerSupportSelector::Reference(delivery_id)).await;
    let support_by_buyer = support(PlayerSupportSelector::User(USER_2.to_owned())).await;
    [
        read(whole_page, in_page),
        read(by_reference, in_page),
        read(detail, |detail| Some(detail.delivery.status)),
        read(guarded, |(detail, ..)| Some(detail.delivery.status)),
        read(support_by_reference, in_bundle),
        read(support_by_buyer, in_bundle),
    ]
}

pub(super) fn all(status: DeliveryStatus) -> [Read; 6] {
    [Ok(Some(status)); 6]
}

/// 维护账号 SQL 夹具：改写投递行的 claimed_at、sending_at（表达式引用该行自己的列）。
async fn set_times(pool: &PgPool, delivery_id: Uuid, claimed_at: &str, sending_at: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE public.deliveries SET claimed_at = {claimed_at}, sending_at = {sending_at}
         WHERE id = $1"
    )))
    .bind(delivery_id)
    .run(pool, "注入投递时间列")
    .await;
}

/// （delivery_send_attempts 行数, consignment_dispatch_attempts 行数）。
async fn start_facts(pool: &PgPool, delivery_id: Uuid) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.delivery_send_attempts WHERE delivery_id = $1),
                (SELECT count(*) FROM public.consignment_dispatch_attempts WHERE delivery_id = $1)",
    )
    .bind(delivery_id)
    .one(pool, "起写事实计数")
    .await
}

const ACTION_NOT_ALLOWED: ConsignmentError =
    ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed);

/// 起写提交 → 执行器证明零写 → 作废：投递行是 pending、无租约、claimed_at 与 sending_at 都为空，
/// 六个读取入口都读到 Pending。反例（读模型未放宽）：注入修复前的残留形态或任何一列，读取仍以
/// StoredResultCorrupt 失败。
#[tokio::test]
async fn postgres_consignment_dispatch_void_writes_admin_readable_pending_delivery() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let leg = started(&seeded).await;
    let delivery_id = leg.attempt.delivery_id;

    // 对照：起写提交后的 sending 形态各入口都可读。
    assert_eq!(shape(pool, delivery_id).await, ("sending".to_owned(), true, true, true));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Sending));

    void(&seeded, leg).await.expect("作废");
    assert_eq!(shape(pool, delivery_id).await, ("pending".to_owned(), false, false, false));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Pending));
    // 起写时刻没有随行列丢失：两张只追加的尝试表各留一行。
    assert_eq!(start_facts(pool, delivery_id).await, (1, 1));

    // 反例：修复前作废留下的原始残留形态（两列都在，时间链 created ≤ claimed ≤ sending ≤ updated 合法），
    // 触发的是 pending 形态检查而不是时间链检查。
    set_times(pool, delivery_id, "created_at", "created_at").await;
    assert_eq!(admin_reads(store, delivery_id).await, ALL_CORRUPT);
    // 反例：只带 claimed_at（时间链合法）。
    set_times(pool, delivery_id, "created_at", "NULL").await;
    assert_eq!(admin_reads(store, delivery_id).await, ALL_CORRUPT);
    // 反例：只带 sending_at（没有 claimed_at，先被时间链检查拒绝）。
    set_times(pool, delivery_id, "NULL", "created_at").await;
    assert_eq!(admin_reads(store, delivery_id).await, ALL_CORRUPT);
    set_times(pool, delivery_id, "NULL", "NULL").await;
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Pending));
}

/// 作废后退避到期、经轮租约重新领取：投递是 claimed、持租约、claimed_at 非空而 sending_at 为空，读到
/// Claimed；重新起写后 Sending，Sent 得证后 Succeeded。反例：claimed 行带 sending_at 仍判损坏。
#[tokio::test]
async fn postgres_consignment_dispatch_relet_after_void_stays_readable_through_resend() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let first = started(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    void(&seeded, first).await.expect("作废");

    make_due(pool).await;
    let second = lease(&seeded).await.expect("退避到期后可领取");
    assert_eq!(second.attempt.delivery_id, delivery_id);
    assert_eq!(shape(pool, delivery_id).await, ("claimed".to_owned(), true, true, false));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Claimed));

    // 反例：claimed 行带 sending_at（取在 claimed_at 与 updated_at 之间，时间链合法）仍判损坏。
    set_times(pool, delivery_id, "claimed_at", "claimed_at").await;
    assert_eq!(admin_reads(store, delivery_id).await, ALL_CORRUPT);
    set_times(pool, delivery_id, "claimed_at", "NULL").await;
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Claimed));

    let resent = start(&seeded, second).await;
    assert!(matches!(resent, WriteStart::FirstCommitted { .. }), "{resent:?}");
    assert_eq!(shape(pool, delivery_id).await, ("sending".to_owned(), true, true, true));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Sending));

    seeded.service().record_evidence(sent(second.attempt, "9001")).await.expect("Sent 证据");
    assert_eq!(shape(pool, delivery_id).await, ("succeeded".to_owned(), false, true, true));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Succeeded));
}

/// 同一投递累计第 5 次作废：履约转 manual_reconcile、不再重派，投递停在合法的 pending，读取可用。
#[tokio::test]
async fn postgres_consignment_dispatch_fifth_void_leaves_readable_pending_delivery() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let store = &seeded.runtime;
    for _ in 1..=VOID_ESCALATION_COUNT {
        make_due(pool).await;
        let leg = started(&seeded).await;
        void(&seeded, leg).await.expect("作废");
    }
    let delivery_id = seeded.delivery_id;
    let row = fulfillment(pool).await;
    assert_eq!(
        (row.0.as_str(), row.3.as_deref()),
        ("manual_reconcile", Some("consignment_dispatch_void_limit"))
    );
    make_due(pool).await;
    assert!(lease(&seeded).await.is_none(), "转人工后不再可领");
    assert_eq!(shape(pool, delivery_id).await, ("pending".to_owned(), false, false, false));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Pending));
}

/// 作废后、重新起写前收到已作废尝试的迟到证据：履约转 manual_reconcile，投递停在合法的 pending，
/// 读取可用。
#[tokio::test]
async fn postgres_consignment_dispatch_late_evidence_after_void_leaves_readable_pending_delivery() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let leg = started(&seeded).await;
    let delivery_id = leg.attempt.delivery_id;
    void(&seeded, leg).await.expect("作废");

    let late = seeded.service().record_evidence(sent(leg.attempt, "9001")).await;
    assert_eq!(
        late.expect_err("作废后证据冲突"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    let row = fulfillment(pool).await;
    assert_eq!(
        (row.0.as_str(), row.3.as_deref()),
        ("manual_reconcile", Some("consignment_dispatch_sent_after_void"))
    );
    make_due(pool).await;
    assert!(lease(&seeded).await.is_none(), "转人工后不再可领");
    assert_eq!(shape(pool, delivery_id).await, ("pending".to_owned(), false, false, false));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Pending));
}

/// 不变量 1：作废 → 重新起写之后重放旧 fence 的作废命令，返回原事实；投递仍是 sending，新的
/// claimed_at、sending_at 不被清空。
#[tokio::test]
async fn postgres_consignment_dispatch_void_replay_after_resend_keeps_new_sending_time() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let first = started(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    void(&seeded, first).await.expect("作废");
    make_due(pool).await;
    let second = lease(&seeded).await.expect("退避到期后可领取");
    let resent = start(&seeded, second).await;
    assert!(matches!(resent, WriteStart::FirstCommitted { .. }), "{resent:?}");
    let times = || {
        sqlx::query_as::<_, (String, String)>(
            "SELECT claimed_at::text, sending_at::text FROM public.deliveries WHERE id = $1",
        )
        .bind(delivery_id)
        .one(pool, "投递时间列")
    };
    let before = times().await;

    let replay = void(&seeded, first).await.expect("重放旧作废命令");
    assert!(matches!(replay, VoidReceipt::Voided { replayed: true, escalated: false, .. }));
    assert_eq!(shape(pool, delivery_id).await, ("sending".to_owned(), true, true, true));
    assert_eq!(times().await, before, "重放不改写新一次起写的时刻");
    assert_eq!(admin_reads(&seeded.runtime, delivery_id).await, all(DeliveryStatus::Sending));
}

/// 存量行自愈：修复前写出的“pending 加旧 claimed_at / sending_at”行（SQL 夹具，sending_at 取该次
/// 起写冻结的时刻）不可读；经生产端口重新领取后 sending_at 被清空，形态合法、可读。
#[tokio::test]
async fn postgres_consignment_dispatch_relet_clears_stale_sending_time_on_legacy_row() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let first = started(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    void(&seeded, first).await.expect("作废");
    set_times(
        pool,
        delivery_id,
        "created_at",
        "(SELECT max(attempt.sending_at) FROM public.delivery_send_attempts AS attempt
          WHERE attempt.delivery_id = deliveries.id)",
    )
    .await;
    assert_eq!(shape(pool, delivery_id).await, ("pending".to_owned(), false, true, true));
    assert_eq!(admin_reads(store, delivery_id).await, ALL_CORRUPT);

    make_due(pool).await;
    lease(&seeded).await.expect("退避到期后可领取");
    assert_eq!(shape(pool, delivery_id).await, ("claimed".to_owned(), true, true, false));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Claimed));
}

/// 不变量 4、6：作废后重新领取（投递 claimed、持有效租约），此时已作废尝试的迟到证据把履约转
/// manual_reconcile——持租约的首次起写被拒（ActionNotAllowed），零起写事实，同命令重放仍被拒。
/// 收尾：投递停在 claimed（租约过期后仍是 claimed，形态合法、可读），Admin Release 把它退回 pending；
/// 履约仍是 manual_reconcile，不再被领取。
#[tokio::test]
async fn postgres_consignment_dispatch_write_start_is_refused_after_fulfillment_escalation() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let store = &seeded.runtime;
    let first = started(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    void(&seeded, first).await.expect("作废");
    make_due(pool).await;
    let second = lease(&seeded).await.expect("退避到期后可领取");

    let late = seeded.service().record_evidence(sent(first.attempt, "9001")).await;
    assert_eq!(
        late.expect_err("作废后证据冲突"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    let row = fulfillment(pool).await;
    assert_eq!(
        (row.0.as_str(), row.1, row.3.as_deref()),
        ("manual_reconcile", false, Some("consignment_dispatch_sent_after_void"))
    );
    assert_eq!(shape(pool, delivery_id).await.0, "claimed", "迟到证据不动投递行");
    let facts = start_facts(pool, delivery_id).await;
    assert_eq!(facts, (1, 1));

    let service = seeded.service();
    for _ in 0..2 {
        let refused =
            service.mark_write_started(second.attempt, second.token, Some(binding())).await;
        assert_eq!(refused.expect_err("履约已转人工，不发起写许可"), ACTION_NOT_ALLOWED);
        assert_eq!(start_facts(pool, delivery_id).await, facts, "零起写事实");
        assert_eq!(shape(pool, delivery_id).await, ("claimed".to_owned(), true, true, false));
    }
    assert_eq!(fulfillment(pool).await.0, "manual_reconcile");
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Claimed));

    // 收尾：租约过期（SQL 只拨动租约时刻）后仍是合法可读的 claimed；Admin Release 退回 pending。
    sqlx::query(
        "UPDATE public.deliveries SET lease_expires_at = clock_timestamp() - interval '1 second'
         WHERE id = $1",
    )
    .bind(delivery_id)
    .run(pool, "租约过期")
    .await;
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Claimed));
    let fence = i64::try_from(second.attempt.fence).expect("fence");
    let action = DeliveryAdminAction::Release;
    let released = DeliveryAdminPort::execute(
        store,
        DeliveryAdminCommand {
            command_id: Uuid::new_v4(),
            delivery_id,
            expected_fencing_version: fence,
            action,
            actor_id: "admin".to_owned(),
            failure_code: None,
            external_reference: None,
            request_id: None,
            request_hash: action.request_hash(delivery_id, fence, None, None, "admin"),
        },
    )
    .await
    .expect("Admin Release");
    assert_eq!(released.snapshot.status, DeliveryStatus::Pending);
    assert_eq!(shape(pool, delivery_id).await, ("pending".to_owned(), false, false, false));
    assert_eq!(admin_reads(store, delivery_id).await, all(DeliveryStatus::Pending));
    assert_eq!(fulfillment(pool).await.0, "manual_reconcile", "Release 不动履约");
    make_due(pool).await;
    assert!(lease(&seeded).await.is_none(), "履约仍在人工核对，不再被领取");
    assert_eq!(start_facts(pool, delivery_id).await, facts);
}

/// 不变量 1：履约转 manual_reconcile 之后重放“已提交”的起写命令仍回答已提交，不新增起写事实。
/// 履约状态用 SQL 夹具改写（生产路径上投递 sending 时没有把履约转人工的写端）。
#[tokio::test]
async fn postgres_consignment_dispatch_committed_write_start_replays_under_manual_reconcile() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let leg = started(&seeded).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'manual_reconcile', claim_token = NULL, claimed_at = NULL,
             claim_expires_at = NULL, completed_at = statement_timestamp(),
             state_version = state_version + 1, last_error_code = 'fixture_manual_reconcile',
             updated_at = statement_timestamp()
         WHERE obligation_id = $1::uuid",
    )
    .bind(OBLIGATION_1)
    .run(pool, "履约转人工")
    .await;

    let replay = start(&seeded, leg).await;
    assert!(matches!(replay, WriteStart::AlreadyCommitted(_)), "{replay:?}");
    assert_eq!(start_facts(pool, leg.attempt.delivery_id).await, (1, 1));
    assert_eq!(shape(pool, leg.attempt.delivery_id).await.0, "sending");
}
