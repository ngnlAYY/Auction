//! 结算退件案件（迁移 000114–000116）的 PostgreSQL 18 用例，全部以运行账号执行：
//! - 每条退件证据一个案件，列表、详情与待办计数一致；
//! - Admin 命令按 command_id 幂等、按案件版本乐观并发；
//! - 来源、绑定与资产不成立的退件不能领取或补寄，零动作、零资金变化；
//! - 持久 Take 与入站/恢复的同邮件处置互斥；Take 结果未知不恢复资金、不新建 Send；
//! - 精确领回证明只消费一次：现金由 spent 恢复为 available（金额 M，不是 2M），返还事实唯一绑定
//!   入站与 Take；补寄沿用原义务、换新派发，旧派发仍受资金保护；
//! - 代管与留箱结案保留原权利人责任，偿付只计一次代管负债，余额早于领回证明时结论未知；
//! - 事实表只追加，运行账号只能 INSERT；
//! - 已确认收回装备、尚未完成的恢复记录的买方退款退件不能留箱结案（留箱后恢复记录再无事实可
//!   完成），领回代管不受影响；恢复记录完成后的退件与普通结算退件的留箱不变。
//!
//! Take 的外部执行以直接 SQL 模拟终态，其余推进经存储端口。

use std::assert_matches;

use auction_application::core::ApplicationError;
use auction_application::recovery::RecoveryWorkStore;
use auction_application::settlement::{
    SettlementReturnAdminPort, SettlementReturnAssetLocation, SettlementReturnCommand,
    SettlementReturnCommandResult, SettlementReturnError, SettlementReturnListRequest,
    SettlementReturnMatch, SettlementReturnWorkStore,
};
use auction_domain::{CommandId, SettlementReturnAction, SettlementReturnCaseStatus};
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::flows::{PAYOUT, returned_payout, returned_payout_with_credits, seed_spent_payout};
use super::{evidence, insert_inbound, insert_sent_fulfillment, take_delivery};
use crate::recovery_confirm::fixture::{SaleSpec, insert_reclaiming_sale};
use crate::recovery_returns::{insert_sale, settlement_minute};
use crate::support;
use crate::support::query_ext::{FetchExt, RunExt};

async fn handle(
    store: &auction_storage::DatabaseStore,
    command_id: Uuid,
    case: Uuid,
    version: i64,
    action: SettlementReturnAction,
) -> Result<SettlementReturnCommandResult, ApplicationError> {
    let command = SettlementReturnCommand::new(
        CommandId::from_uuid(command_id),
        case,
        version,
        action,
        "admin-returns",
        Timestamp::now(),
    )
    .expect("构造退件命令");
    store.handle_settlement_return(command).await
}

fn business(error: ApplicationError) -> SettlementReturnError {
    match error {
        ApplicationError::SettlementReturn(error) => error,
        other => panic!("期望结算退件业务错误：{other:?}"),
    }
}

async fn case_state(pool: &PgPool, case: Uuid) -> (String, i64, Option<String>, Option<i32>) {
    sqlx::query_as(
        "SELECT status, case_version, plan, resend_dispatch_no
         FROM public.settlement_return_cases WHERE return_mail_id = $1",
    )
    .bind(case)
    .one(pool, "读取案件")
    .await
}

async fn scalar(pool: &PgPool, sql: &str, id: Uuid) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned())).bind(id).one(pool, "读取计数").await
}

/// 以直接 SQL 模拟投递 Worker 执行 Take 后的终态：成功时写入与传输层一致的动作证明，否则写结果
/// 未知。
async fn finish_take(pool: &PgPool, delivery: Uuid, succeeded: bool) {
    sqlx::query(
        "UPDATE public.deliveries
         SET status = CASE WHEN $2 THEN 'succeeded' ELSE 'manual_reconcile' END,
             fencing_version = 1, attempt_count = 1, claimed_at = now(), sending_at = now(),
             completed_at = now(), updated_at = now(),
             external_reference = CASE WHEN $2 THEN 'mooglemail:' || (payload ->> 'world')
                 || ':take:' || (payload ->> 'external_mail_id') END,
             failure_code = CASE WHEN $2 THEN NULL ELSE 'remote_unknown' END,
             result_metadata = CASE WHEN $2 THEN jsonb_build_object(
                 'operation', 'take',
                 'external_mail_id', payload ->> 'external_mail_id',
                 'proof', 'action_removed_or_success_page',
                 'expected_credits', payload -> 'credits',
                 'expected_cod', payload -> 'cod',
                 'expected_attachment_ids', payload -> 'attachment_ids')
                 ELSE jsonb_build_object('outcome_unknown', true) END
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(delivery)
    .bind(succeeded)
    .run(pool, "模拟 Take 终态")
    .await;
}

/// 四种处置的证据都建案；未知义务、空投递不会被联表丢失；列表总数、筛选与待办计数一致，详情的
/// 允许动作随绑定强度变化。
#[tokio::test]
async fn postgres_return_cases_include_quarantined_and_terminal_evidence() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let bound = returned_payout(&store, 7_500_001, "992001").await;
    let (minute, settled_at) = settlement_minute();
    let terminal = insert_sale(pool, 7_500_002, settled_at, 1).await;
    insert_sent_fulfillment(
        pool,
        terminal.seller_obligation,
        "settlement_seller_payout",
        PAYOUT,
        minute + Duration::minutes(5),
        "satisfied",
    )
    .await;
    let terminal_mail = insert_inbound(
        pool,
        "992002",
        minute + Duration::minutes(41),
        Some((
            "MoogleMail",
            format!("[RTS] Auction seller payout [{}]", terminal.seller_obligation),
        )),
        evidence(terminal.seller_obligation, PAYOUT, &[]),
    )
    .await;
    let unknown = Uuid::new_v4();
    let unbound_mail = insert_inbound(
        pool,
        "992003",
        minute + Duration::minutes(42),
        Some(("MoogleMail", format!("[RTS] Auction buyer refund [{unknown}]"))),
        evidence(unknown, 5, &[]),
    )
    .await;
    let untrusted_mail = insert_inbound(
        pool,
        "992004",
        minute + Duration::minutes(43),
        Some(("Player", format!("[RTS] Auction buyer refund [{unknown}]"))),
        evidence(unknown, 5, &[]),
    )
    .await;
    while store.consume_due_settlement_return(Timestamp::now()).await.expect("消费退件").is_some()
    {
    }

    let page = store
        .list_settlement_returns(SettlementReturnListRequest { limit: 50, ..Default::default() })
        .await
        .expect("列出退件案件");
    assert_eq!(page.total, 4);
    assert_eq!(page.items.len(), 4);
    let by_id = |id: Uuid| page.items.iter().find(|item| item.return_mail_id == id).expect("案件");
    assert_eq!(by_id(bound.case).match_state, SettlementReturnMatch::ManualReconcile);
    assert_eq!(by_id(bound.case).status, SettlementReturnCaseStatus::AwaitingDecision);
    assert_eq!(by_id(bound.case).delivery_id, Some(bound.delivery));
    assert_eq!(by_id(bound.case).dispatch_no, Some(1));
    assert_eq!(by_id(bound.case).resend_limit, 3);
    assert_eq!(by_id(bound.case).recipient.as_deref(), Some("Recovery seller"));
    assert_eq!(by_id(bound.case).asset_location, SettlementReturnAssetLocation::ReturnedInInbox);
    assert_eq!(by_id(terminal_mail).match_state, SettlementReturnMatch::FulfillmentTerminal);
    assert_eq!(by_id(unbound_mail).match_state, SettlementReturnMatch::Unbound);
    assert_eq!(by_id(unbound_mail).obligation_id, None, "未知义务不被联表丢弃");
    assert_eq!(by_id(unbound_mail).status, SettlementReturnCaseStatus::Quarantined);
    assert_eq!(by_id(untrusted_mail).match_state, SettlementReturnMatch::Untrusted);
    assert_eq!(by_id(untrusted_mail).asset_location, SettlementReturnAssetLocation::Unverified);

    let quarantined = store
        .list_settlement_returns(SettlementReturnListRequest {
            status: Some(SettlementReturnCaseStatus::Quarantined),
            limit: 1,
            ..Default::default()
        })
        .await
        .expect("按状态筛选");
    assert_eq!((quarantined.total, quarantined.items.len()), (2, 1), "总数不受分页影响");
    let referenced = store
        .list_settlement_returns(SettlementReturnListRequest {
            reference: Some(bound.sale.seller_obligation),
            limit: 10,
            ..Default::default()
        })
        .await
        .expect("按义务参考筛选");
    assert_eq!(
        referenced.items.iter().map(|item| item.return_mail_id).collect::<Vec<_>>(),
        [bound.case]
    );
    assert_eq!(store.open_settlement_return_count().await.expect("待办计数"), 4);

    let detail = store.settlement_return_detail(bound.case).await.expect("案件详情");
    // 原派发没有资金分配的历史现金退件只能代管或留箱，不能补寄。
    assert_eq!(
        detail.allowed_actions,
        [SettlementReturnAction::ReclaimAndHold, SettlementReturnAction::CloseInbox],
        "{:?}",
        detail.blockers
    );
    assert!(detail.blockers.contains(&(
        SettlementReturnAction::ReclaimAndResend,
        auction_domain::SettlementReturnBlocker::ObligationIneligible
    )));
    assert_eq!(detail.events.len(), 1);
    assert_eq!(detail.events[0].event_kind, "opened");
    assert_eq!(detail.dispatches.len(), 0, "直接写入的历史履约没有派发历史行");
    let untrusted = store.settlement_return_detail(untrusted_mail).await.expect("隔离详情");
    assert_eq!(untrusted.allowed_actions, [SettlementReturnAction::Acknowledge]);
    let unbound = store.settlement_return_detail(unbound_mail).await.expect("未绑定详情");
    assert_eq!(
        unbound.allowed_actions,
        [SettlementReturnAction::Acknowledge, SettlementReturnAction::Recheck]
    );
    assert_matches!(
        store.settlement_return_detail(Uuid::new_v4()).await,
        Err(ApplicationError::SettlementReturn(SettlementReturnError::NotFound))
    );
}

/// 同 ID 同请求重放原结果；同 ID 不同请求冲突；陈旧版本拒绝；两个并发命令只成功一项，且只建立
/// 一项 Take。
#[tokio::test]
async fn postgres_return_handle_is_idempotent_and_versioned() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let returned = returned_payout(&store, 7_500_011, "992011").await;

    let first = Uuid::new_v4();
    let result = handle(&store, first, returned.case, 1, SettlementReturnAction::ReclaimAndHold)
        .await
        .expect("领回代管");
    assert_eq!((result.case_version, result.status), (2, SettlementReturnCaseStatus::TakePending));
    let replay = handle(&store, first, returned.case, 1, SettlementReturnAction::ReclaimAndHold)
        .await
        .expect("同 ID 同请求重放");
    assert_eq!(replay, result);
    assert_eq!(
        business(
            handle(&store, first, returned.case, 1, SettlementReturnAction::CloseInbox)
                .await
                .expect_err("同 ID 不同请求")
        ),
        SettlementReturnError::CommandConflict
    );
    assert_eq!(
        business(
            handle(&store, Uuid::new_v4(), returned.case, 1, SettlementReturnAction::CloseInbox)
                .await
                .expect_err("陈旧版本")
        ),
        SettlementReturnError::Stale
    );
    assert_eq!(
        business(
            handle(&store, Uuid::new_v4(), returned.case, 2, SettlementReturnAction::CloseInbox)
                .await
                .expect_err("处理中不接受新动作")
        ),
        SettlementReturnError::ActionConflict
    );
    assert_eq!(
        scalar(
            pool,
            "SELECT count(*) FROM public.settlement_return_actions WHERE return_mail_id = $1",
            returned.case
        )
        .await,
        1
    );
    assert_eq!(
        scalar(
            pool,
            "SELECT count(*) FROM public.settlement_return_commands WHERE return_mail_id = $1",
            returned.case
        )
        .await,
        1
    );

    // 两个 Admin 同时以同一版本提交不同命令：只有一项提交，另一项按版本或冲突失败。
    let other = returned_payout(&store, 7_500_012, "992012").await;
    let (left, right) = tokio::join!(
        handle(&store, Uuid::new_v4(), other.case, 1, SettlementReturnAction::ReclaimAndHold),
        handle(&store, Uuid::new_v4(), other.case, 1, SettlementReturnAction::ReclaimAndResend),
    );
    assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1, "{left:?} {right:?}");
    assert_eq!(
        scalar(
            pool,
            "SELECT count(*) FROM public.settlement_return_actions WHERE return_mail_id = $1",
            other.case
        )
        .await,
        1
    );
    assert_eq!(case_state(pool, other.case).await.1, 2);
}

/// 来源、绑定或资产不成立的退件不能领取：untrusted、unbound、资产不符分别给出类型化错误，
/// 不建立动作、不写资金事实、不新建投递。
#[tokio::test]
async fn postgres_return_action_requires_exact_authenticated_binding() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let mismatch = returned_payout_with_credits(&store, 7_500_021, "992021", PAYOUT - 1).await;
    let (minute, _) = settlement_minute();
    let unknown = Uuid::new_v4();
    let unbound = insert_inbound(
        pool,
        "992022",
        minute + Duration::minutes(50),
        Some(("MoogleMail", format!("[RTS] Auction buyer refund [{unknown}]"))),
        evidence(unknown, 5, &[]),
    )
    .await;
    let untrusted = insert_inbound(
        pool,
        "992023",
        minute + Duration::minutes(51),
        None,
        evidence(unknown, 5, &[]),
    )
    .await;
    while store.consume_due_settlement_return(Timestamp::now()).await.expect("消费").is_some() {}
    let deliveries_before =
        scalar(pool, "SELECT count(*) FROM public.deliveries WHERE $1 IS NOT NULL", unknown).await;

    for (case, expected) in [
        (mismatch.case, SettlementReturnError::AssetsMismatch),
        (unbound, SettlementReturnError::Unbound),
        (untrusted, SettlementReturnError::Untrusted),
    ] {
        for action in
            [SettlementReturnAction::ReclaimAndHold, SettlementReturnAction::ReclaimAndResend]
        {
            let error =
                handle(&store, Uuid::new_v4(), case, 1, action).await.expect_err("必须拒绝");
            assert_eq!(business(error), expected, "{action:?}");
        }
    }
    assert_eq!(
        business(
            handle(&store, Uuid::new_v4(), untrusted, 1, SettlementReturnAction::Recheck)
                .await
                .expect_err("untrusted 不能核验")
        ),
        SettlementReturnError::Untrusted
    );
    assert_eq!(
        scalar(
            pool,
            "SELECT count(*) FROM public.settlement_return_actions WHERE $1 IS NOT NULL",
            unknown
        )
        .await,
        0
    );
    assert_eq!(
        scalar(
            pool,
            "SELECT count(*) FROM public.settlement_funding_returns WHERE $1 IS NOT NULL",
            unknown
        )
        .await,
        0
    );
    assert_eq!(
        scalar(pool, "SELECT count(*) FROM public.deliveries WHERE $1 IS NOT NULL", unknown).await,
        deliveries_before
    );
    // 隔离记录只能核对结案。
    let acknowledged =
        handle(&store, Uuid::new_v4(), untrusted, 1, SettlementReturnAction::Acknowledge)
            .await
            .expect("核对隔离记录");
    assert_eq!(acknowledged.status, SettlementReturnCaseStatus::Reviewed);
}

/// 同一邮件已有其他来源的领取或退回意图时，领回命令按动作冲突拒绝；Take 已提交后入站流程也不能
/// 再领取同一邮件（同 world 行锁下互斥，失败与未知不解除）。
#[tokio::test]
async fn postgres_return_take_conflicts_with_intake_and_recovery() {
    use auction_application::mail::{
        MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryOperation, MailDeliveryOrigin,
    };

    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let returned = returned_payout(&store, 7_500_031, "992031").await;
    // 恢复流程对同一 MID 的旧 Take（结果未知也不能解除互斥）。
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             created_at, updated_at, completed_at, failure_code)
         VALUES ($1, $2, decode(repeat('a7', 32), 'hex'), 'settlement_recovery_action',
                 'recovery:' || $3::text, 'MoogleMail',
                 jsonb_build_object('schema_version', 1, 'operation', 'take', 'world', 'main',
                     'external_mail_id', '992031', 'template', null, 'result_code', null,
                     'user_key_user_id', null, 'credits', 90, 'cod', 0,
                     'attachment_ids', '[]'::jsonb, 'body', null),
                 'manual_reconcile', now(), now(), now(), 'remote_unknown')",
    )
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .run(pool, "写入恢复 Take")
    .await;
    assert_eq!(
        business(
            handle(
                &store,
                Uuid::new_v4(),
                returned.case,
                1,
                SettlementReturnAction::ReclaimAndHold
            )
            .await
            .expect_err("同邮件已有处置意图")
        ),
        SettlementReturnError::ActionConflict
    );
    assert_eq!(case_state(pool, returned.case).await.0, "awaiting_decision");

    // 另一封退件：Take 提交并激活后，入站流程的同 MID 领取被互斥拒绝。
    let other = returned_payout(&store, 7_500_032, "992032").await;
    handle(&store, Uuid::new_v4(), other.case, 1, SettlementReturnAction::ReclaimAndHold)
        .await
        .expect("领回代管");
    let progress = store
        .activate_due_return_take(Timestamp::now(), super::take_worlds())
        .await
        .expect("激活 Take")
        .expect("必须激活");
    assert_eq!(progress.return_mail_id, other.case);
    let take = take_delivery(pool, other.case).await.expect("已写入 Take 投递");
    let (origin, status, recipient): (String, String, String) = sqlx::query_as(
        "SELECT origin_kind, status, recipient FROM public.deliveries WHERE id = $1",
    )
    .bind(take)
    .one(pool, "读取 Take 投递")
    .await;
    assert_eq!(
        (origin.as_str(), status.as_str(), recipient.as_str()),
        ("settlement_return_action", "pending", "MoogleMail"),
        "Take 先 prepared 再以激活身份进入 pending，收件人字段匹配系统发件人"
    );
    let intake = MailDeliveryCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        request_hash: auction_application::core::RequestHash::new([3; 32]),
        origin: MailDeliveryOrigin::MailIntake,
        origin_id: "main:992032:take".to_owned(),
        operation: MailDeliveryOperation::Take,
        world_id: "main".to_owned(),
        external_mail_id: "992032".to_owned(),
        recipient: "MoogleMail".to_owned(),
        template: None,
        result_code: None,
        user_key_user_id: None,
        credits: 0,
        cod: 0,
        attachment_ids: Vec::new(),
        notification_body: None,
    };
    assert!(store.enqueue(intake).await.is_err(), "入站领取必须与结算退件 Take 互斥");
}

/// Take 结果未知：动作转人工、案件停在 take_unknown；不写领回事实与资金返还，不新建 Send；投递台
/// 不能对该 Take 人工重试或声明结果，Admin 也不能补寄或代管。
#[tokio::test]
async fn postgres_return_take_unknown_never_restores_funds() {
    use auction_application::delivery::{
        DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminPort,
    };

    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let returned = returned_payout(&store, 7_500_041, "992041").await;
    let allocation = seed_spent_payout(pool, &returned).await;
    handle(&store, Uuid::new_v4(), returned.case, 1, SettlementReturnAction::ReclaimAndResend)
        .await
        .expect("领回补寄");
    store
        .activate_due_return_take(Timestamp::now(), super::take_worlds())
        .await
        .expect("激活")
        .expect("必须激活");
    // 投递未到终态前不收口。
    assert!(store.settle_due_return_take(Timestamp::now()).await.expect("收口").is_none());
    let take = take_delivery(pool, returned.case).await.expect("已写入 Take 投递");
    finish_take(pool, take, false).await;
    let deliveries_before =
        scalar(pool, "SELECT count(*) FROM public.deliveries WHERE $1 IS NOT NULL", take).await;
    let progress =
        store.settle_due_return_take(Timestamp::now()).await.expect("收口").expect("必须收口");
    assert_eq!(progress.status, SettlementReturnCaseStatus::TakeUnknown);
    assert_eq!(case_state(pool, returned.case).await.0, "take_unknown");
    assert_eq!(
        scalar(
            pool,
            "SELECT count(*) FROM public.settlement_return_takes WHERE return_mail_id = $1",
            returned.case
        )
        .await,
        0
    );
    assert_eq!(
        scalar(
            pool,
            "SELECT count(*) FROM public.settlement_funding_returns WHERE delivery_id = $1",
            returned.delivery
        )
        .await,
        0
    );
    let (state, delivery): (String, Option<Uuid>) = sqlx::query_as(
        "SELECT state, delivery_id FROM public.settlement_funding_allocations WHERE id = $1",
    )
    .bind(allocation)
    .one(pool, "读取分配")
    .await;
    assert_eq!((state.as_str(), delivery), ("spent", Some(returned.delivery)), "未知不恢复资金");
    let (fulfillment, dispatch): (String, i32) = sqlx::query_as(
        "SELECT execution_state, dispatch_no FROM public.settlement_obligation_fulfillments
         WHERE obligation_id = $1",
    )
    .bind(returned.sale.seller_obligation)
    .one(pool, "读取履约")
    .await;
    assert_eq!((fulfillment.as_str(), dispatch), ("manual_reconcile", 1), "不授权补寄");
    assert_eq!(
        scalar(pool, "SELECT count(*) FROM public.deliveries WHERE $1 IS NOT NULL", take).await,
        deliveries_before
    );
    assert!(store.settle_due_return_take(Timestamp::now()).await.expect("再次收口").is_none());
    for action in
        [SettlementReturnAction::ResendFromCustody, SettlementReturnAction::ReclaimAndHold]
    {
        assert_eq!(
            business(
                handle(&store, Uuid::new_v4(), returned.case, 4, action)
                    .await
                    .expect_err("未知不可处理")
            ),
            SettlementReturnError::ActionConflict
        );
    }
    for action in [
        DeliveryAdminAction::ReconcileRetry,
        DeliveryAdminAction::ReconcileSucceeded,
        DeliveryAdminAction::ReconcileFailed,
    ] {
        let external_reference = Some("mooglemail:main:take:992041".to_owned());
        let failure_code = Some("operator_declared".to_owned());
        let command = DeliveryAdminCommand {
            command_id: Uuid::new_v4(),
            delivery_id: take,
            expected_fencing_version: 1,
            action,
            request_hash: action.request_hash(
                take,
                1,
                external_reference.as_deref(),
                failure_code.as_deref(),
                "admin-returns",
            ),
            external_reference,
            failure_code,
            actor_id: "admin-returns".to_owned(),
            request_id: None,
        };
        assert!(DeliveryAdminPort::execute(&store, command).await.is_err(), "{action:?} 必须拒绝");
    }
}

/// 留箱命令数与案件、退款履约的当前状态。
async fn inbox_attempt_state(
    pool: &PgPool,
    case: Uuid,
    refund: Uuid,
) -> (i64, String, i64, String) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.settlement_return_commands WHERE return_mail_id = $1),
                c.status, c.case_version, f.execution_state
         FROM public.settlement_return_cases AS c
         JOIN public.settlement_obligation_fulfillments AS f ON f.obligation_id = $2
         WHERE c.return_mail_id = $1",
    )
    .bind(case)
    .bind(refund)
    .one(pool, "读取留箱尝试后的状态")
    .await
}

/// 恢复记录已确认收回装备、尚未完成（退款阶段，或重挂受阻而仍在待重挂）时退款被系统退回：留箱
/// 结案被拒且不在允许动作里，什么都不写；领回代管仍可用。恢复记录完成后同一案件的留箱照常成立，
/// 普通结算退件（卖方货款）的留箱不受影响。
#[tokio::test]
async fn postgres_recovery_refund_return_rejects_inbox_closure_until_recovery_completes() {
    let (_database, owner, store) = support::TestDatabase::owner_runtime().await;
    let (owner_pool, pool) = (owner.postgres_pool(), store.postgres_pool());
    let sale = insert_reclaiming_sale(
        owner_pool,
        SaleSpec {
            world: "isekai",
            sequence: 7_500_061,
            cod_return_count: 0,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    // 与确认 equipment_recovered 之后的生产形态一致：恢复记录进入退款阶段，或有退款被激活并寄出。
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'refunding', resolution = 'equipment_recovered',
             state_version = state_version + 1, updated_at = now()
         WHERE id = $1",
    )
    .bind(sale.recovery_id)
    .run(owner_pool, "恢复记录进入退款阶段")
    .await;
    sqlx::query("DELETE FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1")
        .bind(sale.refund)
        .run(owner_pool, "移除尚未开始的退款履约")
        .await;
    let (minute, _) = settlement_minute();
    let refund_delivery = insert_sent_fulfillment(
        owner_pool,
        sale.refund,
        "settlement_buyer_refund",
        100,
        minute + Duration::minutes(50),
        "enqueued",
    )
    .await;
    let case = insert_inbound(
        owner_pool,
        "992061",
        minute + Duration::minutes(80),
        Some(("MoogleMail", format!("[RTS] Auction buyer refund [{}]", sale.refund))),
        evidence(sale.refund, 100, &[]),
    )
    .await;
    let consumed = store
        .consume_due_settlement_return(Timestamp::now())
        .await
        .expect("消费退件")
        .expect("必须领取到退件");
    assert_eq!((consumed.return_mail_id, consumed.delivery_id), (case, Some(refund_delivery)));
    let before = inbox_attempt_state(pool, case, sale.refund).await;
    assert_eq!((before.0, before.1.as_str(), before.2), (0, "awaiting_decision", 1));

    let detail = store.settlement_return_detail(case).await.expect("退款退件详情");
    assert!(
        !detail.allowed_actions.contains(&SettlementReturnAction::CloseInbox)
            && detail.allowed_actions.contains(&SettlementReturnAction::ReclaimAndHold),
        "{:?}",
        detail.allowed_actions
    );
    assert!(detail.blockers.contains(&(
        SettlementReturnAction::CloseInbox,
        auction_domain::SettlementReturnBlocker::ObligationIneligible
    )));
    assert_eq!(
        business(
            handle(&store, Uuid::new_v4(), case, 1, SettlementReturnAction::CloseInbox)
                .await
                .expect_err("未完成恢复记录的退款不能留箱")
        ),
        SettlementReturnError::ObligationIneligible
    );
    assert_eq!(inbox_attempt_state(pool, case, sale.refund).await, before, "拒绝不留任何写入");
    let stage: String =
        sqlx::query_scalar("SELECT stage FROM public.settlement_recoveries WHERE id = $1")
            .bind(sale.recovery_id)
            .one(pool, "读取恢复阶段")
            .await;
    assert_eq!(stage, "refunding");

    // 重挂受阻时退款先于重挂寄出，恢复记录仍在待重挂：同样不能留箱。
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'relist_pending', state_version = state_version + 1, updated_at = now()
         WHERE id = $1",
    )
    .bind(sale.recovery_id)
    .run(owner_pool, "恢复记录停在待重挂")
    .await;
    assert_eq!(
        business(
            handle(&store, Uuid::new_v4(), case, 1, SettlementReturnAction::CloseInbox)
                .await
                .expect_err("待重挂期间的退款同样不能留箱")
        ),
        SettlementReturnError::ObligationIneligible
    );
    assert_eq!(inbox_attempt_state(pool, case, sale.refund).await, before);

    // 恢复记录完成后（例如此前一封退款退件已领回代管）不再限制留箱。
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'completed', completed_at = now(), state_version = state_version + 1,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(sale.recovery_id)
    .run(owner_pool, "恢复记录完成")
    .await;
    let detail = store.settlement_return_detail(case).await.expect("完成后的详情");
    assert!(detail.allowed_actions.contains(&SettlementReturnAction::CloseInbox));
    let closed = handle(&store, Uuid::new_v4(), case, 1, SettlementReturnAction::CloseInbox)
        .await
        .expect("恢复记录完成后可以留箱");
    assert_eq!(closed.status, SettlementReturnCaseStatus::InboxClosed);

    // 普通结算退件（卖方货款）：留箱不变。
    let payout = returned_payout(&store, 7_500_062, "992062").await;
    let detail = store.settlement_return_detail(payout.case).await.expect("货款退件详情");
    assert!(detail.allowed_actions.contains(&SettlementReturnAction::CloseInbox));
    let closed = handle(&store, Uuid::new_v4(), payout.case, 1, SettlementReturnAction::CloseInbox)
        .await
        .expect("货款退件留箱");
    assert_eq!(closed.status, SettlementReturnCaseStatus::InboxClosed);
}
