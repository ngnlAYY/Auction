//! 投递台对不存在的投递执行重试类动作：返回 NotFound 而不是 Unavailable，且不写命令账本。

use std::assert_matches;

use auction_application::core::ApplicationError;
use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminError, DeliveryAdminPort,
};
use uuid::Uuid;

use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

/// `retry_failed` 与 `reconcile(retry)` 都会先取恢复重试 scope 锁；投递不存在时仍须是 NotFound。
#[tokio::test]
async fn postgres_retry_actions_on_missing_delivery_are_not_found() {
    let (_database, store) = TestDatabase::runtime().await;
    for action in [DeliveryAdminAction::RetryFailed, DeliveryAdminAction::ReconcileRetry] {
        let delivery_id = Uuid::new_v4();
        let command = DeliveryAdminCommand {
            command_id: Uuid::new_v4(),
            delivery_id,
            expected_fencing_version: 1,
            action,
            actor_id: "admin".to_owned(),
            request_id: None,
            request_hash: action.request_hash(delivery_id, 1, None, None, "admin"),
            external_reference: None,
            failure_code: None,
        };
        assert_matches!(
            store.execute(command.clone()).await,
            Err(ApplicationError::DeliveryAdmin(DeliveryAdminError::NotFound))
        );
        let ledger_entries: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.delivery_admin_commands WHERE command_id = $1",
        )
        .bind(command.command_id)
        .one(store.postgres_pool(), "读取命令账本")
        .await;
        assert_eq!(ledger_entries, 0, "NotFound 不得写命令账本");
    }
}
