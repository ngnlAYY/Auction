//! 作废事务的行锁读取、幂等查询、共同准入与持久写（见上级模块说明的不变量与锁序）。

use auction_application::consignment::{
    COMPOSE_DISCARD_VOID_GRACE_SECONDS, ConsignmentError, VOID_ESCALATION_COUNT,
    VOID_RETRY_FLOOR_SECONDS, VoidAttempt, VoidBasis,
};
use auction_domain::SettlementObligationId;
use auction_domain::consignment::dispatch::dispatch_attempt_id;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::session::DepositTransaction;
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::dispatch::claim::defer_backoff_seconds_sql;
use crate::database::consignment::dispatch::round::StoredRound;
use crate::database::consignment::reads::orders::record_order_stage_change_in_tx;
use crate::database::delivery::audit::{
    DeliveryAudit, RELEASE, append as append_delivery_audit, worker_state_metadata,
};
use crate::database::settlement::fulfillment::manual_reconcile_locked_in_transaction;

/// 累计作废到上限时写在履约行上的失败码。
pub(crate) const VOID_LIMIT_CODE: &str = "consignment_dispatch_void_limit";

/// 一次作废事务的输入；`compose_discard` 只由草稿丢弃的同事务入口给出。
pub(super) struct VoidInput<'a> {
    pub(super) command: VoidAttempt,
    pub(super) compose_discard: Option<&'a Value>,
}

/// 作废事实（本次写入或重放）。
pub(super) struct Voided {
    pub(super) attempt_id: Uuid,
    pub(super) escalated: bool,
    pub(super) replayed: bool,
}

/// 锁下读到的投递行。
pub(super) struct LockedDelivery {
    status: String,
    pub(super) lease_token: Option<Uuid>,
    fencing_version: i64,
    attempt_count: i32,
    /// 租约过期已超过草稿丢弃作废的余量。
    pub(super) overdue: bool,
    /// 本 fence 的丢弃围栏已消费。
    pub(super) discard_fenced: bool,
    /// 本 fence 的丢弃观察已记录。
    pub(super) discard_recorded: bool,
}

/// 尝试行与其腿。
pub(super) struct AttemptRow {
    attempt_id: Uuid,
    leg: String,
}

/// 幂等：先按命令、再按 `(投递, fence)` 查已有作废事实。同命令异摘要冲突；已被另一条命令作废返回同一事实。
pub(super) async fn existing_void(
    connection: &mut PgConnection,
    command: &VoidAttempt,
) -> Result<Option<Voided>, WriteError> {
    let fence = i64::try_from(command.attempt.fence)?;
    let by_command = sqlx::query(
        "SELECT attempt_id, delivery_id, fence, request_digest
         FROM public.consignment_dispatch_voids WHERE command_id = $1",
    )
    .bind(command.command_id.as_uuid())
    .fetch_optional(&mut *connection)
    .await?;
    if let Some(row) = by_command {
        let digest: Vec<u8> = row.try_get("request_digest")?;
        let same = digest.as_slice() == command.request_hash.as_bytes().as_slice()
            && row.try_get::<Uuid, _>("delivery_id")? == command.attempt.delivery_id
            && row.try_get::<i64, _>("fence")? == fence;
        if !same {
            return Err(ConsignmentError::CommandIdConflict.into());
        }
    }
    let attempt_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT attempt_id FROM public.consignment_dispatch_voids
         WHERE delivery_id = $1 AND fence = $2",
    )
    .bind(command.attempt.delivery_id)
    .bind(fence)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(attempt_id) = attempt_id else {
        return Ok(None);
    };
    // 作废按 fence 递增发生：不晚于本 fence 的作废行数就是本次作废写入时的累计次数。
    let rank: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_dispatch_voids
         WHERE delivery_id = $1 AND fence <= $2",
    )
    .bind(command.attempt.delivery_id)
    .bind(fence)
    .fetch_one(connection)
    .await?;
    Ok(Some(Voided { attempt_id, escalated: rank >= VOID_ESCALATION_COUNT, replayed: true }))
}

pub(super) async fn lock_delivery(
    connection: &mut PgConnection,
    delivery_id: Uuid,
    fence: i64,
) -> Result<Option<LockedDelivery>, WriteError> {
    let row = sqlx::query(
        "SELECT status, lease_token, fencing_version, attempt_count,
                COALESCE(lease_expires_at <= clock_timestamp() - make_interval(secs => $2), false)
                    AS overdue,
                COALESCE((result_metadata -> 'compose_discard_attempt' ->> 'fencing_version')::bigint
                         = $3, false) AS discard_fenced,
                COALESCE((result_metadata -> 'compose_discard' ->> 'fencing_version')::bigint
                         = $3, false) AS discard_recorded
         FROM public.deliveries WHERE id = $1 FOR UPDATE",
    )
    .bind(delivery_id)
    .bind(COMPOSE_DISCARD_VOID_GRACE_SECONDS as f64)
    .bind(fence)
    .fetch_optional(connection)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(LockedDelivery {
        status: row.try_get("status")?,
        lease_token: row.try_get("lease_token")?,
        fencing_version: row.try_get("fencing_version")?,
        attempt_count: row.try_get("attempt_count")?,
        overdue: row.try_get("overdue")?,
        discard_fenced: row.try_get("discard_fenced")?,
        discard_recorded: row.try_get("discard_recorded")?,
    }))
}

pub(super) async fn load_attempt(
    connection: &mut PgConnection,
    delivery_id: Uuid,
    fence: i64,
) -> Result<Option<AttemptRow>, WriteError> {
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT attempt_id, leg FROM public.consignment_dispatch_attempts
         WHERE delivery_id = $1 AND fence = $2",
    )
    .bind(delivery_id)
    .bind(fence)
    .fetch_optional(connection)
    .await?;
    Ok(row.map(|(attempt_id, leg)| AttemptRow { attempt_id, leg }))
}

/// 锁下读到的履约行版本；不是“`enqueued` 且指向本投递”的履约行返回 `None`。
pub(super) async fn lock_fulfillment(
    connection: &mut PgConnection,
    obligation_id: Uuid,
    delivery_id: Uuid,
) -> Result<Option<i64>, WriteError> {
    let row: Option<(String, Option<Uuid>, i64)> = sqlx::query_as(
        "SELECT execution_state, delivery_id, state_version
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1 FOR UPDATE",
    )
    .bind(obligation_id)
    .fetch_optional(connection)
    .await?;
    Ok(row
        .filter(|(state, linked, _)| state == "enqueued" && *linked == Some(delivery_id))
        .map(|(_, _, state_version)| state_version))
}

/// 该 `(投递, fence)` 是否已有 Sent 绑定。
async fn sent_bound(
    connection: &mut PgConnection,
    delivery_id: Uuid,
    fence: i64,
) -> Result<bool, WriteError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.delivery_sent_bindings
                        WHERE delivery_id = $1 AND fencing_version = $2)",
    )
    .bind(delivery_id)
    .bind(fence)
    .fetch_one(connection)
    .await?)
}

/// 已取齐行锁、通过共同准入之后的作废目标。
pub(super) struct Target<'a> {
    round: &'a StoredRound,
    delivery: &'a LockedDelivery,
    pub(super) attempt_id: Uuid,
    fence: i64,
    fulfillment_version: i64,
}

/// 共同准入的结论。
pub(super) enum Admission {
    /// 可作废的原件腿：尝试 ID 与履约行版本。
    Original { attempt_id: Uuid, fulfillment_version: i64 },
    /// 尝试成立但属于现金腿（或轮带 Credits）：不作废。
    CashLeg,
    /// 尝试、投递或履约行不成立：确定拒绝。
    Refused,
}

impl Admission {
    pub(super) fn into_target<'a>(
        self,
        round: &'a StoredRound,
        delivery: &'a LockedDelivery,
        fence: i64,
    ) -> Option<Target<'a>> {
        match self {
            Self::Original { attempt_id, fulfillment_version } => {
                Some(Target { round, delivery, attempt_id, fence, fulfillment_version })
            }
            Self::CashLeg | Self::Refused => None,
        }
    }
}

/// 两个入口共同的准入（不变量 4、6）：尝试行存在且 ID 相符；投递在该 fence 上仍是 `sending`；该 fence 没有
/// Sent 绑定；原因码是合法固定词；原件腿另要求履约行仍是指向本投递的 `enqueued`。
pub(super) async fn admit(
    connection: &mut PgConnection,
    command: &VoidAttempt,
    round: &StoredRound,
    delivery: &LockedDelivery,
    attempt: Option<AttemptRow>,
    fulfillment: Option<i64>,
) -> Result<Admission, WriteError> {
    let fence = i64::try_from(command.attempt.fence)?;
    let Some(attempt) =
        attempt.filter(|attempt| attempt.attempt_id == dispatch_attempt_id(&command.attempt))
    else {
        return Ok(Admission::Refused);
    };
    if delivery.status != "sending"
        || delivery.fencing_version != fence
        || !valid_basis_code(command.basis_code)
        || sent_bound(connection, command.attempt.delivery_id, fence).await?
    {
        return Ok(Admission::Refused);
    }
    if attempt.leg != "original" || round.credits != 0 {
        return Ok(Admission::CashLeg);
    }
    Ok(match fulfillment {
        Some(fulfillment_version) => {
            Admission::Original { attempt_id: attempt.attempt_id, fulfillment_version }
        }
        None => Admission::Refused,
    })
}

/// 原因码必须是 1–64 字节的小写蛇形固定词（与库内 `c9_void_code_ck` 同口径）。
fn valid_basis_code(code: &str) -> bool {
    let mut bytes = code.bytes();
    code.len() <= 64
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// 作废的全部持久写；返回是否累计到上限转人工。
pub(super) async fn write_void(
    tx: &mut DepositTransaction<'_, '_>,
    command: &VoidAttempt,
    target: &Target<'_>,
    compose_discard: Option<&Value>,
) -> Result<bool, WriteError> {
    let delivery_id = command.attempt.delivery_id;
    let actor_id = match command.basis {
        VoidBasis::ExecutorNoWrite => "consignment-dispatch",
        VoidBasis::ComposeDiscarded => "mailbox-maintenance",
    };
    // 先插作废行、后改投递：库内守卫要求插入时投递仍在该 fence 的 `sending`。
    sqlx::query(
        "INSERT INTO public.consignment_dispatch_voids
            (attempt_id, delivery_id, fence, basis, basis_code, actor_type, actor_id, reason,
             command_id, request_digest, voided_at)
         VALUES ($1, $2, $3, $4, $5, 'worker', $6, NULL, $7, $8, clock_timestamp())",
    )
    .bind(target.attempt_id)
    .bind(delivery_id)
    .bind(target.fence)
    .bind(command.basis.as_str())
    .bind(command.basis_code)
    .bind(actor_id)
    .bind(command.command_id.as_uuid())
    .bind(command.request_hash.as_bytes().as_slice())
    .execute(tx.connection())
    .await?;
    // 退回 `pending` 时连同 `claimed_at`、`sending_at` 一并清空（不变量 6、8）：`pending` 的行形态契约是
    // “不带执行中状态的字段”，Admin 读模型与浏览器解码都按它失败关闭，残留任何一列都会让含该行的列表、
    // 详情与玩家支持汇总读取失败；清空后“行上有发送时间”重新等价于“当前 fence 有未作废的起写”。各次起写
    // 的时刻仍在只追加的 `delivery_send_attempts` 与 `consignment_dispatch_attempts`，不随行列丢失。
    // fence 不变，旧 fence 的任何迟到写都落不到新状态上；`WHERE` 只认当前 fence 的 `sending`，已重新起写、
    // 已成功或已转人工的行零更新并整笔回滚，作废重放在 `existing_void` 提前返回、走不到这里。
    let released = sqlx::query(
        "UPDATE public.deliveries
         SET status = 'pending', lease_token = NULL, lease_expires_at = NULL,
             claimed_at = NULL, sending_at = NULL,
             updated_at = clock_timestamp()
         WHERE id = $1 AND status = 'sending' AND fencing_version = $2",
    )
    .bind(delivery_id)
    .bind(target.fence)
    .execute(tx.connection())
    .await?;
    if released.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_dispatch_void_release"));
    }
    let mut metadata = worker_state_metadata(
        "pending",
        target.fence,
        u32::try_from(target.delivery.attempt_count)?,
        None,
    );
    if let Some(object) = metadata.as_object_mut() {
        object.insert("consignment_void".to_owned(), command.basis.as_str().into());
        object.insert("basis_code".to_owned(), command.basis_code.into());
        object.insert("attempt_id".to_owned(), json!(target.attempt_id));
        if let Some(observation) = compose_discard {
            object.insert("compose_discard".to_owned(), observation.clone());
        }
    }
    let occurred_at = database_now(tx.connection()).await?;
    append_delivery_audit(
        tx.tracked(),
        DeliveryAudit {
            occurred_at,
            actor_type: "worker",
            actor_id,
            action: RELEASE,
            delivery_id,
            request_id: Some(&command.command_id.as_uuid().to_string()),
            source: "worker",
            metadata,
        },
    )
    .await?;
    let escalated = release_fulfillment(tx, command, target).await?;
    // 作废与订单阶段事件、权利刷新同事务（不变量 3）。
    let now = database_now(tx.connection()).await?;
    record_order_stage_change_in_tx(tx.connection(), target.round.key.contract_id, now).await?;
    Ok(escalated)
}

/// 履约行：累计作废未到上限时释放 claim 并写退避（不短于重发下限）；到上限转人工，不再自动重试。
///
/// 累计次数按投递计（含本次），不是连续次数：中间即使重新起写过，也都计入；补寄新轮是新投递。
async fn release_fulfillment(
    tx: &mut DepositTransaction<'_, '_>,
    command: &VoidAttempt,
    target: &Target<'_>,
) -> Result<bool, WriteError> {
    let obligation_id = target.round.key.obligation_id;
    let voids: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_dispatch_voids WHERE delivery_id = $1",
    )
    .bind(command.attempt.delivery_id)
    .fetch_one(tx.connection())
    .await?;
    if voids >= VOID_ESCALATION_COUNT {
        manual_reconcile_locked_in_transaction(
            tx.tracked(),
            SettlementObligationId::from_uuid(obligation_id),
            u64::try_from(target.fulfillment_version)?,
            VOID_LIMIT_CODE,
        )
        .await
        .map_err(|error| {
            tracing::warn!(%error, "寄售派发作废达到上限转人工失败");
            WriteError::from(ConsignmentError::Unavailable)
        })?;
        return Ok(true);
    }
    let released = sqlx::query(concat!(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.settlement_obligation_fulfillments
         SET claim_token = NULL, claimed_at = NULL, claim_expires_at = NULL,
             retry_count = retry_count + 1,
             next_attempt_at = (SELECT at FROM sql_clock)
                 + GREATEST(",
        defer_backoff_seconds_sql!(),
        ", $4::double precision) * interval '1 second',
             last_error_code = $5, state_version = state_version + 1,
             updated_at = (SELECT at FROM sql_clock)
         WHERE obligation_id = $1 AND delivery_id = $2 AND execution_state = 'enqueued'
           AND state_version = $3"
    ))
    .bind(obligation_id)
    .bind(command.attempt.delivery_id)
    .bind(target.fulfillment_version)
    .bind(VOID_RETRY_FLOOR_SECONDS as f64)
    .bind(command.basis_code)
    .execute(tx.connection())
    .await?;
    if released.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_dispatch_void_fulfillment"));
    }
    Ok(false)
}
