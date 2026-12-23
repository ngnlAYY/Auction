-- 寄售 sale_pending 的三条新出边与季末取消预约（owner：auction-storage 的 consignment）。
--
-- 目的：
-- 1. 已成交待履约（sale_pending）的挂单此前只能因买家确领（closed / sold）或未付收回
--    （held_off_market / unpaid_recovered）离开。退款封闭、季末终结与已退款后的灭失都没有出口，
--    挂单永久停在 sale_pending。本迁移为它增加三条出边，各自绑定数据库事实：
--    - held_off_market / paid_returned：Admin 的 refund_returned 处置，原件已回到代管；
--    - closed / season_closed：position 已季末终结，且买家付款从未收到或已退款封闭；
--    - closed / loss_confirmed：同事务损失事实，且该成交已按 refund_lost 退款封闭。
-- 2. 季末关闭待寄挂单时要同事务取消它的预约并释放装备占用；预约退休守卫此前不认 season_close 命令。
--
-- 不变量 2、3、6：出边仍由行级守卫核对事实、由事件边约束限定 actor 与原因、由提交前的事件核对把
-- 挂单版本绑定到本事务的命令回执；缺任何一项都失败关闭。已收款未退款的成交不能借季末关闭。
-- “同事务”按顶层事务号比较（与既有守卫一致）：保存点内写入的行不满足，写入方须先释放保存点。
--
-- 与回执体的约定：season_close 回执的 closed_listing_ids 含被退休预约的挂单；refund_returned 的
-- resolve 回执带 listing_change{listing_id, listing_version, state}。
--
-- 四个对象的基线取自 head 库（pg_get_functiondef / pg_get_constraintdef），只追加上述分支，其余逐字
-- 保留。函数一律 CREATE OR REPLACE，保留既有 ACL 与 search_path；不建表、不动数据、不改权限。
-- 约束重建会校验既有事件行，新约束只放宽，既有行必然通过。
--
-- 等级：breaking。本迁移修改既有触发器函数与约束的语义，且放宽后会出现旧程序从不写入的状态迁移
-- （sale_pending 直接关闭或下架）；按规则不属于纯新增。旧程序在新库上的读写结果不变，无额外停机顺序。

-- 段 1.1：事件边约束，sale_pending 增加 paid_returned 下架、季末关闭与灭失关闭。
ALTER TABLE public.consignment_events
    DROP CONSTRAINT consignment_event_edge;
ALTER TABLE public.consignment_events
    ADD CONSTRAINT consignment_event_edge CHECK (
    CASE
        WHEN state_version = 1 THEN event_kind = 'registered' AND (actor_kind = ANY (ARRAY['public_user', 'anonymous'])) AND from_state IS NULL AND to_state = 'resolving' AND reason_code IS NULL
        WHEN from_state = ANY (ARRAY['resolving', 'displayed', 'awaiting_deposit']) THEN
        CASE event_kind
            WHEN 'repriced' THEN actor_kind = 'public_user' AND to_state = from_state AND reason_code IS NULL
            WHEN 'details_updated' THEN actor_kind = 'public_user' AND to_state = from_state AND reason_code IS NULL
            WHEN 'published' THEN actor_kind = 'worker' AND from_state = 'resolving' AND (to_state = ANY (ARRAY['displayed', 'awaiting_deposit'])) AND reason_code IS NULL
            WHEN 'rejected' THEN actor_kind = 'worker' AND from_state = 'resolving' AND to_state = 'rejected' AND (public.consignment_reason_state(reason_code) = ANY (ARRAY['rejected', 'rejected_with_snapshot']))
            WHEN 'expired' THEN actor_kind = 'system' AND to_state = 'expired' AND reason_code =
            CASE from_state
                WHEN 'resolving' THEN 'lookup_deadline'
                WHEN 'displayed' THEN 'display_expired'
                ELSE 'deposit_expired'
            END
            WHEN 'closed' THEN to_state = 'closed' AND
            CASE actor_kind
                WHEN 'public_user' THEN reason_code = 'seller_cancelled'
                WHEN 'admin' THEN reason_code = 'admin_delisted'
                WHEN 'system' THEN reason_code = ANY (ARRAY['auction_lot_created', 'seller_ineligible', 'service_disabled'])
                ELSE NULL::boolean
            END
            WHEN 'deposit_accepted' THEN (actor_kind = ANY (ARRAY['worker', 'admin', 'system'])) AND from_state = 'awaiting_deposit' AND to_state = 'deposit_accepted' AND reason_code IS NULL
            WHEN 'reservation_issued' THEN actor_kind = 'public_user' AND from_state = 'awaiting_deposit' AND to_state = 'awaiting_deposit' AND reason_code IS NULL
            WHEN 'reservation_retired' THEN actor_kind = 'worker' AND from_state = 'awaiting_deposit' AND to_state = 'awaiting_deposit' AND reason_code IS NULL
            WHEN 'season_closed' THEN (actor_kind = ANY (ARRAY['worker', 'system'])) AND to_state = 'closed' AND reason_code = 'season_closed'
            ELSE NULL::boolean
        END
        WHEN from_state = 'deposit_accepted' THEN
        CASE event_kind
            WHEN 'details_updated' THEN actor_kind = 'public_user' AND to_state = 'deposit_accepted' AND reason_code IS NULL
            WHEN 'available' THEN actor_kind = 'worker' AND to_state = 'available' AND reason_code IS NULL
            WHEN 'hold_set' THEN (actor_kind = ANY (ARRAY['admin', 'worker'])) AND to_state = 'held_off_market' AND (reason_code = ANY (ARRAY['unpaid_recovered', 'paid_returned', 'seller_ineligible', 'service_disabled', 'quota_blocked', 'operations_hold', 'review']))
            WHEN 'withdrawal_requested' THEN actor_kind = 'public_user' AND to_state = 'deposit_accepted' AND reason_code IS NULL
            WHEN 'withdrawal_pending' THEN actor_kind = 'worker' AND to_state = 'withdrawal_pending' AND reason_code IS NULL
            WHEN 'withdrawal_accepted' THEN (actor_kind = ANY (ARRAY['public_user', 'worker'])) AND to_state = 'withdrawal_pending' AND reason_code IS NULL
            WHEN 'season_closed' THEN (actor_kind = ANY (ARRAY['worker', 'system'])) AND to_state = 'closed' AND reason_code = 'season_closed'
            ELSE NULL::boolean
        END
        WHEN from_state = 'available' THEN
        CASE event_kind
            WHEN 'repriced' THEN actor_kind = 'public_user' AND to_state = 'available' AND reason_code IS NULL
            WHEN 'details_updated' THEN actor_kind = 'public_user' AND to_state = 'available' AND reason_code IS NULL
            WHEN 'purchased' THEN actor_kind = 'public_user' AND to_state = 'sale_pending' AND reason_code IS NULL
            WHEN 'offer_accepted' THEN actor_kind = 'public_user' AND to_state = 'sale_pending' AND reason_code IS NULL
            WHEN 'hold_set' THEN actor_kind = 'admin' AND to_state = 'held_off_market' AND (reason_code = ANY (ARRAY['unpaid_recovered', 'paid_returned', 'seller_ineligible', 'service_disabled', 'quota_blocked', 'operations_hold', 'review']))
            WHEN 'withdrawal_requested' THEN actor_kind = 'public_user' AND to_state = 'withdrawal_pending' AND reason_code IS NULL
            WHEN 'withdrawal_accepted' THEN (actor_kind = ANY (ARRAY['public_user', 'worker'])) AND to_state = 'withdrawal_pending' AND reason_code IS NULL
            WHEN 'loss_confirmed' THEN actor_kind = 'admin' AND to_state = 'closed' AND reason_code = 'loss_confirmed'
            WHEN 'season_closed' THEN (actor_kind = ANY (ARRAY['worker', 'system'])) AND to_state = 'closed' AND reason_code = 'season_closed'
            ELSE NULL::boolean
        END
        WHEN from_state = 'held_off_market' THEN
        CASE event_kind
            WHEN 'details_updated' THEN actor_kind = 'public_user' AND to_state = 'held_off_market' AND (reason_code = ANY (ARRAY['unpaid_recovered', 'paid_returned', 'seller_ineligible', 'service_disabled', 'quota_blocked', 'operations_hold', 'review']))
            WHEN 'hold_released' THEN actor_kind = 'admin' AND to_state = 'held_off_market' AND reason_code = 'review'
            WHEN 'hold_set' THEN actor_kind = 'admin' AND to_state = 'held_off_market' AND (reason_code = ANY (ARRAY['unpaid_recovered', 'paid_returned', 'seller_ineligible', 'service_disabled', 'quota_blocked', 'operations_hold', 'review']))
            WHEN 'withdrawal_requested' THEN actor_kind = 'public_user' AND to_state = 'held_off_market' AND (reason_code = ANY (ARRAY['unpaid_recovered', 'paid_returned', 'seller_ineligible', 'service_disabled', 'quota_blocked', 'operations_hold', 'review']))
            WHEN 'withdrawal_pending' THEN actor_kind = 'worker' AND to_state = 'withdrawal_pending' AND reason_code IS NULL
            WHEN 'relisted' THEN (actor_kind = ANY (ARRAY['public_user', 'worker'])) AND to_state = 'available' AND reason_code IS NULL
            WHEN 'withdrawal_accepted' THEN (actor_kind = ANY (ARRAY['public_user', 'worker'])) AND to_state = 'withdrawal_pending' AND reason_code IS NULL
            WHEN 'loss_confirmed' THEN actor_kind = 'admin' AND to_state = 'closed' AND reason_code = 'loss_confirmed'
            WHEN 'season_closed' THEN (actor_kind = ANY (ARRAY['worker', 'system'])) AND to_state = 'closed' AND reason_code = 'season_closed'
            ELSE NULL::boolean
        END
        WHEN from_state = 'sale_pending' THEN
        CASE event_kind
            WHEN 'closed' THEN actor_kind = 'worker' AND to_state = 'closed' AND reason_code = 'sold'
            WHEN 'hold_set' THEN to_state = 'held_off_market' AND (actor_kind = 'worker' AND reason_code = 'unpaid_recovered' OR actor_kind = 'admin' AND reason_code = 'paid_returned')
            WHEN 'loss_confirmed' THEN actor_kind = 'admin' AND to_state = 'closed' AND reason_code = 'loss_confirmed'
            WHEN 'season_closed' THEN (actor_kind = ANY (ARRAY['worker', 'system'])) AND to_state = 'closed' AND reason_code = 'season_closed'
            ELSE NULL::boolean
        END
        WHEN from_state = 'withdrawal_pending' THEN
        CASE event_kind
            WHEN 'withdrawn_delivered' THEN actor_kind = 'worker' AND to_state = 'closed' AND reason_code = 'withdrawn_delivered'
            WHEN 'season_closed' THEN (actor_kind = ANY (ARRAY['worker', 'system'])) AND to_state = 'closed' AND reason_code = 'season_closed'
            ELSE NULL::boolean
        END
        ELSE NULL::boolean
    END IS TRUE);

-- 段 1.2：挂单行级守卫，sale_pending 的三条新出边各自绑定事实。
CREATE OR REPLACE FUNCTION public.consignment_guard_listing()
 RETURNS trigger
 LANGUAGE plpgsql
 SET search_path TO 'pg_catalog'
AS $function$
BEGIN
    IF TG_OP = 'INSERT' THEN
        NEW.registration_xact_id := pg_current_xact_id();
        IF NEW.state_version <> 1 OR NEW.state <> 'resolving' THEN
            RAISE EXCEPTION '寄售挂单必须从登记版本开始'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
        RETURN NEW;
    END IF;

    IF ROW(OLD.id, OLD.seller_user_id, OLD.world_id, OLD.external_equipment_id, OLD.mode,
           OLD.pricing_version, OLD.fee_bps, OLD.service_epoch, OLD.blacklist_count_at_register,
           OLD.blacklist_baseline_ids, OLD.created_at, OLD.registration_xact_id)
       IS DISTINCT FROM
       ROW(NEW.id, NEW.seller_user_id, NEW.world_id, NEW.external_equipment_id, NEW.mode,
           NEW.pricing_version, NEW.fee_bps, NEW.service_epoch, NEW.blacklist_count_at_register,
           NEW.blacklist_baseline_ids, NEW.created_at, NEW.registration_xact_id)
       OR OLD.state NOT IN ('resolving', 'displayed', 'awaiting_deposit',
                            'deposit_accepted', 'available', 'held_off_market',
                            'withdrawal_pending', 'sale_pending')
       OR NEW.state_version <> OLD.state_version + 1
       OR NEW.updated_at < OLD.updated_at THEN
        RAISE EXCEPTION '寄售挂单身份、版本或时间变化不合法'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
    END IF;

    -- 旧解析/展示/待寄期限仍按锁后数据库时刻比较；新代管态保留历史 expires_at 但不作 TTL。
    IF OLD.state IN ('resolving', 'displayed', 'awaiting_deposit')
       AND NEW.updated_at >= OLD.expires_at
       AND NEW.state <> 'expired'
       AND NOT (NEW.state = 'closed' AND NEW.reason_code IN (
           'auction_lot_created', 'seller_ineligible', 'service_disabled',
           'season_closed')) THEN
        RAISE EXCEPTION '寄售挂单在旧截止后不能继续发布或迁移'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
    END IF;

    IF NEW.state = OLD.state THEN
        IF NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
           OR NEW.expires_at <> OLD.expires_at THEN
            RAISE EXCEPTION '寄售同态增版不能替换快照或期限'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
        -- 不变量 6：同态增版不能改写原因。held_off_market 只允许运营止售与解除
        -- 产生的 operations_hold/review，具体命令与回执原因由事件触发器逐项绑定。
        IF NEW.reason_code IS DISTINCT FROM OLD.reason_code
           AND NOT (OLD.state = 'held_off_market'
                    AND NEW.reason_code IN ('operations_hold', 'review')) THEN
            RAISE EXCEPTION '寄售同态增版不能改写挂单原因'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
    ELSIF OLD.state = 'resolving' THEN
        IF NEW.state IN ('displayed', 'awaiting_deposit') THEN
            IF NEW.price <> OLD.price OR NEW.expires_at <= NEW.updated_at THEN
                RAISE EXCEPTION '寄售发布不能改价或用已到期的期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state IN ('rejected', 'expired') THEN
            IF NEW.price <> OLD.price OR NEW.expires_at <> OLD.expires_at THEN
                RAISE EXCEPTION '寄售拒挂或到期不能改价或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
            IF NEW.state = 'expired' AND NEW.updated_at < OLD.expires_at THEN
                RAISE EXCEPTION '寄售解析态不能早于旧截止到期'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'closed' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NULL
               OR NEW.reason_code NOT IN (
                   'auction_lot_created', 'seller_ineligible', 'service_disabled',
                   'seller_cancelled', 'admin_delisted', 'season_closed') THEN
                RAISE EXCEPTION '寄售关闭不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSE
            RAISE EXCEPTION '寄售解析态不能迁移到该状态'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
    ELSIF OLD.state IN ('displayed', 'awaiting_deposit') THEN
        IF NEW.state IN ('expired', 'closed') THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at THEN
                RAISE EXCEPTION '寄售展示态终结不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
            IF NEW.state = 'expired' AND NEW.updated_at < OLD.expires_at THEN
                RAISE EXCEPTION '寄售展示态不能早于旧截止到期'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF OLD.state = 'awaiting_deposit' AND NEW.state = 'deposit_accepted' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NOT NULL THEN
                RAISE EXCEPTION '寄售整封接受不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSE
            RAISE EXCEPTION '寄售展示态不能迁移到该状态'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
    ELSIF OLD.state = 'deposit_accepted' THEN
        IF NEW.state = 'withdrawal_pending' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NOT NULL THEN
                RAISE EXCEPTION '寄售取得后撤回不能改价、快照、期限或原因'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'available' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at OR NEW.reason_code IS NOT NULL THEN
                RAISE EXCEPTION '寄售取得后上架不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'held_off_market' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code NOT IN (
                   'unpaid_recovered', 'paid_returned', 'seller_ineligible', 'service_disabled',
                   'quota_blocked', 'operations_hold', 'review') THEN
                RAISE EXCEPTION '寄售取得后下架原因或字段不合法'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'closed' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS DISTINCT FROM 'season_closed' THEN
                RAISE EXCEPTION '寄售取得后关闭只能因季末且不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSE
            RAISE EXCEPTION '寄售已接受态不能迁移到该状态'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
    ELSIF OLD.state = 'available' THEN
        IF NEW.state = 'sale_pending' THEN
            -- 购买（000136）：同事务必须已写入本挂单的 Sale 合同，且 position 已进入 committed。
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NOT NULL
               OR NOT EXISTS (
                   SELECT 1 FROM public.consignment_contracts AS contract
                   JOIN public.consignment_custody_positions AS position_row
                     ON position_row.id = contract.position_id
                   WHERE contract.listing_id = NEW.id AND contract.kind = 'sale'
                     AND contract.xmin = pg_current_xact_id()::xid
                     AND position_row.state = 'committed'
                     AND position_row.xmin = pg_current_xact_id()::xid
               ) THEN
                RAISE EXCEPTION '寄售购买必须同事务写入 Sale 合同与已承诺 position，且不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'held_off_market' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code NOT IN (
                   'unpaid_recovered', 'paid_returned', 'seller_ineligible', 'service_disabled',
                   'quota_blocked', 'operations_hold', 'review') THEN
                RAISE EXCEPTION '寄售可售态下架原因或字段不合法'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'withdrawal_pending' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NOT NULL THEN
                RAISE EXCEPTION '寄售可售态撤回不能改价、快照、期限或原因'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'closed' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NULL
               OR NEW.reason_code NOT IN ('season_closed', 'loss_confirmed')
               OR (NEW.reason_code = 'loss_confirmed'
                   AND NOT public.c7_listing_loss_in_xact(NEW.id)) THEN
                -- 已证灭失（000137）：同事务的损失事实已把 position 推到 lost；事件与命令由事件核对绑定。
                RAISE EXCEPTION '寄售可售态关闭只能因季末或已证灭失，且不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSE
            RAISE EXCEPTION '寄售可售态不能迁移到该状态'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
    ELSIF OLD.state = 'held_off_market' THEN
        IF NEW.state = 'withdrawal_pending' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NOT NULL THEN
                RAISE EXCEPTION '寄售下架态撤回不能改价、快照、期限或原因'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'available' THEN
            -- 重列（000137）：价格、快照与期限不变且清空下架原因；同事务的重列命令、g+1 重列代与
            -- relisted 事件由 consignment_check_listing_event 逐项绑定（不变量 2、3）。
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NOT NULL THEN
                RAISE EXCEPTION '寄售重列不能改价、快照或期限，且必须清空下架原因'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'closed' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NULL
               OR NEW.reason_code NOT IN ('season_closed', 'loss_confirmed')
               OR (NEW.reason_code = 'loss_confirmed'
                   AND NOT public.c7_listing_loss_in_xact(NEW.id)) THEN
                RAISE EXCEPTION '寄售已下架态关闭只能因季末或已证灭失，且不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSE
            RAISE EXCEPTION '寄售已下架态不能迁移到该状态'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
    ELSIF OLD.state = 'sale_pending' THEN
        -- 成交（000136）：只有买家确领原件（position 同事务进入 handed_over）才关闭为 sold。
        -- 000171 新增三条出边，各自绑定事实（不变量 2、3、6）：季末关闭、已退款后的已证灭失关闭，
        -- 以及原件已回到代管的退款下架；事件与回执由 consignment_check_listing_event 绑定命令。
        -- “同事务”一律指顶层事务号：保存点内写入的行不满足，写入方须先释放保存点。
        IF NEW.state = 'closed' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NULL
               OR NEW.reason_code NOT IN ('sold', 'season_closed', 'loss_confirmed') THEN
                RAISE EXCEPTION '寄售已成交待履约态关闭只能因成交、季末或已证灭失，且不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
            IF NEW.reason_code = 'sold' THEN
                IF NOT EXISTS (
                    SELECT 1 FROM public.consignment_custody_positions AS position_row
                    WHERE position_row.listing_id = NEW.id AND position_row.state = 'handed_over'
                      AND position_row.xmin = pg_current_xact_id()::xid
                ) THEN
                    RAISE EXCEPTION '寄售成交关闭必须同事务确领原件，且不能改价、快照或期限'
                        USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
                END IF;
            ELSIF NEW.reason_code = 'season_closed' THEN
                -- 季末关闭：position 已终结为 season_ended，且本挂单没有仍持有买家付款的 Sale——
                -- 要么从未收款，要么已转换为买家退款并有 refund_closed 封闭事实。已收款未退款的
                -- 成交不得借季末关闭（资金责任未了结）。
                IF NOT EXISTS (
                       SELECT 1 FROM public.consignment_custody_positions AS position_row
                       WHERE position_row.listing_id = NEW.id
                         AND position_row.state = 'season_ended'
                   )
                   OR EXISTS (
                       SELECT 1 FROM public.consignment_contracts AS contract
                       JOIN public.consignment_funded_sales AS funded
                         ON funded.contract_id = contract.contract_id
                       WHERE contract.listing_id = NEW.id AND contract.kind = 'sale'
                         AND (funded.disposition <> 'refund_converted'
                              OR NOT EXISTS (
                                  SELECT 1 FROM public.consignment_sale_closures AS closure
                                  WHERE closure.contract_id = contract.contract_id
                                    AND closure.closure_kind = 'refund_closed'
                              ))
                   ) THEN
                    RAISE EXCEPTION '寄售已成交待履约态季末关闭要求 position 已季末终结，且买家付款从未收到或已退款封闭'
                        USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
                END IF;
            ELSE
                -- 已证灭失：同事务的损失事实已把 position 推到 lost（与可售、已下架态同一判据），
                -- 且当前处分代的 Sale 已按 refund_lost 退款并封闭——买家权利先了结，才允许关闭挂单。
                IF NOT public.c7_listing_loss_in_xact(NEW.id)
                   OR NOT EXISTS (
                       SELECT 1 FROM public.consignment_contracts AS contract
                       JOIN public.consignment_custody_positions AS position_row
                         ON position_row.id = contract.position_id
                       JOIN public.consignment_sale_closures AS closure
                         ON closure.contract_id = contract.contract_id
                       JOIN public.consignment_order_resolutions AS resolution
                         ON resolution.contract_id = contract.contract_id
                       WHERE contract.listing_id = NEW.id AND contract.kind = 'sale'
                         AND position_row.current_generation = contract.generation
                         AND closure.closure_kind = 'refund_closed'
                         AND resolution.action = 'refund_lost'
                   ) THEN
                    RAISE EXCEPTION '寄售已成交待履约态灭失关闭要求同事务损失事实，且该成交已按灭失退款封闭'
                        USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
                END IF;
            END IF;
        ELSIF NEW.state = 'held_off_market' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NULL
               OR NEW.reason_code NOT IN ('unpaid_recovered', 'paid_returned') THEN
                RAISE EXCEPTION '寄售已成交待履约态下架只能因未付收回或退款退回，且不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
            IF NEW.reason_code = 'unpaid_recovered' THEN
                -- 未付收回（7A-2）：同事务必须已写入本挂单 Sale 的处置行（关闭原买方交割、挂单效果为
                -- held_unpaid_recovered）与 cancelled_unpaid 封闭事实；事件与回执由 consignment_check_listing_event
                -- 绑定 worker 的 resolve_return 命令（不变量 2、3、6）。
                IF NOT EXISTS (
                    SELECT 1 FROM public.consignment_return_dispositions AS disposition
                    JOIN public.consignment_contracts AS contract
                      ON contract.contract_id = disposition.contract_id
                    JOIN public.consignment_sale_closures AS closure
                      ON closure.contract_id = contract.contract_id
                    WHERE contract.listing_id = NEW.id AND contract.kind = 'sale'
                      AND disposition.listing_effect = 'held_unpaid_recovered'
                      AND disposition.buyer_right IN ('close_at_limit', 'terminate_unpaid')
                      AND closure.closure_kind = 'cancelled_unpaid'
                      AND disposition.xmin = pg_current_xact_id()::xid
                      AND closure.xmin = pg_current_xact_id()::xid
                ) THEN
                    RAISE EXCEPTION '寄售未付收回下架必须同事务写入处置行与未付取消封闭，且不能改价、快照或期限'
                        USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
                END IF;
            ELSE
                -- 退款退回（refund_returned）：同事务写入当前处分代 Sale 的 refund_closed 封闭事实与
                -- refund_returned 处置记录，且原件确已回到代管（从未离库或已被精确收回并消费）。
                IF NOT EXISTS (
                    SELECT 1 FROM public.consignment_contracts AS contract
                    JOIN public.consignment_custody_positions AS position_row
                      ON position_row.id = contract.position_id
                    JOIN public.consignment_sale_closures AS closure
                      ON closure.contract_id = contract.contract_id
                    JOIN public.consignment_order_resolutions AS resolution
                      ON resolution.contract_id = contract.contract_id
                    WHERE contract.listing_id = NEW.id AND contract.kind = 'sale'
                      AND position_row.current_generation = contract.generation
                      AND closure.closure_kind = 'refund_closed'
                      AND closure.xmin = pg_current_xact_id()::xid
                      AND resolution.action = 'refund_returned'
                      AND resolution.xmin = pg_current_xact_id()::xid
                      AND public.c7_sale_original_back(contract.contract_id)
                ) THEN
                    RAISE EXCEPTION '寄售退款退回下架必须同事务写入退款封闭与 refund_returned 处置，且原件已回到代管'
                        USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
                END IF;
            END IF;
        ELSE
            RAISE EXCEPTION '寄售已成交待履约态不能迁移到该状态'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
    ELSIF OLD.state = 'withdrawal_pending' THEN
        IF NEW.state = 'closed' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS NULL
               OR NEW.reason_code NOT IN ('season_closed', 'withdrawn_delivered')
               OR (NEW.reason_code = 'withdrawn_delivered'
                   AND NOT public.c7_listing_withdrawn_in_xact(NEW.id)) THEN
                -- 已证原卖家领取（000137）：同事务必须写入 consignment_withdrawn 交接边。
                RAISE EXCEPTION '寄售撤回态关闭只能因季末或已证原卖家领取，且不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSE
            RAISE EXCEPTION '寄售撤回态不能迁移到该状态'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
        END IF;
    END IF;

    -- 000137 起 withdrawn_delivered 与 loss_confirmed 由上面各自的分支放行并绑定同事务事实，不再有恒拒尾段。
    RETURN NEW;
END
$function$;

-- 段 1.3：事件与命令核对，hold_set 增加 refund_returned 处置回执；season_closed 与 loss_confirmed
-- 的既有分支只按命令与回执判定，不依赖起始态，保持不变。
CREATE OR REPLACE FUNCTION public.consignment_check_listing_event()
 RETURNS trigger
 LANGUAGE plpgsql
 SET search_path TO 'pg_catalog'
AS $function$
DECLARE
    previous_state text;
    previous_reason text;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        previous_state := OLD.state;
        previous_reason := OLD.reason_code;
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM public.consignment_events AS e
        JOIN public.consignment_commands AS c ON c.command_id = e.command_id
        WHERE e.listing_id = NEW.id AND e.state_version = NEW.state_version
          AND e.from_state IS NOT DISTINCT FROM previous_state AND e.to_state = NEW.state
          AND e.reason_code IS NOT DISTINCT FROM NEW.reason_code AND e.price = NEW.price
          AND e.occurred_at = NEW.updated_at
          AND c.xmin = pg_current_xact_id()::xid
          AND (
            (
                c.schema_version = 1
                AND (
                    (c.listing_id = NEW.id
                      AND (c.result_status >= 400 OR (
                          c.result_body->>'listing_version' = NEW.state_version::text
                          AND c.result_body->>'state' = NEW.state
                          AND (c.result_body->'price' = 'null'::jsonb
                               OR c.result_body->>'price' = NEW.price::text)
                          AND (c.operation NOT IN ('apply_lookup', 'auto_close') OR (
                              (c.result_body->>'expires_at')::timestamptz = NEW.expires_at
                              AND c.result_body->>'reason_code' IS NOT DISTINCT FROM NEW.reason_code
                              AND c.result_body->>'disposition' = e.event_kind
                          ))
                      ))
                      AND CASE e.event_kind
                            WHEN 'registered' THEN c.operation = 'register' AND c.result_status = 202
                                AND CASE c.actor_kind
                                    WHEN 'anonymous' THEN NEW.seller_user_id IS NULL
                                        AND c.actor_ref = NEW.seller_game_name
                                    ELSE c.actor_ref = NEW.seller_user_id::text
                                END
                                AND c.result_body->>'price' = NEW.price::text
                                AND EXISTS (
                                    SELECT 1 FROM public.consignment_replay_keys AS k
                                    WHERE k.id = c.replay_key_id AND k.write_current
                                )
                            WHEN 'repriced' THEN c.operation = 'reprice'
                                AND c.actor_ref = NEW.seller_user_id::text
                                AND c.result_body->>'disposition' = 'repriced'
                            WHEN 'published' THEN c.operation = 'apply_lookup'
                                AND c.result_status = 200
                                AND EXISTS (
                                    SELECT 1 FROM public.consignment_snapshots AS s
                                    WHERE s.id = NEW.current_snapshot_id AND s.tradeable
                                )
                            WHEN 'rejected' THEN c.operation = 'apply_lookup'
                                AND c.result_status = 200
                            WHEN 'expired' THEN
                                c.operation IN ('auto_close', 'apply_lookup')
                                OR c.result_code = 'listing_not_active'
                            WHEN 'closed' THEN CASE e.actor_kind
                                WHEN 'public_user' THEN c.operation = 'withdraw'
                                    AND c.result_status = 200
                                    AND c.actor_ref = NEW.seller_user_id::text
                                WHEN 'admin' THEN c.operation = 'admin_delist'
                                    AND c.result_status = 200
                                WHEN 'system' THEN
                                    c.operation IN ('auto_close', 'apply_lookup')
                                    OR c.result_code = 'listing_not_active'
                                ELSE false END
                            ELSE false END
                    )
                    OR (e.actor_kind = 'system' AND e.event_kind IN ('expired', 'closed')
                        AND c.operation IN ('register', 'apply_lookup')
                        AND c.listing_id IS DISTINCT FROM NEW.id
                        AND (
                            (c.listing_id IS NULL AND c.operation = 'register'
                                AND c.result_status >= 400)
                            OR EXISTS (
                                SELECT 1 FROM public.consignment_listings AS target
                                WHERE target.id = c.listing_id AND target.world_id = NEW.world_id
                                  AND target.external_equipment_id = NEW.external_equipment_id
                            )
                        )
                    )
                )
            )
            OR (e.actor_kind = 'system' AND e.event_kind IN ('expired', 'closed')
                AND c.schema_version = 1
                AND c.operation IN ('register', 'apply_lookup')
                AND c.listing_id IS DISTINCT FROM NEW.id
                AND (
                    (c.listing_id IS NULL AND c.operation = 'register' AND c.result_status >= 400)
                    OR EXISTS (
                        SELECT 1 FROM public.consignment_listings AS target
                        WHERE target.id = c.listing_id AND target.world_id = NEW.world_id
                          AND target.external_equipment_id = NEW.external_equipment_id
                    )
                )
            )
            OR (
                c.schema_version = 2
                AND CASE e.event_kind
                    WHEN 'details_updated' THEN
                        c.operation = 'update_details' AND c.actor_kind = 'public_user'
                        AND c.listing_id = NEW.id AND c.actor_ref = NEW.seller_user_id::text
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'disposition' = 'details_updated'
                        AND NEW.reason_code IS NOT DISTINCT FROM previous_reason
                    WHEN 'offer_accepted' THEN
                        c.operation = 'accept_offer' AND c.actor_kind = 'public_user'
                        AND c.listing_id = NEW.id AND c.actor_ref = NEW.seller_user_id::text
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'disposition' = 'offer_accepted'
                        AND NEW.reason_code IS NULL
                        AND EXISTS (
                            SELECT 1 FROM public.consignment_contracts AS contract
                            WHERE contract.contract_id = (c.result_body->>'contract_id')::uuid
                              AND contract.listing_id = NEW.id AND contract.kind = 'sale'
                              AND contract.origin_command_id = c.command_id
                        )
                    WHEN 'purchased' THEN
                        c.operation = 'purchase' AND c.actor_kind = 'public_user'
                        AND c.listing_id = NEW.id
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'disposition' = 'purchased'
                        AND NEW.reason_code IS NULL
                        AND EXISTS (
                            SELECT 1 FROM public.consignment_contracts AS contract
                            WHERE contract.contract_id = (c.result_body->>'contract_id')::uuid
                              AND contract.listing_id = NEW.id AND contract.kind = 'sale'
                              AND contract.origin_command_id = c.command_id
                        )
                    WHEN 'repriced' THEN
                        c.operation = 'reprice' AND c.actor_kind = 'public_user'
                        AND c.listing_id = NEW.id AND c.actor_ref = NEW.seller_user_id::text
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'price' = NEW.price::text
                        AND c.result_body->>'disposition' = 'repriced'
                    WHEN 'reservation_issued' THEN
                        c.operation = 'issue_reservation' AND c.actor_kind = 'public_user'
                        AND c.listing_id = NEW.id AND c.actor_ref = NEW.seller_user_id::text
                        AND NEW.reason_code IS NOT DISTINCT FROM previous_reason
                    WHEN 'reservation_retired' THEN
                        c.operation = 'expire_reservation' AND c.actor_kind = 'worker'
                        AND c.target_kind = 'reservation'
                        AND c.target_id = (c.result_body->>'reservation_id')::uuid
                        AND c.result_body->>'disposition' = 'reservation_retired'
                        AND NEW.reason_code IS NOT DISTINCT FROM previous_reason
                        AND EXISTS (
                            SELECT 1 FROM public.consignment_deposit_reservations AS reservation
                            WHERE reservation.id = c.target_id
                              AND reservation.listing_id = NEW.id
                              AND reservation.state = 'retired'
                              AND reservation.last_command_id = c.command_id
                        )
                    WHEN 'deposit_accepted' THEN
                        ((c.operation = 'decide_envelope' AND c.actor_kind = 'worker')
                         OR (c.operation = 'release_quarantine'
                             AND c.actor_kind IN ('admin', 'system')))
                        AND EXISTS (
                            SELECT 1 FROM jsonb_array_elements(
                                COALESCE(c.result_body->'listing_changes', '[]'::jsonb)) AS change
                            WHERE change->>'listing_id' = NEW.id::text
                              AND change->>'listing_version' = NEW.state_version::text
                              AND change->>'state' = NEW.state
                        )
                    WHEN 'available' THEN
                        c.operation = 'apply_mail_proof' AND c.actor_kind = 'worker'
                        AND EXISTS (
                            SELECT 1 FROM jsonb_array_elements(
                                COALESCE(c.result_body->'listing_changes', '[]'::jsonb)) AS change
                            WHERE change->>'listing_id' = NEW.id::text
                              AND change->>'listing_version' = NEW.state_version::text
                              AND change->>'state' = NEW.state
                        )
                    WHEN 'withdrawal_pending' THEN
                        c.operation = 'apply_mail_proof' AND c.actor_kind = 'worker'
                        AND EXISTS (
                            SELECT 1 FROM jsonb_array_elements(
                                COALESCE(c.result_body->'listing_changes', '[]'::jsonb)) AS change
                            WHERE change->>'listing_id' = NEW.id::text
                              AND change->>'listing_version' = NEW.state_version::text
                              AND change->>'state' = NEW.state
                        )
                        AND EXISTS (
                            SELECT 1 FROM jsonb_array_elements(
                                COALESCE(c.result_body->'custody_changes', '[]'::jsonb)) AS custody
                            WHERE custody->>'listing_id' = NEW.id::text
                              AND custody->>'listing_version' = NEW.state_version::text
                              AND custody->>'state' = NEW.state
                              AND custody->>'held_reason' IS NULL
                        )
                    WHEN 'hold_set' THEN
                        (
                            (c.operation = 'admin_delist' AND c.actor_kind = 'admin'
                             AND c.listing_id = NEW.id
                             AND c.result_body->>'listing_version' = NEW.state_version::text
                             AND c.result_body->>'state' = NEW.state
                             AND c.result_body->>'disposition' = 'hold_set'
                             AND NEW.reason_code = 'operations_hold'
                             AND c.result_body->>'held_reason' = NEW.reason_code)
                            OR
                            (c.operation = 'apply_mail_proof' AND c.actor_kind = 'worker'
                             AND NEW.reason_code IN (
                                 'review', 'operations_hold', 'seller_ineligible',
                                 'service_disabled', 'quota_blocked')
                             AND EXISTS (
                                 SELECT 1 FROM jsonb_array_elements(
                                     COALESCE(c.result_body->'listing_changes', '[]'::jsonb)) AS change
                                 WHERE change->>'listing_id' = NEW.id::text
                                   AND change->>'listing_version' = NEW.state_version::text
                                   AND change->>'state' = NEW.state
                             )
                             AND EXISTS (
                                 SELECT 1 FROM jsonb_array_elements(
                                     COALESCE(c.result_body->'custody_changes', '[]'::jsonb)) AS custody
                                 WHERE custody->>'listing_id' = NEW.id::text
                                   AND custody->>'listing_version' = NEW.state_version::text
                                   AND custody->>'state' = NEW.state
                                   AND custody->>'held_reason' = NEW.reason_code
                             ))
                            OR
                            (c.operation = 'resolve_return' AND c.actor_kind = 'worker'
                             AND e.actor_kind = 'worker'
                             AND NEW.reason_code = 'unpaid_recovered'
                             AND EXISTS (
                                 SELECT 1 FROM jsonb_array_elements(
                                     COALESCE(c.result_body->'listing_changes', '[]'::jsonb)) AS change
                                 WHERE change->>'listing_id' = NEW.id::text
                                   AND change->>'listing_version' = NEW.state_version::text
                                   AND change->>'state' = NEW.state
                                   AND change->>'hold_reason' = NEW.reason_code
                             ))
                            OR
                            -- 000171：退款退回下架只认 Admin 的 refund_returned 处置回执，回执里的
                            -- listing_change 逐项对上本挂单的新版本与状态（不变量 3、6）。
                            (c.operation = 'resolve' AND c.actor_kind = 'admin'
                             AND e.actor_kind = 'admin'
                             AND c.target_kind = 'contract'
                             AND NEW.reason_code = 'paid_returned'
                             AND c.result_body->>'action' = 'refund_returned'
                             AND c.result_body->'listing_change'->>'listing_id' = NEW.id::text
                             AND c.result_body->'listing_change'->>'listing_version'
                                 = NEW.state_version::text
                             AND c.result_body->'listing_change'->>'state' = NEW.state
                             AND EXISTS (
                                 SELECT 1 FROM public.consignment_contracts AS contract
                                 WHERE contract.contract_id = c.target_id
                                   AND contract.listing_id = NEW.id AND contract.kind = 'sale'
                             ))
                        )
                    WHEN 'hold_released' THEN
                        c.operation = 'release_hold' AND c.actor_kind = 'admin'
                        AND c.listing_id = NEW.id
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'disposition' = 'hold_released'
                        AND NEW.reason_code = 'review'
                        AND c.result_body->>'held_reason' = NEW.reason_code
                    WHEN 'withdrawal_requested' THEN
                        c.operation = 'withdraw' AND c.actor_kind = 'public_user'
                        AND c.listing_id = NEW.id
                        AND (NEW.seller_user_id IS NOT NULL OR EXISTS (
                            SELECT 1 FROM public.users AS same_name
                            WHERE same_name.id::text = c.actor_ref
                              AND lower(same_name.username) = lower(NEW.seller_game_name)
                        ))
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'disposition' = 'withdrawal_requested'
                        AND NEW.reason_code IS NOT DISTINCT FROM previous_reason
                    WHEN 'closed' THEN
                        (
                            (
                                (c.operation = 'withdraw' AND c.actor_kind = 'public_user'
                                 AND c.listing_id = NEW.id
                                 AND (NEW.seller_user_id IS NOT NULL OR EXISTS (
                                     SELECT 1 FROM public.users AS same_name
                                     WHERE same_name.id::text = c.actor_ref
                                       AND lower(same_name.username) = lower(NEW.seller_game_name)
                                 )))
                                OR
                                (c.operation = 'admin_delist' AND c.actor_kind = 'admin'
                                 AND c.listing_id = NEW.id)
                            )
                            AND c.result_body->>'listing_id' = NEW.id::text
                            AND c.result_body->>'listing_version' = NEW.state_version::text
                            AND c.result_body->>'state' = NEW.state
                            AND c.result_body->>'disposition' = 'closed'
                        )
                        OR
                        (
                            c.operation = 'prove_handoff' AND c.actor_kind = 'worker'
                            AND NEW.reason_code = 'sold'
                            AND c.result_body->>'listing_id' = NEW.id::text
                            AND c.result_body->>'listing_version' = NEW.state_version::text
                            AND c.result_body->>'state' = NEW.state
                            AND c.result_body->>'disposition' = 'original_claimed'
                        )
                    WHEN 'relisted' THEN
                        ((c.operation = 'relist' AND c.actor_kind = 'public_user'
                          AND c.actor_ref = NEW.seller_user_id::text)
                         OR (c.operation = 'auto_relist' AND c.actor_kind = 'worker'))
                        AND e.actor_kind = c.actor_kind
                        AND c.listing_id = NEW.id
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'price' = NEW.price::text
                        AND c.result_body->>'disposition' = 'relisted'
                        AND NEW.reason_code IS NULL
                        AND EXISTS (
                            SELECT 1 FROM public.consignment_disposition_generations AS successor
                            JOIN public.consignment_custody_positions AS position_row
                              ON position_row.id = successor.position_id
                            WHERE position_row.listing_id = NEW.id
                              AND successor.purpose = 'relist'
                              AND successor.generation::text = c.result_body->>'generation'
                              AND successor.created_command_id = c.command_id
                              AND successor.xmin = pg_current_xact_id()::xid
                        )
                    WHEN 'withdrawal_accepted' THEN
                        (
                            (c.operation = 'withdraw' AND c.actor_kind = 'public_user'
                             AND c.actor_ref = NEW.seller_user_id::text)
                            OR (c.operation = 'fulfill_withdraw_intent' AND c.actor_kind = 'worker')
                        )
                        AND c.listing_id = NEW.id
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'disposition' = 'withdrawal_accepted'
                        AND NEW.reason_code IS NULL
                        AND EXISTS (
                            SELECT 1 FROM public.consignment_contracts AS contract
                            WHERE contract.contract_id = (c.result_body->>'contract_id')::uuid
                              AND contract.listing_id = NEW.id AND contract.kind = 'withdrawal'
                              AND contract.origin_command_id = c.command_id
                        )
                    WHEN 'loss_confirmed' THEN
                        c.operation = 'confirm_position_loss' AND c.actor_kind = 'admin'
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'disposition' = 'position_loss_recorded'
                        AND NEW.reason_code = 'loss_confirmed'
                        AND EXISTS (
                            SELECT 1 FROM public.consignment_loss_facts AS fact
                            WHERE fact.loss_fact_id = (c.result_body->>'loss_fact_id')::uuid
                              AND fact.listing_id = NEW.id AND fact.origin_command_id = c.command_id
                        )
                    WHEN 'withdrawn_delivered' THEN
                        c.operation = 'prove_handoff' AND c.actor_kind = 'worker'
                        AND NEW.reason_code = 'withdrawn_delivered'
                        AND c.result_body->>'listing_id' = NEW.id::text
                        AND c.result_body->>'listing_version' = NEW.state_version::text
                        AND c.result_body->>'state' = NEW.state
                        AND c.result_body->>'disposition' = 'original_claimed'
                    WHEN 'season_closed' THEN
                        c.operation = 'season_close' AND c.actor_kind = 'worker'
                        AND c.target_kind = 'season'
                        AND EXISTS (
                            SELECT 1 FROM jsonb_array_elements_text(
                                COALESCE(c.result_body->'closed_listing_ids', '[]'::jsonb))
                                AS closed(value)
                            WHERE value = NEW.id::text
                        )
                    ELSE false END
            )
          )
    ) THEN
        RAISE EXCEPTION '寄售挂单版本缺少同事务的匹配事件或命令'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_version_event';
    END IF;
    RETURN NULL;
END
$function$;

-- 段 2：预约退休守卫，取消原因增加季末关闭命令。
CREATE OR REPLACE FUNCTION public.c4_reservation_retirement_command_ok(p_reservation_id uuid, p_listing_id uuid, p_state text, p_reason text, p_command_id uuid)
 RETURNS boolean
 LANGUAGE sql
 SET search_path TO 'pg_catalog'
AS $function$
    SELECT EXISTS (
        SELECT 1
        FROM public.consignment_commands AS command_row
        WHERE command_row.command_id = p_command_id
          AND command_row.xmin = pg_current_xact_id()::xid
          AND (
              (command_row.result_status < 400
               AND command_row.result_code = 'ok'
               AND (
                   (p_state = 'retired'
                    AND p_reason IN ('expired', 'identity_lost', 'service_disabled')
                    AND command_row.operation = 'expire_reservation'
                    AND command_row.target_kind = 'reservation'
                    AND command_row.target_id = p_reservation_id
                    AND command_row.result_body->>'disposition' = 'reservation_retired'
                    AND command_row.result_body->>'reservation_id' = p_reservation_id::text)
                   OR (p_state = 'retired' AND p_reason = 'cancelled'
                       AND (
                           (command_row.schema_version = 2
                            AND command_row.operation = 'withdraw'
                            AND command_row.target_kind = 'listing'
                            AND command_row.target_id = p_listing_id
                            AND command_row.result_body->>'disposition' IN (
                                'withdrawal_requested', 'closed')
                            AND command_row.result_body->>'listing_id' = p_listing_id::text)
                           OR (command_row.schema_version = 1
                               AND command_row.operation = 'withdraw'
                               AND command_row.listing_id = p_listing_id
                               AND command_row.result_body->>'disposition' = 'closed'
                               AND command_row.result_body->>'listing_id' = p_listing_id::text)
                       ))
                   OR (p_state = 'retired' AND p_reason = 'cancelled'
                       AND (
                           (command_row.schema_version = 2
                            AND command_row.operation = 'admin_delist'
                            AND command_row.target_kind = 'listing'
                            AND command_row.target_id = p_listing_id
                            AND command_row.result_body->>'disposition' IN ('closed', 'hold_set')
                            AND command_row.result_body->>'listing_id' = p_listing_id::text)
                           OR (command_row.schema_version = 1
                               AND command_row.operation = 'admin_delist'
                               AND command_row.listing_id = p_listing_id
                               AND command_row.result_body->>'disposition' = 'closed'
                               AND command_row.result_body->>'listing_id' = p_listing_id::text)
                       ))
                   -- 000171：季末关闭待寄挂单时取消其预约。只认本事务 worker 的 season_close 命令，
                   -- 且回执的 closed_listing_ids 含该预约的挂单（不变量 3、6）。
                   OR (p_state = 'retired' AND p_reason = 'cancelled'
                       AND command_row.schema_version = 2
                       AND command_row.operation = 'season_close'
                       AND command_row.actor_kind = 'worker'
                       AND command_row.target_kind = 'season'
                       AND EXISTS (
                           SELECT 1 FROM jsonb_array_elements_text(
                               CASE WHEN jsonb_typeof(command_row.result_body->'closed_listing_ids')
                                         = 'array'
                                    THEN command_row.result_body->'closed_listing_ids'
                                    ELSE '[]'::jsonb END) AS closed(value)
                           WHERE closed.value = p_listing_id::text))
                   OR (p_state = 'retired' AND p_reason IN ('identity_lost', 'service_disabled')
                       AND (
                           (command_row.schema_version = 2
                            AND command_row.operation = 'admin_delist'
                            AND command_row.target_kind = 'listing'
                            AND command_row.target_id = p_listing_id
                            AND command_row.result_body->>'disposition' IN ('closed', 'hold_set')
                            AND command_row.result_body->>'listing_id' = p_listing_id::text)
                           OR (command_row.schema_version = 1
                               AND command_row.operation = 'admin_delist'
                               AND command_row.listing_id = p_listing_id
                               AND command_row.result_body->>'disposition' = 'closed'
                               AND command_row.result_body->>'listing_id' = p_listing_id::text)
                       ))
                   OR (p_state = 'retired' AND p_reason = 'reissued'
                       AND command_row.operation = 'issue_reservation'
                       AND command_row.target_kind = 'listing'
                       AND command_row.target_id = p_listing_id
                       AND command_row.result_body->>'disposition' = 'reservation_issued'
                       AND command_row.result_body->>'listing_id' = p_listing_id::text)
                   OR (p_state = 'consumed'
                       AND ((command_row.operation = 'decide_envelope'
                             AND command_row.target_kind = 'mail_key'
                             AND command_row.result_body->>'disposition' = 'accepted')
                            OR (command_row.operation = 'release_quarantine'
                                AND command_row.target_kind = 'quarantine'
                                AND command_row.result_body->>'decision_kind' = 'accept')))
               ))
              OR (p_state = 'retired'
                  AND p_reason = 'cancelled'
                  AND EXISTS (
                      SELECT 1
                      FROM public.consignment_events AS event_row
                      WHERE event_row.command_id = p_command_id
                        AND event_row.listing_id = p_listing_id
                        AND event_row.actor_kind = 'system'
                        AND event_row.event_kind IN ('closed', 'expired')
                        AND event_row.to_state IN ('closed', 'expired')
                        AND event_row.reason_code IN (
                            'auction_lot_created', 'seller_ineligible',
                            'service_disabled', 'deposit_expired')))
          )
    )
$function$;

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (171, 'breaking');
