//! 付款提醒动作的终局收口与重回逾期时的阻断投影。提醒只在 `payment_overdue` 阶段是有效动作：
//! 付款成立或恢复记录完成后，尚未完成的提醒永久无意义，按事实收口为 satisfied 并解除它留下的
//! 阻断（已有投递仍可能寄出的提醒除外，见各片段）；重寄后再次逾期时，仍未寄出的提醒按当时状态投影回父记录。这里不改写任何投递行、不产生
//! 外部写入（不变量 4），收口与投影都追加审计（不变量 8）。

use auction_application::core::{RepositoryError, RequestHash};
use auction_time::Timestamp;
use serde::Serialize;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::fenced_transaction::FencedTxError;
use crate::database::recovery::scheduler::advance::{AdvanceError, insert_advance_audit};
use crate::database::recovery::scheduler::blocking::preserved_blocking_codes;
use crate::database::recovery::scheduler::payment_default::lift_recall_block;
use crate::database::recovery::scheduler::repository_error;

/// 每轮自愈最多处理的已完成恢复记录数；余下的留给后续轮次。
const COMPLETED_CLEANUP_LIMIT: i64 = 20;

/// 动作 `$action` 所属恢复记录的付款提醒投递里，是否有状态不在 `$statuses` 之列的行。提醒投递按
/// 来源与模板识别，不只看动作上的关联：Worker 先提交投递的准备、再回写动作，两步之间退出时投递
/// 已存在而动作仍是 pending、尚未关联。状态用排除式书写，闭集之外的状态一律算“有”（失败关闭）。
macro_rules! reminder_delivery_outside {
    ($action:literal, $statuses:literal) => {
        concat!(
            "EXISTS (
                SELECT 1 FROM public.deliveries AS reminder_delivery
                WHERE (reminder_delivery.id = ",
            $action,
            ".delivery_id
                       OR (reminder_delivery.origin_kind = 'settlement_recovery_action'
                           AND reminder_delivery.origin_id = 'recovery:' || ",
            $action,
            ".recovery_id::text
                           AND reminder_delivery.payload_template = 'recovery_payment_reminder'))
                  AND reminder_delivery.status NOT IN (",
            $statuses,
            "))"
        )
    };
}

/// 提醒动作 `$action` 是否还有尚未落定的投递（已准备未激活、或已激活在途）。有这样的投递时动作
/// 不算“未派发”：领取条件让它在任何未完成阶段沿原路径走完（激活、寄出、观察），不冻结、也不在
/// 付款成立时收口——本模块不改写投递行，冻结或收口动作会把这条投递永久留在 prepared 或在途，
/// 既没有出口，也可能在动作已按“未寄出”收口之后真的寄出（不变量 4）。
macro_rules! reminder_delivery_open {
    ($action:literal) => {
        $crate::database::recovery::scheduler::reminder_closure::reminder_delivery_outside!(
            $action,
            "'succeeded', 'failed', 'manual_reconcile'"
        )
    };
}
pub(super) use reminder_delivery_open;
// 只为上面的片段在别的模块展开时能按路径找到它。
pub(super) use reminder_delivery_outside;

/// 提醒动作 `$action` 上没有仍然有效的领取。持有有效领取的 Worker 可能正在准备或激活投递，这时
/// 不抢先收口尚未落终态的动作，等领取结束后的轮次再判断。
macro_rules! reminder_claim_idle {
    ($action:literal) => {
        concat!(
            "(",
            $action,
            ".claim_token IS NULL OR ",
            $action,
            ".claim_expires_at <= clock_timestamp())"
        )
    };
}

/// 付款成立时可收口的提醒：失败、结果未知，以及真正未派发的 pending（没有任何未落定的提醒投递，
/// 也没有有效领取）。离开逾期阶段后这样的 pending 不再派发，付款成立后也不会再回到逾期。已关联
/// 投递的 prepared 与已排队的 enqueued 不在此列：记录未完成时它们仍被领取，由激活与观察收口。
macro_rules! reminder_closable_on_payment {
    ($action:literal) => {
        concat!(
            "(",
            $action,
            ".execution_state IN ('failed', 'manual_reconcile') OR (",
            $action,
            ".execution_state = 'pending' AND ",
            reminder_claim_idle!($action),
            " AND NOT ",
            reminder_delivery_open!($action),
            "))"
        )
    };
}

/// 付款已成立、记录未完成也不在逾期阶段的恢复记录里，领取悬空的未派发提醒：pending、领取令牌仍在
/// 而租约已过（Worker 领取后既没产生投递也没释放）、没有任何未落定的提醒投递。付款推进当时被有效
/// 领取挡住没有收口，离开逾期后它又不再被领取，释放路径也走不到，只剩这里能收口。令牌非空是有意
/// 的窄条件：正常释放会清空令牌，升级前因买家不可收信而循环释放的存量 pending 不在此列（仍需人工
/// 核对）。逾期阶段不选：那里它照常被重新领取，付款成立由到期推进收口。`$1` 为空时不限定记录。
macro_rules! abandoned_reminder_candidates {
    () => {
        concat!(
            r#"SELECT recovery.id
               FROM public.settlement_recovery_actions AS action
               INNER JOIN public.settlement_recoveries AS recovery
                   ON recovery.id = action.recovery_id
               INNER JOIN public.settlement_obligation_fulfillments AS payment_f
                   ON payment_f.obligation_id = recovery.payment_obligation_id
               WHERE action.kind = 'payment_reminder'
                 AND action.execution_state = 'pending'
                 AND action.claim_token IS NOT NULL
                 AND action.claim_expires_at <= clock_timestamp()
                 AND recovery.stage NOT IN ('completed', 'payment_overdue')
                 AND payment_f.execution_state = 'satisfied'
                 AND ($1::uuid[] IS NULL OR recovery.id = ANY($1))
                 AND NOT "#,
            $crate::database::recovery::scheduler::reminder_closure::reminder_delivery_open!(
                "action"
            ),
            r#"
               ORDER BY recovery.id
               LIMIT $2"#
        )
    };
}
pub(super) use abandoned_reminder_candidates;

/// 记录完成后可收口的提醒：失败、结果未知，以及没有有效领取、且没有已激活在途投递（pending /
/// claimed / sending）的 pending / prepared / enqueued。已完成的记录不再领取动作，没有别的路径
/// 观察它们；投递仍在途时等它落定，不抢在外部结果之前下结论——判断看投递的实际状态而不是动作
/// 状态：激活投递与回写动作是两个事务，动作停在 prepared 时投递可能已经在途。
macro_rules! reminder_closable_on_completion {
    ($action:literal) => {
        concat!(
            "(",
            $action,
            ".execution_state IN ('failed', 'manual_reconcile') OR (",
            $action,
            ".execution_state IN ('pending', 'prepared', 'enqueued') AND ",
            reminder_claim_idle!($action),
            " AND NOT ",
            reminder_delivery_outside!(
                $action,
                "'prepared', 'succeeded', 'failed', 'manual_reconcile'"
            ),
            "))"
        )
    };
}

/// 已完成的恢复记录里仍需自愈的两类：留有可收口的付款提醒动作；或没有任何未完成动作却仍带非保留
/// 阻断码。`$1` 为空时不限定记录，否则只看给定的记录。
macro_rules! completed_cleanup_candidates {
    () => {
        concat!(
            r#"SELECT recovery.id,
                      EXISTS (
                          SELECT 1
                          FROM public.settlement_recovery_actions AS reminder
                          WHERE reminder.recovery_id = recovery.id
                            AND reminder.kind = 'payment_reminder'
                            AND "#,
            reminder_closable_on_completion!("reminder"),
            r#"
                      ) AS reminder_open
               FROM public.settlement_recoveries AS recovery
               WHERE recovery.stage = 'completed'
                 AND ($1::uuid[] IS NULL OR recovery.id = ANY($1))
                 AND (
                     EXISTS (
                         SELECT 1
                         FROM public.settlement_recovery_actions AS reminder
                         WHERE reminder.recovery_id = recovery.id
                           AND reminder.kind = 'payment_reminder'
                           AND "#,
            reminder_closable_on_completion!("reminder"),
            r#"
                     )
                     OR (
                         recovery.blocking_code IS NOT NULL
                         AND recovery.blocking_code NOT IN ("#,
            preserved_blocking_codes!(),
            r#")
                         AND NOT EXISTS (
                             SELECT 1
                             FROM public.settlement_recovery_actions AS unfinished
                             WHERE unfinished.recovery_id = recovery.id
                               AND unfinished.execution_state <> 'satisfied'
                         )
                     )
                 )
               ORDER BY recovery.id
               LIMIT $2"#
        )
    };
}

/// 提醒动作被外部事实取代时的收口依据。
#[derive(Clone, Copy)]
pub(super) enum ReminderClosure {
    /// 付款已成立：不再需要提醒。
    PaymentObserved,
    /// 恢复记录已完成（退回卖家、确认收口等）：提醒失去对象。
    RecoveryCompleted,
}

impl ReminderClosure {
    /// 证明种类区分收口依据，且都不等于真实寄出的 `delivery_recovery_reminder_sent`：违约判定只认
    /// 后者，收口不会被当成寄出证明。
    fn proof_kind(self) -> &'static str {
        match self {
            Self::PaymentObserved => "recovery_reminder_payment_observed",
            Self::RecoveryCompleted => "recovery_reminder_recovery_completed",
        }
    }

    /// 锁定并读取本次可收口的提醒动作；两种依据的可收口状态不同，见各自的片段。
    fn target_sql(self) -> &'static str {
        macro_rules! target {
            ($closable:expr) => {
                concat!(
                    r#"SELECT action.id, action.execution_state, action.delivery_id,
                              delivery.status AS delivery_status,
                              recovery.payment_obligation_id
                       FROM public.settlement_recovery_actions AS action
                       INNER JOIN public.settlement_recoveries AS recovery
                           ON recovery.id = action.recovery_id
                       LEFT JOIN public.deliveries AS delivery
                           ON delivery.id = action.delivery_id
                       WHERE action.recovery_id = $1
                         AND action.kind = 'payment_reminder'
                         AND "#,
                    $closable,
                    " FOR UPDATE OF action"
                )
            };
        }
        match self {
            Self::PaymentObserved => target!(reminder_closable_on_payment!("action")),
            Self::RecoveryCompleted => target!(reminder_closable_on_completion!("action")),
        }
    }
}

/// 字段顺序即证明摘要的输入契约。
#[derive(Serialize)]
struct ReminderClosureProof<'a> {
    schema_version: u8,
    recovery_id: Uuid,
    previous_state: &'a str,
    reference: &'a str,
}

/// 把尚未完成的 `payment_reminder` 动作按外部事实收口为 satisfied 并追加审计。调用方已锁定父恢复
/// 记录，并已确认收口依据成立（付款履约已满足，或记录已完成）；两种终局都不可逆，被收口的提醒
/// 不会再回到付款阶段。提升 fencing 让过期的旧领取失效，此后无法再关联或激活投递。
///
/// 可收口的状态随依据不同（见 [`ReminderClosure::target_sql`] 引用的两个片段）。付款成立时只收口
/// 失败、结果未知与真正未派发的提醒；已有投递的提醒留给领取、激活与观察，它们在付款之后才落定
/// 时由 [`close_reminder_settled_after_payment`] 在落定的事务里收口。记录完成后再没有领取，
/// 余下的提醒在投递不在途时收口，否则它们会一直被资产冲突门当成同一装备的未完成恢复动作。
///
/// 不改写提醒投递（不变量 4）。已知残留：记录完成时投递仍停在 prepared（已准备、从未激活）的，
/// 动作收口后那条投递不会再被激活，仍计入投递积压，处置入口与失败的提醒投递一样另行提供。
/// 返回被收口的动作此前是否处于失败或人工核对（可能在恢复记录上留下了阻断）；没有可收口的提醒
/// 时返回 `false`。
pub(super) async fn close_payment_reminder(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    recovery_id: Uuid,
    closure: ReminderClosure,
    observed_at: Timestamp,
) -> Result<bool, AdvanceError> {
    let Some(row) = sqlx::query(closure.target_sql())
        .bind(recovery_id)
        .fetch_optional(&mut **transaction)
        .await?
    else {
        return Ok(false);
    };
    let action_id: Uuid = row.try_get("id")?;
    let previous_state: String = row.try_get("execution_state")?;
    let delivery_id: Option<Uuid> = row.try_get("delivery_id")?;
    let delivery_status: Option<String> = row.try_get("delivery_status")?;
    let proof_kind = closure.proof_kind();
    let proof_reference = row.try_get::<Uuid, _>("payment_obligation_id")?.to_string();
    let proof_digest = RequestHash::from_request(
        proof_kind,
        action_id,
        &ReminderClosureProof {
            schema_version: 1,
            recovery_id,
            previous_state: &previous_state,
            reference: &proof_reference,
        },
    )
    .map_err(|error| repository_error(&format!("recovery 提醒收口证明摘要编码失败：{error}")))?;

    let updated = sqlx::query(
        r#"UPDATE public.settlement_recovery_actions
           SET execution_state = 'satisfied',
               last_error_code = NULL,
               proof_kind = $2,
               proof_reference = $3,
               proof_digest = $4,
               proof_observed_at = $5,
               completed_at = statement_timestamp(),
               claim_token = NULL,
               claimed_at = NULL,
               claim_expires_at = NULL,
               claim_fencing = claim_fencing + 1,
               next_attempt_at = NULL,
               state_version = state_version + 1,
               updated_at = statement_timestamp()
           WHERE id = $1
             AND execution_state = $6"#,
    )
    .bind(action_id)
    .bind(proof_kind)
    .bind(&proof_reference)
    .bind(proof_digest.as_bytes().as_slice())
    .bind(observed_at)
    .bind(&previous_state)
    .execute(&mut **transaction)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(repository_error("recovery 提醒 action 收口 fence 已失效").into());
    }

    insert_advance_audit(
        transaction,
        recovery_id,
        observed_at,
        "recovery.payment_reminder_closed",
        serde_json::json!({
            "action_id": action_id,
            "previous_state": previous_state,
            "proof_kind": proof_kind,
            "proof_reference": proof_reference,
            "delivery_id": delivery_id,
            "delivery_status": delivery_status,
            "delivery_disposition": "unchanged",
        }),
    )
    .await?;
    Ok(matches!(previous_state.as_str(), "failed" | "manual_reconcile"))
}

/// 付款成立之后才落定的提醒：动作在调用方的事务里刚落入失败或人工核对，或刚被释放回未派发的
/// pending，而付款履约已满足、记录尚未完成。付款推进只在成立那一刻收口一次，此后落定的提醒不再
/// 经过它；这样的动作既不派发也不会再回到逾期，留着会被资产冲突门当成同一装备的未完成恢复动作，
/// 挡住装备收回后的买家退款。这里按付款成立的口径同事务收口（可收口范围不变，持有有效领取或
/// 还有未落定投递的 pending 不收口），不改写投递、不引出外发（不变量 4）；只处理本事务刚写过的
/// 动作，不扫描存量（领取悬空的见 `abandoned_reminder_candidates!`）。动作若在逾期阶段落定，
/// 本事务刚把它投影成阻断，收口后一并解除；其他阶段它没有写过父记录的阻断，不重算。调用方已锁定
/// 父恢复记录与该动作。
pub(super) async fn close_reminder_settled_after_payment(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    recovery_id: Uuid,
    action_id: Uuid,
    observed_at: Timestamp,
) -> Result<(), FencedTxError> {
    let Some(row) = sqlx::query(
        r#"SELECT recovery.stage = 'payment_overdue' AS projected_block
           FROM public.settlement_recovery_actions AS action
           INNER JOIN public.settlement_recoveries AS recovery
               ON recovery.id = action.recovery_id
           INNER JOIN public.settlement_obligation_fulfillments AS payment_f
               ON payment_f.obligation_id = recovery.payment_obligation_id
           WHERE action.id = $1
             AND action.recovery_id = $2
             AND action.kind = 'payment_reminder'
             AND recovery.stage <> 'completed'
             AND payment_f.execution_state = 'satisfied'"#,
    )
    .bind(action_id)
    .bind(recovery_id)
    .fetch_optional(&mut **transaction)
    .await?
    else {
        return Ok(());
    };
    let projected_block: bool = row.try_get("projected_block")?;
    let was_blocking = close_payment_reminder(
        transaction,
        recovery_id,
        ReminderClosure::PaymentObserved,
        observed_at,
    )
    .await
    .map_err(|error| match error {
        AdvanceError::Sqlx(error) => FencedTxError::Storage(error),
        AdvanceError::Repo(error) => FencedTxError::Repository(error),
    })?;
    if was_blocking && projected_block {
        lift_recall_block(transaction, recovery_id).await?;
    }
    Ok(())
}

/// 重寄后再次进入 `payment_overdue` 时，把仍停在失败或人工核对的提醒动作投影回父恢复记录：阻断码
/// 为空时写入动作的错误码，人工核对的提醒同时写入人工核对指针。之后的出口与首轮相同（Admin 重试
/// 或 Sent 证明），不自动重发（不变量 4）；提醒寄出之前记录带阻断，不会被判违约。调用方已锁定父
/// 记录并在同一事务内推进过它，这里不再提升 `state_version`。
pub(super) async fn restore_reminder_block(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    recovery_id: Uuid,
    action_id: Uuid,
    now: Timestamp,
) -> Result<(), AdvanceError> {
    let Some(row) = sqlx::query(
        r#"UPDATE public.settlement_recoveries AS recovery
           SET blocking_code = COALESCE(
                   recovery.blocking_code,
                   action.last_error_code,
                   'recovery_delivery_conflict'
               ),
               manual_reconcile_delivery_id = CASE
                   WHEN recovery.blocking_code IS NULL
                        AND action.execution_state = 'manual_reconcile'
                       THEN action.delivery_id
                   ELSE recovery.manual_reconcile_delivery_id
               END
           FROM public.settlement_recovery_actions AS action
           WHERE recovery.id = $1
             AND action.id = $2
             AND action.recovery_id = recovery.id
             AND action.kind = 'payment_reminder'
             AND action.execution_state IN ('failed', 'manual_reconcile')
             AND recovery.stage = 'payment_overdue'
           RETURNING old.blocking_code AS previous_blocking_code,
                     new.blocking_code AS blocking_code,
                     new.manual_reconcile_delivery_id AS manual_reconcile_delivery_id,
                     action.execution_state AS action_state"#,
    )
    .bind(recovery_id)
    .bind(action_id)
    .fetch_optional(&mut **transaction)
    .await?
    else {
        return Ok(());
    };
    insert_advance_audit(
        transaction,
        recovery_id,
        now,
        "recovery.payment_reminder_block_restored",
        serde_json::json!({
            "action_id": action_id,
            "action_state": row.try_get::<String, _>("action_state")?,
            "previous_blocking_code": row.try_get::<Option<String>, _>("previous_blocking_code")?,
            "blocking_code": row.try_get::<Option<String>, _>("blocking_code")?,
            "manual_reconcile_delivery_id":
                row.try_get::<Option<Uuid>, _>("manual_reconcile_delivery_id")?,
        }),
    )
    .await?;
    Ok(())
}

/// 已完成恢复记录的有界自愈：收口遗留的付款提醒（失败、结果未知，或尚未落终态而投递不在途）并
/// 解除它留下的阻断，清掉没有任何未完成动作却仍残留的非保留阻断码与人工核对指针。对已完成记录
/// 这是纯记账：不引出外发、付款或重寄，也不改写投递行；保留码各有自己的解除入口，不在这里清。
///
/// 先用不持锁的普通读取探测候选，无候选时不开 Serializable 事务，避免每轮空转都在两张表上留下
/// 谓词锁、放大其他恢复事务的序列化冲突；有候选时在事务内按同一条件加锁复核后再写，重复执行
/// 不会产生第二次写入（幂等，不变量 8 的审计也只追加一次）。
pub(super) async fn heal_completed_recoveries_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
) -> Result<(), RepositoryError> {
    let candidates: Vec<Uuid> = sqlx::query(completed_cleanup_candidates!())
        .bind(None::<Vec<Uuid>>)
        .bind(COMPLETED_CLEANUP_LIMIT)
        .fetch_all(pool)
        .await
        .and_then(|rows| rows.iter().map(|row| row.try_get("id")).collect())
        .map_err(|error| AdvanceError::from(error).into_repository())?;
    if candidates.is_empty() {
        return Ok(());
    }
    crate::database::retry_serializable(
        pool,
        auction_observability::DatabaseTransactionOwner::Recovery,
        AdvanceError::retryable,
        || heal_completed_recoveries_once(pool, &candidates, now),
    )
    .await
    .map_err(AdvanceError::into_repository)
}

async fn heal_completed_recoveries_once(
    pool: &crate::database::TrackedPool<Postgres>,
    candidates: &[Uuid],
    now: Timestamp,
) -> Result<(), AdvanceError> {
    let mut transaction = pool.begin_serializable().await?;
    let rows = sqlx::query(concat!(
        completed_cleanup_candidates!(),
        " FOR UPDATE OF recovery SKIP LOCKED"
    ))
    .bind(candidates)
    .bind(COMPLETED_CLEANUP_LIMIT)
    .fetch_all(&mut *transaction)
    .await?;
    for row in rows {
        let recovery_id: Uuid = row.try_get("id")?;
        if row.try_get::<bool, _>("reminder_open")?
            && close_payment_reminder(
                &mut transaction,
                recovery_id,
                ReminderClosure::RecoveryCompleted,
                now,
            )
            .await?
        {
            lift_recall_block(&mut transaction, recovery_id).await?;
        }
        // 提醒收口后记录可能已没有未完成动作：残留的非保留阻断码同一轮清掉（条件不满足时不写）。
        clear_completed_block(&mut transaction, recovery_id, now).await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// 已完成且没有任何未完成动作的恢复记录不再有可处理的阻断：清空非保留阻断码与人工核对指针并
/// 追加审计。条件与候选查询一致，未命中（并发下已被处理）时什么都不写。
async fn clear_completed_block(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    recovery_id: Uuid,
    now: Timestamp,
) -> Result<(), AdvanceError> {
    let Some(row) = sqlx::query(concat!(
        r#"UPDATE public.settlement_recoveries AS recovery
           SET blocking_code = NULL,
               manual_reconcile_delivery_id = NULL,
               state_version = recovery.state_version + 1,
               updated_at = GREATEST(recovery.updated_at, $2)
           WHERE recovery.id = $1
             AND recovery.stage = 'completed'
             AND recovery.blocking_code IS NOT NULL
             AND recovery.blocking_code NOT IN ("#,
        preserved_blocking_codes!(),
        r#")
             AND NOT EXISTS (
                 SELECT 1
                 FROM public.settlement_recovery_actions AS unfinished
                 WHERE unfinished.recovery_id = recovery.id
                   AND unfinished.execution_state <> 'satisfied'
             )
           RETURNING old.blocking_code AS previous_blocking_code,
                     old.manual_reconcile_delivery_id AS previous_manual_reconcile_delivery_id,
                     new.state_version AS state_version"#
    ))
    .bind(recovery_id)
    .bind(now)
    .fetch_optional(&mut **transaction)
    .await?
    else {
        return Ok(());
    };
    insert_advance_audit(
        transaction,
        recovery_id,
        now,
        "recovery.completed_block_cleared",
        serde_json::json!({
            "previous_blocking_code":
                row.try_get::<Option<String>, _>("previous_blocking_code")?,
            "previous_manual_reconcile_delivery_id":
                row.try_get::<Option<Uuid>, _>("previous_manual_reconcile_delivery_id")?,
            "state_version": row.try_get::<i64, _>("state_version")?,
        }),
    )
    .await?;
    Ok(())
}
