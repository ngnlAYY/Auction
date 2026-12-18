//! Public 拍卖投影、预览可见性与计划截止的共享 SQL 片段；拍卖列表、当前场次、realtime 状态、
//! 倒计时、lot 读取与论坛首帖快照共用同一展示模式、门禁规则和截止口径，避免各查询各自复制后漂移。

/// Public 拍卖投影列：标识、排期、计划截止、预览修订、展示模式与竞价开放。`a` 为拍卖别名，
/// `$lot` 为按 `a.id` 分组的同场 lot 别名；预览场以数据库时钟判定，到开拍时刻后显示 opening。
macro_rules! public_auction_projection_sql {
    ($lot:literal) => {
        concat!(
            "a.id,
            a.world_id,
            a.sequence,
            a.status,
            a.scheduled_open_at,
            MAX(",
            $lot,
            ".effective_end_at) FILTER (WHERE ",
            $lot,
            ".status IN ('live', 'sold', 'unsold')) AS scheduled_ends_at,
            a.preview_revision,
            CASE
                WHEN a.status = 'preview' AND CURRENT_TIMESTAMP < a.scheduled_open_at THEN 'preview'
                WHEN a.status = 'preview' THEN 'opening'
                ELSE 'live'
            END AS presentation_mode,
            (a.status IN ('live', 'final')) AS bidding_open"
        )
    };
}
pub(crate) use public_auction_projection_sql;

/// 预览场只在同世界没有进行中场次时公开，后继预览不能绕过当前活动场次；调用方须已把
/// `a.status` 限定在公开状态集合内。
macro_rules! preview_visibility_sql {
    () => {
        "(a.status <> 'preview'
            OR NOT EXISTS (
                SELECT 1 FROM public.auctions AS active
                WHERE active.world_id = a.world_id
                  AND active.status IN ('live', 'final', 'settling')
            ))"
    };
}
pub(crate) use preview_visibility_sql;

/// 场次计划截止：名义截止列 `scheduled_end_at` 要到开拍事务才写入，预览场取冻结策略里的计划
/// 截止——开拍时生命周期把同一个值原样写入该列，不由开拍时间推算。论坛首帖快照与倒计时图片共用
/// 本片段：首帖引用第二张计时图时，图片接口一定数到同一时刻。`$auction` 为拍卖别名。
macro_rules! planned_end_at_sql {
    ($auction:literal) => {
        concat!(
            "CASE WHEN ",
            $auction,
            ".status = 'preview'
                 THEN (",
            $auction,
            ".policy_snapshot ->> 'scheduled_end_at')::timestamptz
                 ELSE ",
            $auction,
            ".scheduled_end_at END"
        )
    };
}
pub(crate) use planned_end_at_sql;
