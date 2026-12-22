//! 审计失败事务的整封接受夹具：由 postgres 目标的收件种子拼成，但只在本独立进程使用。

use auction_storage::{DepositRepository, DepositSettings};
use auction_time::{SecondsFormat, Timestamp};
use sqlx::PgPool;

use super::deposit::support::{
    SESSION, listing_awaiting_deposit, mail_session, observation_and_asset, reservation_claim,
    reservation_issued, users_and_key,
};
use crate::support::doubles::NoCrypto;
use crate::support::query_ext::FetchExt;

pub(super) fn repository(store: auction_storage::DatabaseStore) -> DepositRepository {
    DepositRepository::new(
        store,
        std::sync::Arc::new(NoCrypto),
        DepositSettings::new(
            auction_domain::consignment::FeeBps::new(500).expect("费率"),
            auction_domain::consignment::ListingPrice::new(1).expect("下限"),
            auction_domain::consignment::ListingPrice::new(1_000_000_000).expect("上限"),
            24,
            100,
        ),
    )
}

/// 收件就绪投影与准入开关；验证器版本列表保持为空。
fn readiness() -> String {
    format!(
        "INSERT INTO public.consignment_mail_readiness
            (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
             allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
             checked_at, valid_until, version)
         VALUES ('main', '{SESSION}', 1, decode(repeat('35', 32), 'hex'), 'enforced',
                 ARRAY['FakeSellerOne'], ARRAY[]::text[], true, true, true,
                 clock_timestamp(), timestamptz '2100-01-01T00:00:00Z', 1)
         ON CONFLICT (world_id) DO NOTHING;
         UPDATE public.consignment_lookup_control
         SET admitting = true, enabled_epoch = 1,
             worker_ready_until = clock_timestamp() + interval '1 hour'
         WHERE id = 1;"
    )
}

pub(super) async fn seed(pool: &PgPool) -> Timestamp {
    let expires_at: Timestamp = sqlx::query_scalar("SELECT clock_timestamp() + interval '30 days'")
        .one(pool, "生成相对截止时刻")
        .await;
    let future = expires_at.to_rfc3339_opts(SecondsFormat::Micros, true);
    let sql = users_and_key()
        + &listing_awaiting_deposit().replace("2026-01-02T00:00:00Z", &future)
        + &mail_session()
        + &reservation_issued().replace("2026-01-01T12:00:00Z", &future)
        + &reservation_claim()
        + &observation_and_asset()
        + &readiness();
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(pool).await.expect("写入审计夹具");
    expires_at
}
