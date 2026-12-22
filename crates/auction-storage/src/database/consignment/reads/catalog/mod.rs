//! 公开读端口：登记就绪与免登录登记原决定，以及 v2 目录的名称条件与公开可见谓词；
//! v2 目录、详情与购买能力门见 `v2`。

pub(super) mod v2;

use auction_application::consignment::{
    AnonymousRegistrationReceipt, ConsignmentFuture, ListingNameQuery,
    ListingRegistrationAvailability, PublicListingRead, RegistrationReplayCrypto,
};
use auction_domain::CommandId;
use sqlx::{Postgres, QueryBuilder};

use crate::database::DatabaseStore;
use crate::database::consignment::reads::{availability, private};
use crate::database::like_patterns::contains_patterns;

/// 公开 v2 可见性的状态与有效态部分，需要别名 `l`、`s`、`c`、`pos`；调用方另须保证当前快照确属
/// 本挂单。`available` 另要求代管 position 与处分代，缺失时整行不可见（失败关闭）。
macro_rules! publicly_listed {
    ($as_of:literal) => {
        concat!(
            "l.state IN ('displayed', 'awaiting_deposit', 'available')
              AND (l.state <> 'available'
                   OR (l.mode = 'consigned' AND pos.state = 'in_custody'
                       AND pos.current_generation IS NOT NULL))
              AND ",
            listing_sql!(effective_active, $as_of)
        )
    };
}
pub(in crate::database::consignment) use publicly_listed;

/// v2 目录的名称条件：每个片段都须落在同一字段，即名称全部命中或别名全部命中，
/// 不跨字段拼凑；片段按字面包含匹配。
pub(super) fn name_filter(sql: &mut QueryBuilder<Postgres>, name: &ListingNameQuery) {
    let patterns = contains_patterns(name.terms());
    sql.push(" AND (p.name ILIKE ALL(")
        .push_bind(patterns.clone())
        .push(") OR p.alt_name ILIKE ALL(")
        .push_bind(patterns)
        .push("))");
}

impl PublicListingRead for DatabaseStore {
    fn registration_availability<'a>(
        &'a self,
        replay_crypto: &'a dyn RegistrationReplayCrypto,
    ) -> ConsignmentFuture<'a, ListingRegistrationAvailability> {
        Box::pin(availability::registration(self, replay_crypto))
    }

    fn anonymous_command(
        &self,
        command_id: CommandId,
    ) -> ConsignmentFuture<'_, Option<AnonymousRegistrationReceipt>> {
        Box::pin(private::anonymous_registration(self, command_id))
    }
}
