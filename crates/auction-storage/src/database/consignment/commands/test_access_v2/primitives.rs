//! 测试入口共用的时间、错误与旧原语夹具。

use auction_time::Timestamp;
use sqlx::Postgres;
use uuid::Uuid;

use super::TestDepositOutcome;
use super::TestDepositReceipt;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::consignment::commands::DepositWriter;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::DepositArbitration;
use crate::database::pool::TrackedTransaction;

pub(super) fn error_text(error: WriteError) -> String {
    format!("{:?}", error.into_application())
}

/// 夹具的期限均以 2026-01-02 为界；合成写入使用界内固定时刻。
pub(super) fn fixture_now() -> Result<Timestamp, WriteError> {
    Timestamp::parse_from_rfc3339("2026-01-01T03:00:00Z")
        .ok()
        .ok_or_else(|| WriteError::invariant("consignment_deposit_fixture_time"))
}

/// 回执带合成事件时先暂存，使 `finish` 能核对事件与回执一致。
pub(super) async fn stage_trigger_event(
    writer: &mut DepositWriter<'_, '_, '_>,
    receipt: &TestDepositReceipt,
    now: Timestamp,
) -> Result<(), WriteError> {
    if let Some((listing, version, from, to, kind, reason)) = receipt.trigger_event() {
        writer.stage_synthetic_event(listing, version, from, to, kind, reason, now).await?;
    }
    Ok(())
}

/// 仲裁后回放原回执，或以固定时刻写入首次回执。
pub(super) async fn submit_or_replay(
    arbitration: DepositArbitration<'_, '_, '_>,
    receipt: &TestDepositReceipt,
) -> Result<TestDepositOutcome, WriteError> {
    match arbitration {
        DepositArbitration::Replay(stored) => Ok(TestDepositOutcome::Replay(stored.into())),
        DepositArbitration::First(mut writer) => {
            let now = fixture_now()?;
            stage_trigger_event(&mut writer, receipt, now).await?;
            let stored = writer.finish(receipt.clone(), now).await?;
            Ok(TestDepositOutcome::First(stored.into()))
        }
    }
}

pub(super) async fn tracked_marker(
    transaction: &mut TrackedTransaction<'_, Postgres>,
    marker: Uuid,
) -> Result<(), WriteError> {
    insert_audit(
        &mut **transaction,
        AuditRow {
            id: marker,
            occurred_at: AuditTime::TransactionDefault,
            actor_type: "system",
            actor_id: "deposit-test",
            action: "test.consignment_deposit_tracked",
            entity_type: "consignment_command",
            entity_id: &marker.to_string(),
            result: "success",
            request_id: None,
            source: "system",
            metadata: serde_json::json!({}),
        },
    )
    .await?;
    Ok(())
}
