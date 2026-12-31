//! 寄售公开、本人有效状态、额度与写侧清退的共用 SQL 谓词。

/// 拼接带固定别名的静态 SQL。卖家 s、挂单 l、准入单例 c 由调用者连接。
macro_rules! listing_sql {
    // 按同一世界及数据库规范别名核对旧装备行。
    (equipment_alias, $world:literal, $eid:literal) => {
        concat!(
            "e.world_id = ", $world,
            " AND public.consignment_eid_alias(e.external_equipment_id) = ", $eid
        )
    };
    // 匹配当前挂单 l 的装备行、lot a 及不可变登记基线的差集。
    (unbaselined_lots) => {
        concat!(
            "FROM public.equipment e JOIN public.lots a ON a.equipment_id = e.id WHERE ",
            listing_sql!(equipment_alias, "l.world_id", "l.external_equipment_id"),
            " AND NOT EXISTS (
                SELECT 1 FROM public.consignment_listing_lot_baselines b
                WHERE b.listing_id = l.id AND b.lot_id = a.id
            )"
        )
    };
    // 基线外且尚未关联的 lot，供关闭和指定观察使用。
    (unassociated_lots) => {
        concat!(
            listing_sql!(unbaselined_lots),
            " AND NOT EXISTS (
                 SELECT 1 FROM public.consignment_listing_auction_conflicts hit
                 WHERE hit.listing_id = l.id AND hit.lot_id = a.id
              )"
        )
    };
    // 查询已提交 lot 的基线差集；不按路径、拍卖状态或时间筛选。
    (collision) => {
        concat!("EXISTS (SELECT 1 ", listing_sql!(unbaselined_lots), ")")
    };
    // 基于卖家别名 s 读取当前拉黑投影。
    (active_blacklist) => {
        "EXISTS (SELECT 1 FROM public.user_blacklist bl
                 WHERE bl.user_id = s.id AND bl.revoked_at IS NULL)"
    };
    // 基于卖家别名 s 计数追加历史，解禁后也不会回退。
    (blacklist_count) => {
        "(SELECT count(*) FROM public.user_blacklist_history bh WHERE bh.user_id = s.id)"
    };
    // 卖家当前账户状态。
    (seller_active) => {
        "s.status = 'active'"
    };
    // 卖家当前状态与当前拉黑事实。
    (seller_eligible) => {
        concat!("(", listing_sql!(seller_active), " AND NOT ", listing_sql!(active_blacklist), ")")
    };
    // 挂单当前冻结的服务代次：代管件取当前处分代（手动与自动重列各冻结一次），其余取登记值。
    (registered_epoch) => {
        "COALESCE((SELECT g.service_epoch
                   FROM public.consignment_custody_positions cp
                   JOIN public.consignment_disposition_generations g
                     ON g.position_id = cp.id AND g.generation = cp.current_generation
                   WHERE cp.listing_id = l.id), l.service_epoch)"
    };
    // 同上，对应当时冻结的卖家拉黑历史条数。
    (registered_blacklist_count) => {
        "COALESCE((SELECT cardinality(g.blacklist_baseline_ids)::bigint
                   FROM public.consignment_custody_positions cp
                   JOIN public.consignment_disposition_generations g
                     ON g.position_id = cp.id AND g.generation = cp.current_generation
                   WHERE cp.listing_id = l.id), l.blacklist_count_at_register)"
    };
    // 当前卖家资格与冻结的拉黑历史共同决定旧单资格。匿名挂单（000138）只看同名账户
    // 的拉黑事实；没有同名账户时 s 为空，当前拉黑为假、计数为零。
    (listing_seller_eligible) => {
        concat!(
            "(CASE WHEN l.seller_user_id IS NULL THEN NOT ", listing_sql!(active_blacklist),
            " ELSE ", listing_sql!(seller_eligible), " END",
            " AND ", listing_sql!(blacklist_count), " = ",
            listing_sql!(registered_blacklist_count), ")"
        )
    };
    // 仅当前且准入中的代次有效；单例缺失时关闭资格。
    (admitting_epoch) => {
        concat!(
            "COALESCE(c.admitting AND ", listing_sql!(registered_epoch), " = c.enabled_epoch, false)"
        )
    };
    // 当前态的截止等号即失效，时刻由调用者绑定。
    (unexpired, $as_of:literal) => {
        concat!("(l.expires_at > ", $as_of, "::timestamptz)")
    };
    // 尚未持久终结且占额度的挂单；available 仍占用卖家活动额度并排斥同件新登记。
    (stored_active) => {
        "l.state IN ('resolving', 'displayed', 'awaiting_deposit', 'available')"
    };
    // 未代管的活动态：v1 强制清退（`auto_close`）只能作用于这三态；代管态（含 `available`）的迁移
    // 归代管领域，不能进补扫候选，否则每轮都是必然失败的命令。
    (stored_unmanaged) => {
        "l.state IN ('resolving', 'displayed', 'awaiting_deposit')"
    };
    // 已核验发布的持久状态，仅用于目录与公开详情可见性（与写侧实物占用解耦）。
    (stored_published) => {
        "l.state IN ('displayed', 'awaiting_deposit')"
    };
    // 写侧同件实物占用谓词（[ST-P1-7]）：覆盖已发布、在途代管挂单、四个在库代管仓位状态，
    // 以及尚未释放的 consignment_equipment_claims 强占用，防止匿名直挂冒用 Bot 名劫持在管装备。
    (write_occupied) => {
        "(l.state IN ('displayed', 'awaiting_deposit', 'available', 'sale_pending', 'withdrawal_pending')
          OR EXISTS (
              SELECT 1 FROM public.consignment_custody_positions p
              WHERE p.listing_id = l.id
                AND p.state IN ('in_custody', 'committed', 'in_transit', 'reconcile')
          )
          OR EXISTS (
              SELECT 1 FROM public.consignment_equipment_claims ec
              LEFT JOIN public.consignment_deposit_reservations r ON r.id = ec.reservation_id
              LEFT JOIN public.consignment_custody_positions p ON p.id = ec.position_id
              WHERE ec.world_id = l.world_id
                AND ec.canonical_eid = l.external_equipment_id
                AND (
                    (ec.reservation_id IS NOT NULL AND r.listing_id = l.id)
                    OR (ec.position_id IS NOT NULL AND p.listing_id = l.id)
                )
          ))"
    };
    // 写侧占用过滤：仅纳入仍在解析中的挂单或满足 write_occupied 的同件占位记录。
    (write_occupant_filter) => {
        concat!("(l.state = 'resolving' OR ", listing_sql!(write_occupied), ")")
    };
    // 为带别名 l 的挂单补齐卖家 s 与准入单例 c。账户挂单的 s 由外键保证存在；匿名挂单的 s
    // 是自填名 lower 等值的本站账户（lower 唯一索引保证至多一个），可以为空。
    (eligibility_joins) => {
        " LEFT JOIN LATERAL (
              SELECT u.id, u.status, u.username FROM public.users u WHERE u.id = l.seller_user_id
              UNION ALL
              SELECT u.id, u.status, u.username FROM public.users u
              WHERE l.seller_user_id IS NULL AND lower(u.username) = lower(l.seller_game_name)
          ) s ON true
          LEFT JOIN public.consignment_lookup_control c ON c.id = 1 "
    };
    // 返回活动挂单最高优先级的强制原因码，持久终态及有效活动均为 NULL。
    (forced_reason, $as_of:literal) => {
        concat!(
            "(CASE WHEN NOT ", listing_sql!(stored_active), " THEN NULL::text
                   WHEN ", listing_sql!(collision), " THEN 'auction_lot_created'
                   WHEN NOT ", listing_sql!(listing_seller_eligible), " THEN 'seller_ineligible'
                   WHEN NOT ", listing_sql!(admitting_epoch), " THEN 'service_disabled'
                   -- 只有 resolving/displayed/awaiting_deposit 有待寄或展示 TTL；
                   -- available 无待寄 TTL，不能因历史 expires_at 被当成失效。
                   WHEN l.state IN ('resolving', 'displayed', 'awaiting_deposit')
                        AND NOT ", listing_sql!(unexpired, $as_of), " THEN CASE l.state
                       WHEN 'resolving' THEN 'lookup_deadline'
                       WHEN 'displayed' THEN 'display_expired'
                       WHEN 'awaiting_deposit' THEN 'deposit_expired' END
              END)"
        )
    };
    // 匿名按名额度的计数对象：自填名 lower 等值的匿名挂单，加上 username lower 等值的本站账户
    // 的账户挂单（lower 唯一索引保证至多一个账户；没有同名账户时子查询为 NULL，只数匿名挂单）。
    (anonymous_name_quota, $name:literal) => {
        concat!(
            "((l.seller_user_id IS NULL AND lower(l.seller_game_name) = lower(", $name, "))
              OR l.seller_user_id = (SELECT u.id FROM public.users u
                                     WHERE lower(u.username) = lower(", $name, ")))"
        )
    };
    // 跨世界活动额度与同件有效占用共用的谓词。
    (effective_active, $as_of:literal) => {
        concat!(
            "(", listing_sql!(stored_active), " AND ",
            listing_sql!(forced_reason, $as_of), " IS NULL)"
        )
    };
    // 目录和详情共用的谓词，要求当前快照确属本挂单。
    (public_visible, $as_of:literal) => {
        concat!(
            "(", listing_sql!(stored_published), " AND ", listing_sql!(effective_active, $as_of),
            " AND EXISTS (SELECT 1 FROM public.consignment_snapshots snapshot
                          WHERE snapshot.listing_id = l.id AND snapshot.id = l.current_snapshot_id))"
        )
    };
}
pub(crate) use listing_sql;
