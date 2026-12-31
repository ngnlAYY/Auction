//! 隔离解除的证据门：被引观察必须是该隔离的最新观察，并且已被重检确认。
//!
//! 保护不变量 4、6：解除会排入真实 Take / Return 或把原信交还旧 owner，只能建立在重读确认过的
//! 观察上。生产重读器把重读观察绑定到隔离内最新观察：清单摘要或会话绑定摘要与它不一致的重读在
//! 追加前即被拒绝，不追加观察、不抬版本。只有首次成功重读即读出旧拍卖 owner，或逐件补到装备页的
//! 可交易结论时才追加观察并抬版本；之后同内容的重读由命令账本重放。所以“版本大于 1”说明被引的最新
//! 观察来自一次被采信的重读，可直接解除；与最新观察内容相同的重读复用原观察、不抬版本，这时改由持久
//! 的重检工作行作证——当前版本最近一次收口（`done` / `cancelled`）的重检必须是 `done`，且没有
//! 仍在排队或在租的重检。`cancelled` 表示重读证据未被采信：它之后没有新的 `done` 时，更早的
//! `done` 不再算确认，须重新重检。
//!
//! 已知边界：观察身份不绑定最新观察的读取器形状（旧读取器、测试替身）下，按全部历史观察匹配
//! （`same_observation_by_identity`）会让最新观察停在中间内容；本门不为它放宽。
//!
//! 第二种证明只对管理员显式发起的解除开放：系统自动交还旧 owner 的路径只在版本已前进时解除，不借
//! 重检工作行放宽。同内容先读出“无旧 owner”、后读出“有旧 owner”的情形目前过不了本门，隔离保持
//! active。

use sqlx::PgConnection;
use sqlx::Row;
use uuid::Uuid;

use super::super::identity::StoredQuarantine;
use crate::database::consignment::commands::errors::WriteError;

/// 被引观察是否足以支撑解除；`false` 时调用方以证据不足拒绝，隔离保持原状。
///
/// 初始版本的隔离只对管理员发起的解除成立，且最近一次针对当前版本收口的重检须为 `done`、没有
/// 排队或在租的重检；其后出现的 `cancelled` 使确认失效，须重新重检。
///
/// 必须在持有原信键锁的解除事务内调用：追加观察与管理员排重检都持同一把锁，判定期间最新观察
/// 与隔离版本不会被并发改写。
pub(super) async fn release_observation_confirmed(
    connection: &mut PgConnection,
    quarantine: &StoredQuarantine,
    observation_id: Uuid,
    admin_initiated: bool,
) -> Result<bool, WriteError> {
    // 与重检领取读“最新观察”同一排序；引用更早的观察（含同版本里较早的一条）一律不成立。
    let latest = sqlx::query(
        "SELECT id, quarantine_version FROM public.mail_envelope_observations
         WHERE quarantine_id = $1
         ORDER BY quarantine_version DESC, observed_at DESC, id DESC LIMIT 1",
    )
    .bind(quarantine.quarantine_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(latest) = latest else { return Ok(false) };
    let latest_version = latest
        .try_get::<Option<i64>, _>("quarantine_version")?
        .and_then(|version| u64::try_from(version).ok());
    if latest.try_get::<Uuid, _>("id")? != observation_id
        || latest_version != Some(quarantine.version)
    {
        return Ok(false);
    }
    if quarantine.version > 1 {
        return Ok(true);
    }
    if !admin_initiated {
        return Ok(false);
    }
    // 不变量 4、6：只认当前版本最近一次收口的重检。其后出现的 cancelled 说明最近一次重读未被
    // 采信，更早的 done 随之失效；从未收口过时子查询为 NULL，同样不成立（失败关闭）。
    // 排序依据：同一隔离任一时刻至多一条 queued / leased 重检，新重检只能在上一条收口并提交之后
    // 排入，收口时刻（数据库 clock_timestamp()）按排入顺序递增，id 只作同刻平手的确定性兜底。
    // 数据库墙钟回拨可能打乱顺序：误取更早的 cancelled 时多排一次重检即恢复，误取更早的 done 时
    // 退回到改动前的口径，都不产生新的放行面。
    let row = sqlx::query(
        "SELECT
            (SELECT state FROM public.mail_quarantine_rechecks
              WHERE quarantine_id = $1 AND requested_version = $2
                AND state IN ('done', 'cancelled')
              ORDER BY completed_at DESC, id DESC LIMIT 1) IS NOT DISTINCT FROM 'done'
                AS confirmed,
            EXISTS (SELECT 1 FROM public.mail_quarantine_rechecks
                    WHERE quarantine_id = $1 AND state IN ('queued', 'leased')) AS pending",
    )
    .bind(quarantine.quarantine_id)
    .bind(i64::try_from(quarantine.version)?)
    .fetch_one(&mut *connection)
    .await?;
    Ok(row.try_get::<bool, _>("confirmed")? && !row.try_get::<bool, _>("pending")?)
}
