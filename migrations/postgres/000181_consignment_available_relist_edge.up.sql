-- 寄售在售代管件由本人重新上架的事件边（owner：auction-storage 的 consignment）。
--
-- 目的：寄售停用后再启用、卖家被拉黑后解禁，在售代管件登记的服务代次或拉黑历史已过时，不能再购买。
-- 卖家重新上架时挂单保持 available，追加 g+1 重列代冻结当前值；此前事件边约束只允许自
-- held_off_market 起的 relisted，本迁移只为 available 起态增加这一条边（仅 public_user，目标仍为
-- available，无原因）。自动重列仍只作用于下架件。
--
-- 不变量 2、3、6：版本事件仍由 consignment_check_listing_event 绑定到同事务的 relist 命令与 g+1 重列代，
-- 挂单行级守卫仍要求同态增版不替换快照与期限、不改写原因，处分代与 position 指针照旧核对。
--
-- 约束基线取自 000171，除上述一条边外逐字保留；约束重建会校验既有事件行，新约束只放宽，既有行必然
-- 通过。不建表、不动数据行、不改权限。
--
-- 等级：breaking。本迁移修改既有约束的语义，且放宽后会出现旧程序从不写入的事件边
-- （available 起态的 relisted）；按规则不属于纯新增。旧程序在新库上的读写结果不变。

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
            WHEN 'relisted' THEN actor_kind = 'public_user' AND to_state = 'available' AND reason_code IS NULL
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

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (181, 'breaking');
