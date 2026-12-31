//! 有界持久领取；过期 sending 只能转原 sender 对账，不回发送队列。
use auction_application::lot_watch_pm::{LotWatchPmClaim, LotWatchPmClaimRequest};
use auction_application::public::LotWatchError;
use sqlx::Row;
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::lot_watch::pm::{message, sql_error};

pub(super) async fn claim(
    store: &DatabaseStore,
    request: LotWatchPmClaimRequest,
) -> Result<Option<LotWatchPmClaim>, LotWatchError> {
    if request.worker_id.is_empty()
        || request.worker_id.len() > 128
        || request.lease_seconds <= 0
        || request.lease_seconds > 86400
        || request.available_worlds.len() > 2
    {
        return Err(LotWatchError::Invalid);
    }
    // 没有可用论坛凭据时仍执行下面两条不访问论坛的维护语句（过期 sending 转对账、截止退役）；
    // 领取按世界筛选，空列表选不出任何行。
    let available_worlds = request
        .available_worlds
        .iter()
        .copied()
        .map(auction_domain::World::as_str)
        .collect::<Vec<_>>();
    let mut tx = store.pool().begin().await.map_err(sql_error)?;
    // 每轮最多恢复一项；不把未知写入误当成可再次发送。
    sqlx::query("WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
        UPDATE public.lot_watch_pm_deliveries SET status='manual_reconcile', failure_code='outcome_unknown',
        lease_token=NULL,lease_expires_at=NULL,lease_kind=NULL,worker_id=NULL,
        fencing_version=fencing_version+1,reconcile_requested_at=(SELECT at FROM sql_clock),updated_at=(SELECT at FROM sql_clock)
        WHERE notification_id IN (SELECT notification_id FROM public.lot_watch_pm_deliveries
        WHERE status='sending' AND lease_expires_at <= (SELECT at FROM sql_clock) ORDER BY lease_expires_at LIMIT 1 FOR UPDATE SKIP LOCKED)")
        .execute(&mut *tx).await.map_err(sql_error)?;
    // 提醒资格随 lot 有效截止结束：截止后尚未开始发送的 PM 按预检退役语义收口，
    // 与 MoogleMail 投递同一规则；已 sending 的行不动，其外部结果只由原 sender 对账。
    let retired = sqlx::query_scalar::<_, Uuid>(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at),
        retired AS (
        SELECT q.notification_id FROM public.lot_watch_pm_deliveries q
        JOIN public.lot_watch_notifications n ON n.id=q.notification_id AND n.channel='pm'
        JOIN public.lots lot ON lot.id=n.lot_id
        WHERE q.status IN ('pending','claimed') AND q.sending_at IS NULL
        AND lot.effective_end_at IS NOT NULL AND lot.effective_end_at <= (SELECT at FROM sql_clock)
        ORDER BY q.created_at,q.notification_id LIMIT 100 FOR UPDATE OF q SKIP LOCKED
    )
    UPDATE public.lot_watch_pm_deliveries q SET status='suppressed',failure_code='source_invalid',
        lease_token=NULL,lease_expires_at=NULL,lease_kind=NULL,worker_id=NULL,
        fencing_version=q.fencing_version+1,
        completed_at=(SELECT at FROM sql_clock),updated_at=(SELECT at FROM sql_clock)
    FROM retired WHERE q.notification_id=retired.notification_id
    RETURNING q.notification_id",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(sql_error)?;
    let token = Uuid::new_v4();
    // 持久领取时间把失败或超时的准备任务排到其他已等待任务之后；UUID 稳定打破并列。
    // release 不清空 claimed_at，重启也不能让最早创建的坏收件人独占每轮名额。
    // 来源世界来自不可变的 lot→auction 绑定；先按真实凭据 scope 筛选，避免不可用世界占用名额。
    let row = sqlx::query("WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at),
        candidate AS (
        SELECT q.notification_id FROM public.lot_watch_pm_deliveries q
        JOIN public.lot_watch_notifications n ON n.id=q.notification_id AND n.channel='pm'
        JOIN public.lots lot ON lot.id=n.lot_id
        JOIN public.auctions auction ON auction.id=lot.auction_id
        WHERE (($1 AND q.status='manual_reconcile' AND q.reconcile_requested_at IS NOT NULL)
            OR (NOT $1 AND q.status IN ('pending','claimed') AND q.sending_at IS NULL))
        AND auction.world_id=ANY($5::text[])
        AND (q.lease_expires_at IS NULL OR q.lease_expires_at <= (SELECT at FROM sql_clock))
        ORDER BY COALESCE(q.claimed_at,q.created_at),q.created_at,q.notification_id
        LIMIT 1 FOR UPDATE OF q SKIP LOCKED
    ), claimed AS (
        UPDATE public.lot_watch_pm_deliveries q SET
        status=CASE WHEN $1 THEN 'manual_reconcile' ELSE 'claimed' END,
        fencing_version=fencing_version+1, lease_token=$2,
        lease_expires_at=(SELECT at FROM sql_clock)+make_interval(secs => $3::bigint::double precision),
        lease_kind=CASE WHEN $1 THEN 'reconcile' ELSE 'send' END,worker_id=$4,
        claimed_at=(SELECT at FROM sql_clock),updated_at=(SELECT at FROM sql_clock),
        attempt_count=attempt_count+CASE WHEN $1 THEN 0 ELSE 1 END,
        reconcile_attempt_count=reconcile_attempt_count+CASE WHEN $1 THEN 1 ELSE 0 END
        FROM candidate WHERE q.notification_id=candidate.notification_id
        RETURNING q.*
    ) SELECT q.notification_id,q.fencing_version,q.sender_forum_account_id,n.lot_id,n.payload,n.recipient,n.request_digest,n.command_id,auction.world_id
      FROM claimed q JOIN public.lot_watch_notifications n ON n.id=q.notification_id AND n.channel='pm'
      JOIN public.lots lot ON lot.id=n.lot_id
      JOIN public.auctions auction ON auction.id=lot.auction_id")
        .bind(request.reconcile).bind(token).bind(request.lease_seconds).bind(&request.worker_id)
        .bind(&available_worlds)
        .fetch_optional(&mut *tx).await.map_err(sql_error)?;
    let result = row
        .as_ref()
        .map(|row| -> Result<LotWatchPmClaim, LotWatchError> {
            Ok(LotWatchPmClaim {
                message: message(row)?,
                lot_id: row.try_get("lot_id").map_err(sql_error)?,
                world: match row.try_get::<&str, _>("world_id").map_err(sql_error)? {
                    "main" => auction_domain::World::Main,
                    "isekai" => auction_domain::World::Isekai,
                    _ => return Err(LotWatchError::Unavailable),
                },
                digest: row.try_get("request_digest").map_err(sql_error)?,
                token,
                fence: row.try_get("fencing_version").map_err(sql_error)?,
                sender: row.try_get("sender_forum_account_id").map_err(sql_error)?,
                reconcile: request.reconcile,
            })
        })
        .transpose();
    // 解码失败也要提交领取：claimed_at 与租约保留下来，不变量不符的行失败关闭（不发送）并排到
    // 队尾，不能每轮回滚后仍占住队首、挡住其余提醒。
    tx.commit().await.map_err(sql_error)?;
    // 只观测已提交的预检退役，不改变队列结果或重试语义。
    for _ in &retired {
        store.notification_metrics().observe_stage(
            auction_application::notification_metrics::NotificationKind::LotWatchPm,
            auction_application::notification_metrics::NotificationStage::Retired,
        );
    }
    result
}
