//! 寄售存量探针的恢复待办：挂单已终态、只剩未处置的退件消费或到期未提醒的
//! 已售合同时，探针仍为真（关闭寄售时 Worker 仍须收口），但不算需要邮件能力的存量
//! （未装配邮件时 Worker 照常启动，由恢复循环收口）。
//!
//! 只测核心规则：安全边界（存量判定失败关闭，不把恢复待办当作空库）。

use std::sync::Arc;

use auction_application::consignment::{PaymentReminderService, PaymentReminderStore};

use super::super::contracts::fixture::CONTRACT;
use super::super::deposit::support::succeeds;
use super::super::ledger136::fixture::{original_dispatch_sql, seed_purchased};
use super::super::ledger136::purchase::buyer_claimed_original_sql;
use super::fixture::{Rts, seed_consumed, take_delivery};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

/// 让寄售处置投递以失败收口（处置工作这一项不再是存量）。退件接管的 Take 投递不在其列：它由
/// 消费事务自己收口为 `succeeded`，夹具不替它收。
const CLOSE_DISPOSITION_DELIVERIES: &str = "UPDATE public.deliveries
     SET status = 'failed', completed_at = clock_timestamp(), failure_code = 'fake_closed_work',
         lease_token = NULL, lease_expires_at = NULL
     WHERE id IN (SELECT delivery_id FROM public.mail_disposition_work)
       AND id NOT IN (SELECT take_delivery_id FROM public.consignment_return_intakes)
       AND status NOT IN ('succeeded', 'failed', 'manual_reconcile');";

/// 已消费的现金退款腿尚未处置，挂单、position 与处置投递都已终结、提醒已作决定：探针为真。
///
/// 挂单与 position 经真实写序终结（原件腿首派后买家确领原件）；该合同的到期提醒由提醒写端作出唯一决定。
#[tokio::test]
async fn postgres_consignment_lookup_probe_counts_unresolved_return_consumption() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    let (receipt, _) = seed_consumed(pool, &store, Rts { n: 1 }).await;
    // 已消费的退件 Take 投递已由消费收口，不再是需要邮件能力的存量（下面的邮件存量探测为假
    // 即依赖这一点：夹具不替它收口）。
    let take_status: String =
        sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
            .bind(take_delivery(pool, &receipt).await)
            .one(pool, "Take 投递状态")
            .await;
    assert_eq!(take_status, "succeeded");
    succeeds(pool, &(original_dispatch_sql() + &buyer_claimed_original_sql())).await;
    assert!(store.has_consignment_mail_work().await.expect("探针"), "未收口的处置投递需要邮件");
    succeeds(pool, CLOSE_DISPOSITION_DELIVERIES).await;
    let reminders: Arc<dyn PaymentReminderStore> = store.clone();
    PaymentReminderService::new(reminders)
        .remind(CONTRACT.parse().expect("合同 ID"))
        .await
        .expect("提醒决定");
    assert!(store.has_consignment_work().await.expect("探针"), "未处置的退件消费是存量");
    assert!(!store.has_consignment_mail_work().await.expect("探针"), "退件消费只需数据库");
}

/// 已售合同付款期限已过、首派已证寄出、尚无提醒，挂单与 position 已经真实写序终结：探针为真。
#[tokio::test]
async fn postgres_consignment_lookup_probe_counts_due_payment_reminder() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_purchased(pool).await;
    succeeds(pool, &(original_dispatch_sql() + &buyer_claimed_original_sql())).await;
    succeeds(pool, CLOSE_DISPOSITION_DELIVERIES).await;
    assert!(store.has_consignment_work().await.expect("探针"), "到期未提醒的已售合同是存量");
    assert!(!store.has_consignment_mail_work().await.expect("探针"), "付款提醒只需数据库");
}
