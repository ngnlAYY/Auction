//! 公开读端口：登记就绪与免登录登记原决定，以及 v2 目录共用的名称条件。

use auction_application::consignment::{
    AnonymousRegistrationReceipt, ConsignmentFuture, ListingNameQuery,
    ListingRegistrationAvailability, PublicListingRead, RegistrationReplayCrypto,
};
use auction_domain::CommandId;
use sqlx::{Postgres, QueryBuilder};

use crate::database::DatabaseStore;
use crate::database::consignment::reads::{availability, private};
use crate::database::like_patterns::contains_patterns;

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
