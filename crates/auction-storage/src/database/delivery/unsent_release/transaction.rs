//! 释放事务：资金占用恢复、旧投递退役、履约重置、释放事实、审计与处置在同一事务内写入。

use auction_application::delivery::{
    DeliveryAdminError, UNSENT_RELEASE_FAILURE_CODE, UNSENT_RELEASE_PROOF_TIER,
    UNSENT_RELEASE_RESOLUTION, UnsentReleaseBlocker, UnsentReleaseCommand, UnsentReleaseResult,
};
use auction_application::settlement::FundingMutation;
use auction_time::Timestamp;
use serde_json::json;
use sqlx::{Postgres, Row};

use crate::database::TrackedTransaction as Transaction;
use crate::database::accounts::credentials::lock_mail_runtime_generation_row;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::delivery::disposition::{DeliveryDispositionFact, append};
use crate::database::delivery::manual_command::ManualCommandError as Error;
use crate::database::delivery::scheduler::attempts;
use crate::database::delivery::unsent_release::snapshot;
use crate::database::settlement::fulfillment::reset_for_redispatch;
use crate::database::settlement::funding;

/// 已提交的同 ID 命令按原摘要重放原结果；异参拒绝，不重新判断资格（不变量 1）。
pub(super) async fn replay(
    tx: &mut Transaction<'_, Postgres>,
    command: &UnsentReleaseCommand,
) -> Result<Option<UnsentReleaseResult>, Error> {
    let row = sqlx::query(
        "SELECT request_digest,result FROM public.settlement_unsent_releases WHERE command_id=$1",
    )
    .bind(command.command_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    if row.try_get::<Vec<u8>, _>("request_digest")?
        != command.request_digest().map_err(Error::Application)?
    {
        return Err(Error::Rejected);
    }
    let mut result: UnsentReleaseResult = serde_json::from_value(row.try_get("result")?)?;
    result.replayed = true;
    Ok(Some(result))
}

pub(super) async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    command: &UnsentReleaseCommand,
) -> Result<UnsentReleaseResult, Error> {
    // 同一 Serializable 快照先区分旧 fence 与不存在；锁序与写入围栏照常复核（不变量 2、6）。
    let current_fencing_version: i64 =
        sqlx::query_scalar("SELECT fencing_version FROM public.deliveries WHERE id=$1")
            .bind(command.delivery_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Rejected)?;
    if current_fencing_version != command.expected_fencing_version {
        return Err(Error::Application(DeliveryAdminError::Stale.into()));
    }
    // 与人工 Sent 确认同一锁序：generation→world→funding→业务→credential→delivery。Sent 恢复、
    // 退件建案与投递 Worker 的结果回写都落在这条锁序上，与释放互斥。
    lock_mail_runtime_generation_row(tx).await?;
    funding::lock_funding_worlds(tx).await?;
    let account = funding::lock_funded_delivery_account(tx, command.delivery_id)
        .await?
        .ok_or(Error::Rejected)?;
    funding::lock_liabilities_before_credentials(tx).await?;
    // 释放不使用凭据；只为不偏离既有锁序而锁定冻结尝试引用的凭据行，其状态不参与准入。
    if let Some((_, Some(expectation))) =
        attempts::load_current(tx, command.delivery_id, command.expected_fencing_version).await?
    {
        attempts::lock_credential(tx, &expectation).await?;
    }
    funding::lock_liabilities_after_credentials(tx).await?;
    let snapshot = snapshot::load(tx, command.delivery_id).await?.ok_or(Error::Rejected)?;
    let admission = snapshot.admission.evaluate(Some(command.expected_fencing_version));
    let Some(target) = admission.target else {
        tracing::warn!(
            delivery_id = %command.delivery_id,
            blockers = ?admission
                .blockers
                .iter()
                .map(|blocker| blocker.as_str())
                .collect::<Vec<_>>(),
            "资金占用释放未通过准入"
        );
        return Err(if admission.blockers.contains(&UnsentReleaseBlocker::StaleFencingVersion) {
            Error::Application(DeliveryAdminError::Stale.into())
        } else {
            Error::Rejected
        });
    };
    if account.uid() != target.uid {
        return Err(Error::Rejected);
    }
    let digest = command.request_digest().map_err(Error::Application)?;
    // 不变量 3：状态分录 release、命令账本与账户版本由资金 owner 同事务写入；分配不是原额 unknown
    // 占用时以冲突失败关闭。
    funding::release_funded_delivery(
        tx,
        &account,
        &FundingMutation { command_id: command.command_id, request_digest: digest },
        command.delivery_id,
        target.allocation_id,
        target.amount,
    )
    .await?;
    // 旧投递提升 fence 退役：此后任何持旧 fence 的回写、Admin 动作或人工确认都失配（不变量 6）。
    // 原失败元数据保留，只追加处置标记（不变量 8）。
    let retired_fencing_version: Option<i64> = sqlx::query_scalar(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.deliveries SET failure_code=$3, fencing_version=fencing_version+1,
             updated_at=(SELECT at FROM sql_clock),
             result_metadata=result_metadata || $4::jsonb
         WHERE id=$1 AND fencing_version=$2 AND status='failed'
           AND lease_token IS NULL AND lease_expires_at IS NULL AND external_reference IS NULL
         RETURNING fencing_version",
    )
    .bind(command.delivery_id)
    .bind(command.expected_fencing_version)
    .bind(UNSENT_RELEASE_FAILURE_CODE)
    .bind(json!({
        "resolution": UNSENT_RELEASE_RESOLUTION,
        "release_command_id": command.command_id,
    }))
    .fetch_optional(&mut **tx)
    .await?;
    let retired_fencing_version = retired_fencing_version.ok_or(Error::Rejected)?;
    let released_dispatch_no = reset_for_redispatch(
        tx,
        target.obligation_id,
        target.fulfillment_state_version,
        command.delivery_id,
        target.dispatch_no,
        Timestamp::now(),
    )
    .await?
    .ok_or(Error::Rejected)?;
    let result = UnsentReleaseResult {
        command_id: command.command_id,
        delivery_id: command.delivery_id,
        obligation_id: target.obligation_id,
        allocation_id: target.allocation_id,
        amount: target.amount,
        retired_fencing_version,
        released_dispatch_no,
        replayed: false,
    };
    // 释放事实只追加，并作为新派发编号的唯一授权来源；履约准备事务按它登记派发历史。
    sqlx::query(
        "INSERT INTO public.settlement_unsent_releases(command_id,delivery_id,obligation_id,uid,
            allocation_id,amount,proof_tier,released_dispatch_no,request_digest,actor,reason,
            original_snapshot,result)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
    )
    .bind(command.command_id)
    .bind(command.delivery_id)
    .bind(target.obligation_id)
    .bind(&target.uid)
    .bind(target.allocation_id)
    .bind(target.amount)
    .bind(UNSENT_RELEASE_PROOF_TIER)
    .bind(released_dispatch_no)
    .bind(digest.as_slice())
    .bind(&command.actor)
    .bind(&command.reason)
    .bind(&snapshot.data)
    .bind(serde_json::to_value(&result)?)
    .execute(&mut **tx)
    .await?;
    let cli = command.operator_identity.is_some();
    insert_audit(
        tx,
        AuditRow {
            id: command.command_id,
            occurred_at: AuditTime::Clock,
            actor_type: "admin",
            actor_id: &command.actor,
            action: "delivery.funding_released_unsent",
            entity_type: "delivery",
            entity_id: &command.delivery_id.to_string(),
            result: "success",
            request_id: None,
            source: if cli { "cli" } else { "admin" },
            metadata: auction_application::core::cli_audit_metadata(
                command.operator_identity.as_ref(),
                json!({
                    "command_id": command.command_id,
                    "request_digest": digest,
                    "fencing_version": command.expected_fencing_version,
                    "retired_fencing_version": retired_fencing_version,
                    "proof_tier": UNSENT_RELEASE_PROOF_TIER,
                    "obligation_id": target.obligation_id,
                    "funding_allocation_id": target.allocation_id,
                    "amount": target.amount,
                    "released_dispatch_no": released_dispatch_no,
                    "executor": "auction-cli",
                    "reason": command.reason,
                }),
            ),
        },
    )
    .await?;
    // 统一处置事实落在退役后的 fence 上：读侧按当前 fence 匹配，旧失败不再作为待处理项。
    append(
        tx,
        DeliveryDispositionFact {
            delivery_id: command.delivery_id,
            fencing_version: retired_fencing_version,
            kind: auction_domain::DeliveryDispositionKind::OperatorAcknowledged,
            source: auction_domain::DeliveryDispositionSource {
                audit_id: Some(command.command_id),
                ..Default::default()
            },
            actor_source: if cli {
                auction_domain::DeliveryDispositionActorSource::Cli
            } else {
                auction_domain::DeliveryDispositionActorSource::Admin
            },
            actor_id: &command.actor,
            reason: Some(&command.reason),
            reason_code: Some(UNSENT_RELEASE_FAILURE_CODE),
            detail: Some(&json!({
                "proof_tier": UNSENT_RELEASE_PROOF_TIER,
                "release_command_id": command.command_id,
                "released_dispatch_no": released_dispatch_no,
            })),
            command_id: Some(command.command_id),
            request_digest: Some(digest),
        },
    )
    .await?;
    Ok(result)
}
