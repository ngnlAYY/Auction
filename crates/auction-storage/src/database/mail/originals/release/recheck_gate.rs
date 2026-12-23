//! 隔离解除的证据门：被引观察必须是该隔离的最新观察，并且已被一次完成的重检确认。
//!
//! 保护不变量 4、6：解除会排入真实 Take / Return 或把原信交还旧 owner，只能建立在重读确认过的
//! 观察上。重读到该隔离从未见过的内容时追加观察并抬高隔离版本，所以“版本大于 1”说明被引的最新
//! 观察来自重读；与最新观察内容相同的重读复用原观察、不抬版本，这时改由持久的重检工作行作证——
//! 存在以当前版本排队并已完成（`done`）的重检，且没有仍在排队或在租的重检。`cancelled` 表示
//! 重读证据未被采信，不算确认。
//!
//! 已知边界：观察身份按该隔离的全部历史观察匹配（`same_observation_by_identity`），内容变回
//! 更早见过的旧内容时不追加观察，重检以旧版本回执收口为 `cancelled`，最新观察仍是中间那一条。
//! 本门对这种隔离不放宽：引用旧内容的观察因不是最新而被拒，引用最新观察的解除过门后由处置
//! 执行前的写前重读按清单已变失败关闭，不外写。
//!
//! 第二种证明只对管理员显式发起的解除开放：系统自动交还旧 owner 的路径在重检命中 owner 时必然
//! 追加观察并抬版本，沿用“版本大于 1”即可，不借重检工作行放宽。

use sqlx::PgConnection;
use sqlx::Row;
use uuid::Uuid;

use super::super::identity::StoredQuarantine;
use crate::database::consignment::commands::errors::WriteError;

/// 被引观察是否足以支撑解除；`false` 时调用方以证据不足拒绝，隔离保持原状。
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
    let row = sqlx::query(
        "SELECT
            EXISTS (SELECT 1 FROM public.mail_quarantine_rechecks
                    WHERE quarantine_id = $1 AND state = 'done'
                      AND requested_version = $2) AS confirmed,
            EXISTS (SELECT 1 FROM public.mail_quarantine_rechecks
                    WHERE quarantine_id = $1 AND state IN ('queued', 'leased')) AS pending",
    )
    .bind(quarantine.quarantine_id)
    .bind(i64::try_from(quarantine.version)?)
    .fetch_one(&mut *connection)
    .await?;
    Ok(row.try_get::<bool, _>("confirmed")? && !row.try_get::<bool, _>("pending")?)
}
