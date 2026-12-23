//! 迁移 000175 的约束：派发授权来源的三种合法形态、非法组合失败关闭、释放事实只追加与运行账号权限。

use auction_application::delivery::DeliveryUnsentReleasePort;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    dispatch, failed_payout, not_started, release_command, seed_mail_session, seed_strict_account,
};
use crate::support::TestDatabase;
use crate::support::fixtures::runtime_table_privileges;
use crate::support::query_ext::FetchExt;

/// 以维护账号插入一条派发历史行，返回失败时的 SQLSTATE。
async fn insert_dispatch(
    pool: &PgPool,
    obligation: Uuid,
    dispatch_no: i32,
    authorized_by: Option<Uuid>,
    authorized_by_release: Option<Uuid>,
) -> Option<String> {
    sqlx::query(
        "INSERT INTO public.settlement_fulfillment_dispatches
            (obligation_id, dispatch_no, delivery_id, authorized_by, authorized_by_release,
             recorded_at)
         VALUES ($1, $2, $3, $4, $5, now())",
    )
    .bind(obligation)
    .bind(dispatch_no)
    .bind(Uuid::new_v4())
    .bind(authorized_by)
    .bind(authorized_by_release)
    .execute(pool)
    .await
    .err()
    .and_then(|error| {
        error.as_database_error().and_then(|error| error.code().map(std::borrow::Cow::into_owned))
    })
}

/// 首寄无授权、释放授权的补寄都由生产路径写入成功；首寄带来源、补寄无来源、两种来源并存被 CHECK
/// 拒绝，释放来源与义务或编号不符被复合外键拒绝。
#[tokio::test]
async fn postgres_unsent_release_dispatch_authorization_sources_are_exclusive() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let failed = failed_payout(&store, &session, 1, not_started(), false).await;
    let command = release_command(failed.delivery, failed.fencing);
    store.release_unsent(command.clone()).await.expect("释放");
    let (resend, _claim) = dispatch(&store, failed.payout.obligation).await;
    let rows: Vec<(i32, Uuid, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "SELECT dispatch_no, delivery_id, authorized_by, authorized_by_release
         FROM public.settlement_fulfillment_dispatches WHERE obligation_id = $1
         ORDER BY dispatch_no",
    )
    .bind(failed.payout.obligation)
    .all(pool, "读取派发历史")
    .await;
    assert_eq!(
        rows,
        vec![(1, failed.delivery, None, None), (2, resend, None, Some(command.command_id))]
    );

    let owner_pool = owner.postgres_pool();
    let obligation = failed.payout.obligation;
    let other = Uuid::new_v4();
    for (dispatch_no, by_return, by_release, label) in [
        (1, None, Some(other), "首寄带释放来源"),
        (1, Some(other), None, "首寄带退件来源"),
        (3, None, None, "补寄没有来源"),
        (3, Some(other), Some(other), "补寄两种来源并存"),
    ] {
        assert_eq!(
            insert_dispatch(owner_pool, Uuid::new_v4(), dispatch_no, by_return, by_release)
                .await
                .as_deref(),
            Some("23514"),
            "{label}应被 CHECK 拒绝"
        );
    }
    // 释放事实只授权它登记的 (义务, 编号)：换编号引用同一释放事实被外键或唯一约束拒绝。
    let mismatched =
        insert_dispatch(owner_pool, obligation, 3, None, Some(command.command_id)).await;
    assert!(
        matches!(mismatched.as_deref(), Some("23503" | "23505")),
        "释放来源与派发编号不符应被拒绝：{mismatched:?}"
    );
}

/// 释放事实只追加：维护账号也不能改写或删除；运行账号只有 SELECT 与 INSERT。
#[tokio::test]
async fn postgres_unsent_release_facts_are_append_only_for_runtime() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    seed_strict_account(pool).await;
    let failed = failed_payout(&store, &session, 1, not_started(), false).await;
    store.release_unsent(release_command(failed.delivery, failed.fencing)).await.expect("释放");

    assert_eq!(
        runtime_table_privileges(pool, "settlement_unsent_releases").await,
        (true, true, false, false, false, false, false),
        "运行账号只有 SELECT 与 INSERT"
    );
    for statement in [
        "UPDATE public.settlement_unsent_releases SET reason = 'rewritten'",
        "DELETE FROM public.settlement_unsent_releases",
        "TRUNCATE public.settlement_unsent_releases",
    ] {
        assert!(
            sqlx::query(statement).execute(owner.postgres_pool()).await.is_err(),
            "释放事实只追加：{statement}"
        );
    }
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM public.settlement_unsent_releases")
        .one(pool, "读取释放事实")
        .await;
    assert_eq!(facts, 1);
}
