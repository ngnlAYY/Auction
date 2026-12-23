//! 订单复核的待核对项：已起写、无终局证据的派发尝试与 Take，以及完成时对领取快照的终局核对。
//!
//! 终局证据的判据与 000137 ⑳ 的结果守卫 `c7_guard_order_recheck_result` 一致：派发尝试以
//! `delivery_sent_bindings` 的 Sent 绑定为终局，Take 以结论性证明（`take_proven`、`return_proven`）为终局；
//! `evidence_quarantined` 不是终局。这里只读，不写任何证据或起写事实（不变量 4）。
//!
//! 已作废的派发尝试（`consignment_dispatch_voids`）不是待核对项：它与同一投递的重发共用同一份冻结 Send
//! 身份，按它的 `sending_at` 去查 Sent 会把重发的那封信错配给旧尝试。自动只读补证的候选另加两道门：
//! 只列投递当前围栏上、租约已过的 `sending` 尝试；早于作废表迁移登记时刻起写的存量尝试不列入
//! （对存量行不启用会推进资金占用的自动动作，登记行缺失时比较为 NULL、候选为空）。

use auction_application::consignment::{RecheckDispatchAttempt, RecheckReturnTake};
use auction_application::delivery::{DeliverySendCredentialBinding, DeliverySendExpectation};
use auction_domain::World;
use auction_domain::consignment::OriginalMailKey;
use auction_domain::consignment::returns::ReturnLeg;
use auction_time::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::dispatch::DISPATCH_VOID_SCHEMA_VERSION;
use crate::database::mail::originals::invariant_decoding;

/// 派发尝试待核对项的投影与连接：尝试、所属轮与起写冻结的 Send 事实。
macro_rules! dispatch_attempt_projection {
    () => {
        "SELECT attempt.attempt_id, attempt.delivery_id, attempt.fence, attempt.obligation_id,
                attempt.round, attempt.leg, attempt.started_at, round_row.round_id,
                round_row.bot_uid, round_row.world_id, send.sending_at, send.expectation
         FROM public.consignment_dispatch_attempts AS attempt
         JOIN public.consignment_dispatch_rounds AS round_row
           ON round_row.contract_id = attempt.contract_id
          AND round_row.obligation_id = attempt.obligation_id
          AND round_row.round = attempt.round
          AND round_row.delivery_id = attempt.delivery_id
         JOIN public.delivery_send_attempts AS send
           ON send.delivery_id = attempt.delivery_id AND send.fencing_version = attempt.fence "
    };
}

/// 尝试既没有 Sent 绑定、也没有被作废。
macro_rules! attempt_unbound_and_live {
    () => {
        "NOT EXISTS (
               SELECT 1 FROM public.delivery_sent_bindings AS sent
               WHERE sent.delivery_id = attempt.delivery_id
                 AND sent.fencing_version = attempt.fence)
           AND NOT EXISTS (
               SELECT 1 FROM public.consignment_dispatch_voids AS void
               WHERE void.delivery_id = attempt.delivery_id AND void.fence = attempt.fence) "
    };
}

/// 存量闸门：作废表迁移在 `schema_migration_compatibility` 的登记时刻；参数是迁移版本。
macro_rules! void_gate_recorded_at {
    ($version:literal) => {
        concat!(
            "(SELECT gate.recorded_at FROM public.schema_migration_compatibility AS gate
              WHERE gate.version = ",
            $version,
            ")"
        )
    };
}

/// 合同上已起写、没有 Sent 绑定且未作废的派发尝试，按起写时刻排序。
pub(super) async fn pending_dispatch_attempts(
    connection: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Vec<RecheckDispatchAttempt>, WriteError> {
    let rows = sqlx::query(concat!(
        dispatch_attempt_projection!(),
        "WHERE attempt.contract_id = $1 AND ",
        attempt_unbound_and_live!(),
        "ORDER BY attempt.started_at, attempt.attempt_id",
    ))
    .bind(contract_id)
    .fetch_all(connection)
    .await?;
    rows.iter().map(dispatch_attempt).collect()
}

/// 自动只读补证的候选（见模块说明）：全库按 `(started_at, attempt_id)` 升序、游标之后的至多 `limit` 条。
///
/// 投递租约已过才列入：执行器仍持租约时由它自己在发后证明里补记，不与在途的发送抢读 Sent 箱。
pub(super) async fn unbound_dispatch_attempts(
    connection: &mut PgConnection,
    after: Option<(Timestamp, Uuid)>,
    limit: i64,
) -> Result<Vec<RecheckDispatchAttempt>, WriteError> {
    let (after_started_at, after_attempt_id) = after.unzip();
    let rows = sqlx::query(concat!(
        dispatch_attempt_projection!(),
        "JOIN public.deliveries AS delivery ON delivery.id = attempt.delivery_id
         WHERE delivery.status = 'sending' AND delivery.fencing_version = attempt.fence
           AND delivery.lease_expires_at <= clock_timestamp()
           AND ",
        attempt_unbound_and_live!(),
        "  AND attempt.started_at >= ",
        void_gate_recorded_at!("$1"),
        "  AND ($2::timestamptz IS NULL
                OR (attempt.started_at, attempt.attempt_id) > ($2::timestamptz, $3::uuid))
         ORDER BY attempt.started_at, attempt.attempt_id
         LIMIT $4",
    ))
    .bind(DISPATCH_VOID_SCHEMA_VERSION)
    .bind(after_started_at)
    .bind(after_attempt_id)
    .bind(limit)
    .fetch_all(connection)
    .await?;
    rows.iter().map(dispatch_attempt).collect()
}

/// 被存量闸门挡在自动补证之外的尝试条数：停在 `sending`、无 Sent 绑定、早于闸门起写。
pub(super) async fn legacy_unbound_dispatch_count(
    connection: &mut PgConnection,
) -> Result<i64, WriteError> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT count(*)
         FROM public.consignment_dispatch_attempts AS attempt
         JOIN public.deliveries AS delivery ON delivery.id = attempt.delivery_id
         WHERE delivery.status = 'sending' AND delivery.fencing_version = attempt.fence
           AND NOT EXISTS (
               SELECT 1 FROM public.delivery_sent_bindings AS sent
               WHERE sent.delivery_id = attempt.delivery_id
                 AND sent.fencing_version = attempt.fence)
           AND attempt.started_at < ",
        void_gate_recorded_at!("$1"),
    ))
    .bind(DISPATCH_VOID_SCHEMA_VERSION)
    .fetch_one(connection)
    .await?)
}

fn dispatch_attempt(row: &PgRow) -> Result<RecheckDispatchAttempt, WriteError> {
    let world = World::from_name(row.try_get::<&str, _>("world_id")?)
        .ok_or_else(|| WriteError::invariant("consignment_recheck_world"))?;
    // 冻结 Send 身份由起写事务写入；形状不符说明事实被改坏，失败关闭而不是猜测核对目标。
    let expectation: DeliverySendExpectation = serde_json::from_value(row.try_get("expectation")?)
        .map_err(invariant_decoding("consignment_recheck_expectation"))?;
    Ok(RecheckDispatchAttempt {
        attempt_id: row.try_get("attempt_id")?,
        round_id: row.try_get("round_id")?,
        obligation_id: row.try_get("obligation_id")?,
        round: u32::try_from(row.try_get::<i32, _>("round")?)?,
        leg: row.try_get("leg")?,
        delivery_id: row.try_get("delivery_id")?,
        fence: u64::try_from(row.try_get::<i64, _>("fence")?)?,
        bot_uid: row.try_get("bot_uid")?,
        world,
        expectation,
        sending_at: row.try_get("sending_at")?,
        started_at: row.try_get("started_at")?,
    })
}

/// 合同上已起写、没有结论性证明的 Take（只看退件接管建立的唯一 Take 工作），按起写时刻排序。
pub(super) async fn pending_return_takes(
    connection: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Vec<RecheckReturnTake>, WriteError> {
    let rows = sqlx::query(
        "SELECT intake.id AS intake_id, intake.decision_id, intake.leg, intake.bot_uid,
                intake.world_id, intake.external_mid, started.work_id, started.delivery_id,
                started.attempt_id, started.fence, started.started_at, attempt.credential_id,
                attempt.credential_version, attempt.runtime_generation, attempt.session_id,
                attempt.expected_digest, work.manifest_digest
         FROM public.consignment_return_intakes AS intake
         JOIN public.mail_disposition_write_starts AS started
           ON started.work_id = intake.take_work_id
          AND started.delivery_id = intake.take_delivery_id
         JOIN public.mail_disposition_attempts AS attempt
           ON attempt.id = started.attempt_id AND attempt.work_id = started.work_id
          AND attempt.fence = started.fence
         JOIN public.mail_disposition_work AS work ON work.id = started.work_id
         WHERE intake.contract_id = $1
           AND NOT EXISTS (
               SELECT 1 FROM public.mail_disposition_proofs AS proof
               WHERE proof.work_id = started.work_id
                 AND proof.conclusion IN ('take_proven', 'return_proven'))
         ORDER BY started.started_at, started.work_id",
    )
    .bind(contract_id)
    .fetch_all(connection)
    .await?;
    rows.iter().map(return_take).collect()
}

fn digest(row: &PgRow, column: &'static str) -> Result<[u8; 32], WriteError> {
    <[u8; 32]>::try_from(row.try_get::<&[u8], _>(column)?)
        .map_err(invariant_decoding("consignment_recheck_digest"))
}

fn return_take(row: &PgRow) -> Result<RecheckReturnTake, WriteError> {
    let world = World::from_name(row.try_get::<&str, _>("world_id")?)
        .ok_or_else(|| WriteError::invariant("consignment_recheck_world"))?;
    let mail_key = OriginalMailKey::new(
        row.try_get::<&str, _>("bot_uid")?,
        world,
        row.try_get::<&str, _>("external_mid")?,
    )
    .map_err(invariant_decoding("consignment_recheck_mail_key"))?;
    let leg = ReturnLeg::parse(row.try_get::<&str, _>("leg")?)
        .map_err(invariant_decoding("consignment_recheck_leg"))?;
    Ok(RecheckReturnTake {
        intake_id: row.try_get("intake_id")?,
        decision_id: row.try_get("decision_id")?,
        leg,
        mail_key,
        work_id: row.try_get("work_id")?,
        delivery_id: row.try_get("delivery_id")?,
        attempt_id: row.try_get("attempt_id")?,
        fence: u64::try_from(row.try_get::<i64, _>("fence")?)?,
        credential: DeliverySendCredentialBinding {
            credential_id: row.try_get("credential_id")?,
            credential_version: row.try_get("credential_version")?,
            runtime_generation: row.try_get("runtime_generation")?,
        },
        session_id: row.try_get("session_id")?,
        expected_digest: digest(row, "expected_digest")?,
        manifest_digest: digest(row, "manifest_digest")?,
        started_at: row.try_get("started_at")?,
    })
}

/// 领取快照里是否仍有一项没有终局证据；判据与结果守卫逐字同义。
///
/// 这里不加“未作废”：须与库内守卫 `c7_guard_order_recheck_result` 同义。新领取的快照已不含作废尝试；
/// 领取之后才被作废的尝试只会让那一次复核落成 `still_unknown`，不改任何事实。
pub(super) async fn snapshot_has_open_items(
    connection: &mut PgConnection,
    dispatch_attempts: &[Uuid],
    take_works: &[Uuid],
) -> Result<bool, WriteError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
                    SELECT 1 FROM public.consignment_dispatch_attempts AS attempt
                    WHERE attempt.attempt_id = ANY ($1)
                      AND NOT EXISTS (
                          SELECT 1 FROM public.delivery_sent_bindings AS sent
                          WHERE sent.delivery_id = attempt.delivery_id
                            AND sent.fencing_version = attempt.fence))
                OR EXISTS (
                    SELECT 1 FROM unnest($2::uuid[]) AS item(take_work_id)
                    WHERE NOT EXISTS (
                        SELECT 1 FROM public.mail_disposition_proofs AS proof
                        WHERE proof.work_id = item.take_work_id
                          AND proof.conclusion IN ('take_proven', 'return_proven')))",
    )
    .bind(dispatch_attempts)
    .bind(take_works)
    .fetch_one(connection)
    .await?)
}
