//! 单 lot 撤回的寄回义务：校验卖家与世界后交给 `withdrawn_return` 写入。

use auction_application::admin::{AdminLotUpdateCommand, AdminLotUpdateSnapshot};
use auction_application::core::CompetitionTransactionError;
use auction_domain::World;
use auction_time::Timestamp;

use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::mapping::invalid_state;
use crate::database::auction::competition::withdrawn_return::insert_withdrawn_return;

pub(super) async fn insert_withdrawn_return_obligation_inner(
    transaction: &mut PostgresCompetitionTransaction,
    command: &AdminLotUpdateCommand,
    snapshot: &AdminLotUpdateSnapshot,
    now: Timestamp,
) -> Result<(), CompetitionTransactionError> {
    let seller = snapshot.lot.seller.as_deref().ok_or(CompetitionTransactionError::InvalidState)?;
    if !World::is_code(snapshot.world_id.as_str()) {
        return Err(invalid_state("withdrawn-return 世界不在允许集合内"));
    }
    insert_withdrawn_return(
        transaction,
        command.command_id,
        snapshot.lot.auction_id,
        snapshot.lot.id,
        snapshot.lot.equipment_id,
        snapshot.lot.submission_id.map(auction_domain::SubmissionId::as_uuid),
        &snapshot.world_id,
        seller,
        snapshot.policy_version,
        now,
    )
    .await
}
