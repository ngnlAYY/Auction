//! 论坛撞名后的释放旧名（CLI 改名）：复用 Admin 改名事务，事务内拒绝撞名与未完结义务。
//!
//! 保护的不变量：1（同 command_id 同请求重放）、2（门禁与改名同一 Serializable 事务）、
//! 6（撞名与未完结义务失败关闭、无半截写入）、8（user_renames 与审计只追加）。

use auction_application::admin::{
    AdminUserError, AdminUserMutationAction, AdminUserMutationCommand, AdminUserStore, rename_user,
};
use auction_application::auction::{AuctionLifecycleActor, AuctionLifecycleActorType};
use auction_application::core::ApplicationError;
use auction_application::forum::ForumReplyStore;
use auction_application::recovery::{
    RecoveryCommandRepository, RecoveryConfirmationAction, RecoveryConfirmationCommand,
};
use auction_domain::{CommandId, SettlementId, World};
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_confirm::fixture::{SaleSpec, exhausted_sale, insert_reclaiming_sale};
use crate::support;
use crate::support::fixtures::{seed_user, stable_id};
use crate::support::query_ext::{FetchExt, RunExt, scalar};

const SEED: &str = "forum-name-release";

fn rename_command(
    user_id: Uuid,
    new_name: &str,
    version: i64,
    seed: u128,
    refuse_open_obligations: bool,
) -> AdminUserMutationCommand {
    AdminUserMutationCommand {
        command_id: Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_0000 + seed),
        user_id,
        expected_state_version: version,
        action: AdminUserMutationAction::Rename,
        username: Some(new_name.to_owned()),
        forum_account_id: None,
        public_reason: None,
        refuse_open_obligations,
        actor_id: "cli:ops".to_owned(),
        request_id: None,
        now: Timestamp::now(),
    }
}

async fn version(pool: &PgPool, user_id: Uuid) -> i64 {
    scalar(pool, "SELECT state_version FROM public.users WHERE id = $1", user_id, "读取用户版本")
        .await
}

/// 用户行状态与改名账本、审计、命令账本的行数。
async fn footprint(pool: &PgPool, user_id: Uuid) -> (String, Option<String>, i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT u.username, u.game_player_id, u.state_version,
                (SELECT count(*) FROM public.user_renames),
                (SELECT count(*) FROM public.audit_records WHERE action = 'user.rename'),
                (SELECT count(*) FROM public.user_admin_commands)
         FROM public.users u WHERE u.id = $1",
    )
    .bind(user_id)
    .one(pool, "读取改名足迹")
    .await
}

#[tokio::test]
async fn postgres_release_name_then_forum_identity_registers() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let owner = stable_id(SEED, "owner");
    seed_user(pool, owner, "TakenName").await;
    // 占名者已绑定另一个论坛账号，否则同名未绑定用户会被直接复用而不是撞名。
    sqlx::query("UPDATE public.users SET forum_account_id = '111' WHERE id = $1")
        .bind(owner)
        .run(pool, "绑定论坛账号")
        .await;
    let rejected =
        store.resolve_bidder(World::Main, "222".to_owned(), "takenname".to_owned()).await;
    assert!(matches!(rejected, Err(ApplicationError::ForumIdentityRejected(_))), "{rejected:?}");

    let command = rename_command(owner, "TakenNameOld", version(pool, owner).await, 1, true);
    let outcome = rename_user(&store, command.clone()).await.expect("改名释放旧名");
    assert!(!outcome.replayed);
    assert_eq!(outcome.before.as_ref().map(|user| user.username.as_str()), Some("TakenName"));
    assert_eq!(outcome.after.username, "TakenNameOld");
    let after_rename = footprint(pool, owner).await;
    assert_eq!(after_rename.0, "TakenNameOld");
    assert_eq!(after_rename.1.as_deref(), Some("TakenNameOld"), "game_player_id 与 username 同改");
    assert_eq!((after_rename.3, after_rename.4, after_rename.5), (1, 1, 1));
    let actor: String =
        sqlx::query_scalar("SELECT actor FROM public.user_renames").one(pool, "改名 actor").await;
    assert_eq!(actor, "cli:ops");

    // 同 command_id 同请求重放原结果，行数不再增加。
    let replay = rename_user(&store, command).await.expect("重放");
    assert!(replay.replayed);
    assert_eq!(replay.after, outcome.after);
    assert_eq!(footprint(pool, owner).await, after_rename);

    let registered = store
        .resolve_bidder(World::Main, "222".to_owned(), "takenname".to_owned())
        .await
        .expect("旧名释放后登记成功");
    let (new_name, forum_account_id): (String, Option<String>) =
        sqlx::query_as("SELECT username, forum_account_id FROM public.users WHERE id = $1")
            .bind(registered.user_id.as_uuid())
            .one(pool, "读取新用户")
            .await;
    assert_eq!((new_name.as_str(), forum_account_id.as_deref()), ("takenname", Some("222")));
    // 改名不触碰论坛身份映射与论坛账号绑定。
    let owner_forum: Option<String> = scalar(
        pool,
        "SELECT forum_account_id FROM public.users WHERE id = $1",
        owner,
        "读取原用户论坛账号",
    )
    .await;
    assert_eq!(owner_forum.as_deref(), Some("111"));
    let identities: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.forum_bidder_identities WHERE user_id = $1",
    )
    .bind(owner)
    .one(pool, "统计原用户论坛身份")
    .await;
    assert_eq!(identities, 0);
}

#[tokio::test]
async fn postgres_release_name_to_taken_name_is_rejected_atomically() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let target = stable_id(SEED, "target");
    let taken = stable_id(SEED, "taken");
    seed_user(pool, target, "Target").await;
    seed_user(pool, taken, "TakenOne").await;
    sqlx::query("UPDATE public.users SET game_player_id = username WHERE id = $1")
        .bind(taken)
        .run(pool, "补齐 game_player_id")
        .await;
    let before = footprint(pool, target).await;

    for (seed, name) in [(1, "tAKENoNE"), (2, "TAKENONE")] {
        let result = rename_user(
            &store,
            rename_command(target, name, version(pool, target).await, seed, true),
        )
        .await;
        assert!(
            matches!(result, Err(ApplicationError::AdminUser(AdminUserError::Conflict))),
            "{result:?}"
        );
        assert_eq!(footprint(pool, target).await, before);
    }
}

#[tokio::test]
async fn postgres_release_name_with_open_obligation_is_rejected() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let sale = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "main",
            sequence: 9101,
            cod_return_count: 0,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    // 买家的 COD 付款履约已寄出、尚未实收（enqueued）；从未激活的或有退款不计入。
    let winner = winner_of(pool, sale.refund).await;
    let before = footprint(pool, winner).await;

    let rejected = rename_user(
        &store,
        rename_command(winner, "ReleasedName", version(pool, winner).await, 1, true),
    )
    .await;
    assert!(
        matches!(
            &rejected,
            Err(ApplicationError::AdminUser(AdminUserError::OpenObligations { detail }))
                if detail == "结算义务[enqueued=1] 投递[]"
        ),
        "{rejected:?}"
    );
    assert_eq!(footprint(pool, winner).await, before, "拒绝时无半截写入");

    // Admin HTTP 路径不开启门禁，行为保持不变。
    let admin_rename = store
        .mutate({
            let command = rename_command(winner, "ReleasedName", before.2, 2, false);
            auction_application::admin::AdminUserMutationWrite {
                command_id: command.command_id,
                request_hash: auction_application::core::RequestHash::new([2; 32]),
                user_id: command.user_id,
                expected_state_version: command.expected_state_version,
                action: command.action,
                username: command.username,
                forum_account_id: None,
                public_reason: None,
                refuse_open_obligations: false,
                key: None,
                actor_id: command.actor_id,
                request_id: None,
                now: command.now,
            }
        })
        .await
        .expect("Admin 改名不受义务门禁约束");
    assert_eq!(admin_rename.user.username, "ReleasedName");
}

async fn winner_of(pool: &PgPool, refund: Uuid) -> Uuid {
    scalar(
        pool,
        "SELECT recipient_user_id FROM public.settlement_obligations WHERE id = $1",
        refund,
        "读取买家",
    )
    .await
}

/// 成交买家已付款：COD 付款履约以实收证明满足，只剩从未激活的或有退款。
async fn paid_sale_winner(pool: &PgPool, sequence: i64) -> (Uuid, Uuid) {
    let sale = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "main",
            sequence,
            cod_return_count: 0,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', proof_kind = 'mooglemail_sent_collected',
             proof_reference = '1234567', proof_digest = decode(repeat('c1', 32), 'hex'),
             proof_observed_at = clock_timestamp(), completed_at = clock_timestamp()
         WHERE obligation_id = $1",
    )
    .bind(sale.payment)
    .run(pool, "付款履约改为已满足")
    .await;
    (winner_of(pool, sale.refund).await, sale.refund)
}

/// 预演读到的未完结义务与在途投递，写成 `状态=计数`。
async fn open_work(
    store: &auction_storage::DatabaseStore,
    user_id: Uuid,
) -> (Vec<String>, Vec<String>) {
    let preview = store.preview_rename(user_id, "PreviewName".to_owned()).await.expect("改名预演");
    let render = |items: &[auction_application::admin::AdminUserOpenCount]| {
        items.iter().map(|item| format!("{}={}", item.state, item.count)).collect::<Vec<_>>()
    };
    (render(&preview.open_settlement_obligations), render(&preview.open_deliveries))
}

async fn rejected_detail(
    store: &auction_storage::DatabaseStore,
    pool: &PgPool,
    user_id: Uuid,
    seed: u128,
) -> String {
    let result = rename_user(
        store,
        rename_command(user_id, "ReleasedName", version(pool, user_id).await, seed, true),
    )
    .await;
    match result {
        Err(ApplicationError::AdminUser(AdminUserError::OpenObligations { detail })) => detail,
        other => panic!("应因未完结义务被拒绝：{other:?}"),
    }
}

#[tokio::test]
async fn postgres_release_name_ignores_never_activated_contingent_refund() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let (winner, refund) = paid_sale_winner(pool, 9102).await;
    // 每个成交 lot 都留下这样一条或有退款；若计入，成交过的用户将永远不能改名。
    let refund_row: (String, String, bool) = sqlx::query_as(
        "SELECT o.business_state, f.execution_state, f.dormant
         FROM public.settlement_obligations o
         JOIN public.settlement_obligation_fulfillments f ON f.obligation_id = o.id
         WHERE o.id = $1",
    )
    .bind(refund)
    .one(pool, "读取或有退款")
    .await;
    assert_eq!(refund_row, ("contingent".to_owned(), "pending".to_owned(), true));
    assert_eq!(open_work(&store, winner).await, (vec![], vec![]));

    let outcome = rename_user(
        &store,
        rename_command(winner, "ReleasedName", version(pool, winner).await, 1, true),
    )
    .await
    .expect("只剩从未激活的或有退款时可以改名");
    assert_eq!(outcome.after.username, "ReleasedName");
}

#[tokio::test]
async fn postgres_release_name_counts_activated_refund_and_missing_fulfillment() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let (winner, refund) = paid_sale_winner(pool, 9103).await;
    let before = footprint(pool, winner).await;

    // 或有义务没有履约行：仍不是待寄的邮件，不计入。
    sqlx::query("DELETE FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1")
        .bind(refund)
        .run(pool, "删除或有退款的履约行")
        .await;
    assert_eq!(open_work(&store, winner).await, (vec![], vec![]));

    // 退款被激活但还没有履约行：Worker 下一轮领取时会按当前用户名寄出，必须拒绝。
    sqlx::query("UPDATE public.settlement_obligations SET business_state = 'ready' WHERE id = $1")
        .bind(refund)
        .run(pool, "激活退款")
        .await;
    assert_eq!(rejected_detail(&store, pool, winner, 1).await, "结算义务[no_fulfillment=1] 投递[]");

    // 已激活退款的履约行（不带或有未激活标记）同样计入。
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation)
         VALUES ($1, 'pending', 'main', 'send')",
    )
    .bind(refund)
    .run(pool, "写入已激活退款的履约")
    .await;
    assert_eq!(open_work(&store, winner).await, (vec!["pending=1".to_owned()], vec![]));
    assert_eq!(rejected_detail(&store, pool, winner, 2).await, "结算义务[pending=1] 投递[]");
    assert_eq!(footprint(pool, winner).await, before, "拒绝时无半截写入");
}

/// 卖方义务按旧名冻结收件人：释放该名字会把货款改投给随后占用它的玩家。
#[tokio::test]
async fn postgres_release_name_counts_seller_obligation_frozen_on_old_name() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    paid_sale_winner(pool, 9106).await;
    let seller = stable_id(SEED, "seller");
    // 夹具的卖方义务冻结收件人为 "Recovery seller"；匹配不区分大小写。
    seed_user(pool, seller, "RECOVERY SELLER").await;
    let before = footprint(pool, seller).await;

    assert_eq!(rejected_detail(&store, pool, seller, 1).await, "结算义务[pending=1] 投递[]");
    assert_eq!(footprint(pool, seller).await, before, "拒绝时无半截写入");
}

#[tokio::test]
async fn postgres_release_name_with_in_transit_delivery_is_rejected() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let user = stable_id(SEED, "in-transit");
    seed_user(pool, user, "InTransit").await;
    let insert_delivery = async |recipient: &str| {
        let delivery_id = Uuid::new_v4();
        let payload = serde_json::json!({
            "schema_version": 1,
            "operation": "send",
            "world": "main",
            "external_mail_id": delivery_id.to_string(),
            "template": "auction_seller_summary",
            "result_code": "summary",
            "user_key_user_id": null,
            "credits": 0,
            "cod": 0,
            "attachment_ids": [],
            "body": "Frozen body",
        });
        sqlx::query(
            "INSERT INTO public.deliveries
                (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status)
             VALUES ($1, $2, decode(repeat('35', 32), 'hex'), 'seller_summary', $3, $4,
                     $5::jsonb, 'pending')",
        )
        .bind(delivery_id)
        .bind(Uuid::new_v4())
        .bind(format!("seller_summary:{delivery_id}"))
        .bind(recipient)
        .bind(payload.to_string())
        .run(pool, "写入待发送投递")
        .await;
    };

    // 收件人是别人的投递不影响改名门禁。
    insert_delivery("SomeoneElse").await;
    assert_eq!(open_work(&store, user).await, (vec![], vec![]));

    insert_delivery("InTransit").await;
    let before = footprint(pool, user).await;
    assert_eq!(rejected_detail(&store, pool, user, 1).await, "结算义务[] 投递[pending=1]");
    assert_eq!(footprint(pool, user).await, before, "拒绝时无半截写入");
}

async fn payment_fulfillment(pool: &PgPool, payment: Uuid) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT execution_state, last_error_code
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(payment)
    .one(pool, "读取付款履约")
    .await
}

/// 违约买家的成交经 Admin 确认收回后，付款履约按业务收口为 failed 且永不再变；它不是在途的
/// 邮件，不得让该用户永远不能改名。
#[tokio::test]
async fn postgres_release_name_ignores_fulfillment_closed_by_recovery() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let sale = exhausted_sale(pool, "main", 9104).await;
    let winner = winner_of(pool, sale.refund).await;
    assert_eq!(open_work(&store, winner).await.0, vec!["enqueued=1".to_owned()], "确认前仍在途");

    let action = RecoveryConfirmationAction::Reclaimed;
    store
        .confirm_recovery(RecoveryConfirmationCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            recovery_id: SettlementId::from_uuid(sale.recovery_id),
            expected_state_version: sale.state_version,
            action,
            reason: String::new(),
            request_hash: RecoveryConfirmationCommand::legacy_request_hash(
                sale.recovery_id,
                sale.state_version,
                action,
                "",
            )
            .expect("确认请求摘要"),
            request_id: None,
            actor: AuctionLifecycleActor {
                actor_type: AuctionLifecycleActorType::Admin,
                actor_id: "admin".to_owned(),
            },
        })
        .await
        .expect("确认收回");
    assert_eq!(
        payment_fulfillment(pool, sale.payment).await,
        ("failed".to_owned(), Some("recovery_reclaimed".to_owned()))
    );
    assert_eq!(open_work(&store, winner).await, (vec![], vec![]));

    let outcome = rename_user(
        &store,
        rename_command(winner, "ReleasedName", version(pool, winner).await, 1, true),
    )
    .await
    .expect("恢复收口后的买家可以改名");
    assert_eq!(outcome.after.username, "ReleasedName");
}

/// 没有恢复处置事实作证的 failed 仍按未完结拒绝：失败码相同也不放行。
#[tokio::test]
async fn postgres_release_name_counts_failed_fulfillment_without_recovery_closure() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let sale = exhausted_sale(pool, "main", 9105).await;
    let winner = winner_of(pool, sale.refund).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'failed', last_error_code = 'recovery_reclaimed',
             completed_at = clock_timestamp()
         WHERE obligation_id = $1",
    )
    .bind(sale.payment)
    .run(pool, "直接写入没有处置事实的失败履约")
    .await;
    assert_eq!(rejected_detail(&store, pool, winner, 1).await, "结算义务[failed=1] 投递[]");
}
