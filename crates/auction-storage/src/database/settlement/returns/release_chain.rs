//! 补寄收口的取证：案件授权的派发若被资金占用释放退役，沿释放链找到最终寄出的派发。
//!
//! 释放事实 `settlement_unsent_releases` 以被退役的旧投递为键，并授权同一义务的下一派发编号；
//! 履约准备事务登记的后继派发以 `authorized_by_release` 指回这条释放事实。链只沿这两处只追加的
//! 事实向后走，不改写案件、派发历史或释放事实（不变量 8）。

use sqlx::Postgres;
use uuid::Uuid;

use super::errors::ReturnTransactionError;
use crate::database::TrackedTransaction as Transaction;

/// 一条案件之后允许跟随的连续释放次数上限。释放本身没有次数上限（每次占用一个派发编号），
/// 超过这个界限的链不再向后读，案件保持待补寄（失败关闭，不变量 6）。
const RELEASE_CHAIN_LIMIT: i32 = 32;

/// 补寄已有可信寄出证明的待收口案件。
#[derive(Debug, sqlx::FromRow)]
pub(super) struct ProvenResend {
    pub(super) return_mail_id: Uuid,
    /// 案件授权的派发编号（`resend_dispatch_no`），供锁定案件后复核。
    pub(super) authorized_dispatch_no: i32,
    /// 得证的派发：案件授权的派发本身，或它的释放链链尾。
    pub(super) dispatch_no: i32,
    pub(super) delivery_id: Uuid,
}

/// 读取一项可以收口的待补寄案件。
///
/// 链头是案件授权的派发（编号等于 `resend_dispatch_no` 且 `authorized_by` 为本案）。链上每一步
/// 要求：上一派发的投递被同一义务的释放事实退役，且派发历史里已有由这条释放事实授权、编号等于其
/// `released_dispatch_no` 的后继派发。别的案件授权的派发、别的义务上的派发都不在链上。
///
/// 只有链尾（投递没有被释放的那一条）可以作证，证明强度与未经释放时相同：投递 `succeeded` 且有
/// 冻结的可信 Sent 证明。链尾尚未准备、在途、失败、结果未知，或链长超过
/// [`RELEASE_CHAIN_LIMIT`] 时没有候选，案件保持待补寄（不变量 4、6）。
pub(super) async fn next_proven_resend(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<Option<ProvenResend>, ReturnTransactionError> {
    Ok(sqlx::query_as::<_, ProvenResend>(
        r#"WITH RECURSIVE chain AS (
               SELECT c.return_mail_id, c.updated_at,
                      c.resend_dispatch_no AS authorized_dispatch_no,
                      dispatch.obligation_id, dispatch.dispatch_no, dispatch.delivery_id,
                      0 AS releases
               FROM public.settlement_return_cases AS c
               JOIN public.settlement_fulfillment_dispatches AS dispatch
                 ON dispatch.obligation_id = c.obligation_id
                AND dispatch.dispatch_no = c.resend_dispatch_no
                AND dispatch.authorized_by = c.return_mail_id
               WHERE c.status = 'resend_pending'
                 AND c.closed_at IS NULL
             UNION ALL
               SELECT chain.return_mail_id, chain.updated_at, chain.authorized_dispatch_no,
                      successor.obligation_id, successor.dispatch_no, successor.delivery_id,
                      chain.releases + 1
               FROM chain
               JOIN public.settlement_unsent_releases AS release
                 ON release.delivery_id = chain.delivery_id
                AND release.obligation_id = chain.obligation_id
               JOIN public.settlement_fulfillment_dispatches AS successor
                 ON successor.authorized_by_release = release.command_id
                AND successor.obligation_id = release.obligation_id
                AND successor.dispatch_no = release.released_dispatch_no
               WHERE chain.releases < $1
                 AND successor.dispatch_no > chain.dispatch_no
           )
           SELECT chain.return_mail_id, chain.authorized_dispatch_no, chain.dispatch_no,
                  chain.delivery_id
           FROM chain
           JOIN public.deliveries AS delivery ON delivery.id = chain.delivery_id
           WHERE NOT EXISTS (
                     SELECT 1 FROM public.settlement_unsent_releases AS release
                     WHERE release.delivery_id = chain.delivery_id
                 )
             AND delivery.status = 'succeeded'
             AND delivery.result_metadata ->> 'external_reference_proven' = 'true'
             AND COALESCE(public.delivery_has_frozen_sent_proof(
                 delivery.id, delivery.result_metadata, delivery.external_reference
             ), false)
           ORDER BY chain.updated_at, chain.return_mail_id
           LIMIT 1"#,
    )
    .bind(RELEASE_CHAIN_LIMIT)
    .fetch_optional(&mut **tx)
    .await?)
}
