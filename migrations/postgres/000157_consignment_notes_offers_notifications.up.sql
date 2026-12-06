-- 寄售市场扩展：挂单备注、买卖双方留言、砍价与双层开关 MoogleMail 通知。
-- owner: auction-storage（consignment_listings 备注/议价开关、consignment_listing_comments、
--                        consignment_offers、users 个人寄售通知偏好与 deliveries 互动通知口径）
--
-- 不变量：
--   1. 备注、留言与附言均须通过 consignment_safe_note_text：禁止控制字符（允许正文换行符 \n）、
--      禁止首尾空白、禁止 \u2028/\u2029，且禁止出现 /equip/、/equip?、key= 与预约码 C1-，
--      防止装备凭据、登录密钥或预约码经公开或半公开文本泄露（不变量 7）。
--   2. 匿名非寄售挂单（seller_user_id IS NULL）不得开启 allow_offers，不可发起或接收砍价。
--   3. consignment_listing_comments 只追加，不可 UPDATE / DELETE / TRUNCATE；每条记录归属唯一买家线程。
--   4. consignment_offers 同一买家对同一挂单最多一条 pending；状态只能从 pending 迁移至终态，
--      终态不可逆转；同意寄售砍价时同事务按议定价写入 Sale 合同并推进挂单至 sale_pending。
--   5. 个人寄售通知偏好全部默认 false，由独立 CAS 版本号保护；通用投递只在
--      origin_kind = 'consignment_notice' 下新增模板 consignment_interaction_notice（双世界、零资产）。
--
-- 等级：breaking。本迁移扩展 consignment_listings / users 列、放宽 deliveries 模板约束、
-- 重建寄售命令/事件/挂单守卫触发器与运行账号权限矩阵，须与同版程序一起在停机门禁下切换。

-- 1. 允许换行的安全有界文本校验（拒绝空串、首尾空白、控制字符、行分隔符、装备链接与预约码）。
CREATE FUNCTION public.consignment_safe_note_text(value text, maximum integer) RETURNS boolean
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT octet_length(value) BETWEEN 1 AND maximum
       AND value COLLATE "C" !~ U&'[\0001-\0009\000B-\001F\007F-\009F\2028\2029]'
       AND value COLLATE "C" !~ (
           '^' || U&'[\000A\0020\00A0\1680\2000-\200A\2028\2029\202F\205F\3000]'
           || '|' || U&'[\000A\0020\00A0\1680\2000-\200A\2028\2029\202F\205F\3000]' || '$'
       )
       AND value COLLATE "C" !~* '(/equip/|/equip[?]|key=|C1-[A-Za-z0-9_-]{20,})'
$function$;

-- 2. 挂单补充公开备注与单件允许砍价开关（历史旧挂单默认不允许；匿名挂单恒不允许）。
ALTER TABLE public.consignment_listings
    ADD COLUMN seller_note text NULL,
    ADD COLUMN allow_offers boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT consignment_listing_seller_note_ck CHECK (
        seller_note IS NULL OR public.consignment_safe_note_text(seller_note, 500)
    ),
    ADD CONSTRAINT consignment_listing_anonymous_no_offers CHECK (
        NOT (seller_user_id IS NULL AND allow_offers)
    );

-- 3. 账号补充寄售 MoogleMail 通知个人偏好（全部默认关闭）与独立 CAS 版本。
ALTER TABLE public.users
    ADD COLUMN consignment_mm_notify_offers boolean NOT NULL DEFAULT false,
    ADD COLUMN consignment_mm_notify_comments boolean NOT NULL DEFAULT false,
    ADD COLUMN consignment_mm_notify_sales boolean NOT NULL DEFAULT false,
    ADD COLUMN consignment_mm_notify_version bigint NOT NULL DEFAULT 1,
    ADD CONSTRAINT users_consignment_mm_notify_version_ck CHECK (consignment_mm_notify_version > 0);

-- 4. 挂单买家-卖家只追加留言表（按 listing_id + buyer_user_id 隔离线程）。
CREATE TABLE public.consignment_listing_comments (
    id uuid NOT NULL CONSTRAINT consignment_listing_comments_pk PRIMARY KEY,
    listing_id uuid NOT NULL CONSTRAINT consignment_comments_listing_fk
        REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    buyer_user_id uuid NOT NULL CONSTRAINT consignment_comments_buyer_fk
        REFERENCES public.users(id) ON DELETE RESTRICT,
    author_user_id uuid NOT NULL CONSTRAINT consignment_comments_author_fk
        REFERENCES public.users(id) ON DELETE RESTRICT,
    author_role text NOT NULL CONSTRAINT consignment_comments_author_role_ck
        CHECK (author_role IN ('buyer', 'seller')),
    body text NOT NULL CONSTRAINT consignment_comments_body_ck
        CHECK (public.consignment_safe_note_text(body, 500)),
    command_id uuid NOT NULL CONSTRAINT consignment_comments_command_uq UNIQUE,
    created_at timestamptz NOT NULL,
    CONSTRAINT consignment_comments_role_match_ck CHECK (
        (author_role = 'buyer' AND author_user_id = buyer_user_id)
        OR (author_role = 'seller' AND author_user_id <> buyer_user_id)
    )
);

CREATE INDEX consignment_listing_comments_thread_idx
    ON public.consignment_listing_comments (listing_id, buyer_user_id, created_at ASC, id ASC);
CREATE INDEX consignment_listing_comments_buyer_idx
    ON public.consignment_listing_comments (buyer_user_id, created_at DESC, id DESC);

CREATE TRIGGER consignment_listing_comments_append_only
    BEFORE UPDATE OR DELETE ON public.consignment_listing_comments
    FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_listing_comments_no_truncate
    BEFORE TRUNCATE ON public.consignment_listing_comments
    FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();

-- 5. 寄售与非寄售砍价表（寄售同意后关联 Sale 合同）。
CREATE TABLE public.consignment_offers (
    id uuid NOT NULL CONSTRAINT consignment_offers_pk PRIMARY KEY,
    listing_id uuid NOT NULL CONSTRAINT consignment_offers_listing_fk
        REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    buyer_user_id uuid NOT NULL CONSTRAINT consignment_offers_buyer_fk
        REFERENCES public.users(id) ON DELETE RESTRICT,
    seller_user_id uuid NOT NULL CONSTRAINT consignment_offers_seller_fk
        REFERENCES public.users(id) ON DELETE RESTRICT,
    offered_price bigint NOT NULL CONSTRAINT consignment_offers_price_ck
        CHECK (offered_price BETWEEN 1 AND 1000000000),
    note text NULL CONSTRAINT consignment_offers_note_ck
        CHECK (note IS NULL OR public.consignment_safe_note_text(note, 500)),
    state text NOT NULL CONSTRAINT consignment_offers_state_ck
        CHECK (state IN ('pending', 'accepted', 'rejected', 'withdrawn', 'expired', 'cancelled')),
    decision_note text NULL CONSTRAINT consignment_offers_decision_note_ck
        CHECK (decision_note IS NULL OR public.consignment_safe_note_text(decision_note, 300)),
    cancel_reason text NULL CONSTRAINT consignment_offers_cancel_reason_ck
        CHECK (cancel_reason IS NULL OR cancel_reason IN (
            'listing_sold', 'listing_inactive', 'offers_disabled', 'price_changed')),
    contract_id uuid NULL CONSTRAINT consignment_offers_contract_fk
        REFERENCES public.consignment_contracts(contract_id) ON DELETE RESTRICT,
    create_command_id uuid NOT NULL CONSTRAINT consignment_offers_create_command_uq UNIQUE,
    decision_command_id uuid NULL,
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL,
    decided_at timestamptz NULL,
    updated_at timestamptz NOT NULL,
    CONSTRAINT consignment_offers_parties_ck CHECK (buyer_user_id <> seller_user_id),
    CONSTRAINT consignment_offers_expiry_ck CHECK (expires_at > created_at),
    CONSTRAINT consignment_offers_cancel_reason_match_ck
        CHECK ((state = 'cancelled') = (cancel_reason IS NOT NULL)),
    CONSTRAINT consignment_offers_contract_state_ck
        CHECK (contract_id IS NULL OR state = 'accepted'),
    CONSTRAINT consignment_offers_decided_at_ck
        CHECK ((state = 'pending') = (decided_at IS NULL)),
    CONSTRAINT consignment_offers_decision_cmd_ck CHECK (
        CASE
            WHEN state = 'pending' THEN decision_command_id IS NULL
            WHEN state IN ('accepted', 'rejected', 'withdrawn') THEN decision_command_id IS NOT NULL
            ELSE decision_command_id IS NULL
        END
    ),
    CONSTRAINT consignment_offers_decision_note_state_ck
        CHECK (decision_note IS NULL OR state = 'rejected')
);

CREATE UNIQUE INDEX consignment_offers_one_pending_per_buyer_uq
    ON public.consignment_offers (listing_id, buyer_user_id)
    WHERE state = 'pending';
CREATE INDEX consignment_offers_listing_state_idx
    ON public.consignment_offers (listing_id, state, created_at DESC, id DESC);
CREATE INDEX consignment_offers_buyer_state_idx
    ON public.consignment_offers (buyer_user_id, state, created_at DESC, id DESC);
CREATE INDEX consignment_offers_seller_state_idx
    ON public.consignment_offers (seller_user_id, state, created_at DESC, id DESC);

CREATE FUNCTION public.consignment_guard_offer() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.state <> 'pending' THEN
            RAISE EXCEPTION '新建砍价必须从 pending 开始'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_offer_transition';
        END IF;
        RETURN NEW;
    END IF;
    IF ROW(OLD.id, OLD.listing_id, OLD.buyer_user_id, OLD.seller_user_id, OLD.offered_price,
           OLD.note, OLD.create_command_id, OLD.expires_at, OLD.created_at)
       IS DISTINCT FROM
       ROW(NEW.id, NEW.listing_id, NEW.buyer_user_id, NEW.seller_user_id, NEW.offered_price,
           NEW.note, NEW.create_command_id, NEW.expires_at, NEW.created_at) THEN
        RAISE EXCEPTION '砍价身份、金额、附言或期限不可修改'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_offer_transition';
    END IF;
    IF OLD.state <> 'pending' OR NEW.state = 'pending' OR NEW.updated_at < OLD.updated_at THEN
        RAISE EXCEPTION '砍价状态只能从 pending 单向终结'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_offer_transition';
    END IF;
    IF NEW.state = 'accepted' AND NEW.contract_id IS NOT NULL THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_contracts AS contract
            WHERE contract.contract_id = NEW.contract_id
              AND contract.listing_id = NEW.listing_id
              AND contract.kind = 'sale'
              AND contract.origin_command_id = NEW.decision_command_id
              AND contract.xmin = pg_current_xact_id()::xid
        ) THEN
            RAISE EXCEPTION '寄售砍价成交必须同事务绑定新建 Sale 合同'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_offer_transition';
        END IF;
    END IF;
    RETURN NEW;
END
$function$;
REVOKE ALL ON FUNCTION public.consignment_guard_offer() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.consignment_guard_offer() TO auction_runtime;

CREATE TRIGGER consignment_offers_guard
    BEFORE INSERT OR UPDATE ON public.consignment_offers
    FOR EACH ROW EXECUTE FUNCTION public.consignment_guard_offer();
CREATE TRIGGER consignment_offers_no_delete
    BEFORE DELETE ON public.consignment_offers
    FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_offers_no_truncate
    BEFORE TRUNCATE ON public.consignment_offers
    FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();

-- 6. 投递载荷放宽：在 consignment_notice 下允许双世界寄售互动通知 consignment_interaction_notice。
ALTER TABLE public.deliveries
    DROP CONSTRAINT c4_delivery_consignment_notice_payload_ck;
ALTER TABLE public.deliveries
    ADD CONSTRAINT c4_delivery_consignment_notice_payload_ck CHECK (
        (origin_kind <> 'consignment_notice'
        OR (
            payload->'schema_version' = '1'::jsonb
            AND payload->>'operation' = 'send'
            AND (
                (payload->>'template' = 'consignment_season_notice'
                 AND payload->>'world' = 'isekai')
                OR (payload->>'template' IN (
                        'consignment_payment_reminder',
                        'consignment_interaction_notice')
                    AND payload->>'world' IN ('main', 'isekai'))
            )
            AND payload->'credits' = '0'::jsonb
            AND payload->'cod' = '0'::jsonb
            AND jsonb_typeof(payload->'attachment_ids') = 'array'
            AND payload->'attachment_ids' = '[]'::jsonb
            AND NOT payload ? 'equipment_secret_refs'
            AND jsonb_typeof(payload->'body') = 'string'
        )) IS TRUE
    );

-- 7. 扩展命令账本、事件与挂单守卫，支持备注编辑、留言与砍价操作。
ALTER TABLE public.consignment_commands
    DROP CONSTRAINT consignment_command_actor;
ALTER TABLE public.consignment_commands
    ADD CONSTRAINT consignment_command_actor CHECK ((
        CASE
            WHEN schema_version = 1 THEN CASE actor_kind
                WHEN 'public_user' THEN operation IN ('register', 'reprice', 'withdraw')
                    AND public.consignment_positive_uuid(actor_ref)
                WHEN 'anonymous' THEN operation = 'register'
                    AND public.consignment_safe_observation_text(actor_ref, 128)
                WHEN 'admin' THEN operation = 'admin_delist'
                    AND public.consignment_valid_text(actor_ref, 256) AND strpos(actor_ref, ':') = 0
                WHEN 'worker' THEN operation = 'apply_lookup' AND public.consignment_valid_text(actor_ref, 256)
                WHEN 'system' THEN operation = 'auto_close' AND public.consignment_valid_text(actor_ref, 256)
            END
            WHEN schema_version = 2 THEN CASE actor_kind
                WHEN 'public_user' THEN operation IN (
                    'issue_reservation', 'withdraw', 'purchase', 'reprice', 'relist',
                    'update_details', 'create_comment', 'create_offer',
                    'withdraw_offer', 'accept_offer', 'reject_offer')
                    AND public.consignment_positive_uuid(actor_ref)
                WHEN 'admin' THEN operation IN (
                    'recheck_quarantine', 'release_quarantine', 'admin_delist', 'release_hold',
                    'confirm_position_loss', 'record_loss_case_outcome', 'recheck', 'resolve',
                    'record_position_loss_proof')
                    AND public.consignment_valid_text(actor_ref, 256) AND strpos(actor_ref, ':') = 0
                WHEN 'worker' THEN operation IN (
                    'expire_reservation', 'decide_envelope', 'append_quarantine_observation',
                    'start_disposition_write', 'apply_mail_proof', 'season_notice', 'season_close',
                    'authorize_dispatch', 'start_attempt', 'mark_write_started', 'record_evidence',
                    'acquire_return', 'start_return_take', 'consume_return',
                    'register_opening_attribution', 'certify_cod', 'prove_handoff', 'settle_cash',
                    'convert_refund', 'open_sanction',
                    'fulfill_withdraw_intent', 'resolve_return', 'auto_relist', 'remind',
                    'apply_sanction', 'deliver_right_notice')
                    AND public.consignment_valid_text(actor_ref, 256)
                WHEN 'system' THEN operation IN (
                    'release_quarantine', 'recheck_quarantine', 'acquire_return', 'reset_cycle')
                    AND public.consignment_valid_text(actor_ref, 256)
                WHEN 'browser' THEN operation IN ('locate_right', 'challenge_right', 'verify_right')
                    AND actor_ref COLLATE "C" ~ '^[0-9a-f]{64}$'
                WHEN 'right_holder' THEN operation = 'claim_right'
                    AND public.consignment_positive_uuid(actor_ref)
            END
        END
    ) IS TRUE);

ALTER TABLE public.consignment_commands
    DROP CONSTRAINT c4_command_typed_target_ck;
ALTER TABLE public.consignment_commands
    ADD CONSTRAINT c4_command_typed_target_ck CHECK ((
        CASE schema_version
            WHEN 1 THEN target_kind IS NULL AND target_id IS NULL
                AND target_bot_uid IS NULL AND target_world_id IS NULL
                AND target_external_mid IS NULL AND target_season_id IS NULL
                AND target_calendar_version IS NULL
            WHEN 2 THEN target_kind IN (
                'listing', 'reservation', 'quarantine', 'mail_key',
                'final_decision', 'original_attempt', 'season',
                'dispatch_round', 'dispatch_attempt', 'return_intake', 'obligation',
                'receipt_key', 'buyer_cycle', 'position', 'right', 'browser', 'contract',
                'sanction', 'notice_work', 'offer')
                AND CASE target_kind
                    WHEN 'mail_key' THEN target_id IS NULL
                        AND target_bot_uid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
                        AND target_world_id IN ('main', 'isekai')
                        AND target_external_mid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
                        AND target_season_id IS NULL AND target_calendar_version IS NULL
                    WHEN 'season' THEN target_id IS NULL AND target_bot_uid IS NULL
                        AND target_world_id IS NULL AND target_external_mid IS NULL
                        AND public.consignment_valid_text(target_season_id, 128)
                        AND public.c4_valid_digest(target_calendar_version)
                    WHEN 'browser' THEN target_id IS NULL AND target_bot_uid IS NULL
                        AND target_world_id IS NULL AND target_external_mid IS NULL
                        AND target_season_id IS NULL AND target_calendar_version IS NULL
                    ELSE public.c4_valid_uuid(target_id)
                        AND target_bot_uid IS NULL AND target_world_id IS NULL
                        AND target_external_mid IS NULL AND target_season_id IS NULL
                        AND target_calendar_version IS NULL
                END
        END
    ) IS TRUE);

ALTER TABLE public.consignment_commands
    DROP CONSTRAINT consignment_command_target;
ALTER TABLE public.consignment_commands
    ADD CONSTRAINT consignment_command_target CHECK (
        (
            schema_version = 1 AND (
                (operation = 'register' AND request_target = 'new' AND replay_key_id IS NOT NULL
                    AND (result_status = 202) = (listing_id IS NOT NULL))
                OR (operation <> 'register' AND public.consignment_positive_uuid(request_target)
                    AND replay_key_id IS NULL
                    AND (listing_id IS NULL OR listing_id::text = request_target))
            )
        )
        OR (
            schema_version = 2 AND (
                (target_kind = 'listing'
                    AND request_target = target_id::text AND listing_id = target_id
                    AND operation IN ('issue_reservation', 'withdraw', 'admin_delist', 'release_hold',
                                      'purchase', 'reprice', 'relist',
                                      'fulfill_withdraw_intent', 'auto_relist',
                                      'update_details', 'create_comment', 'create_offer'))
                OR (target_kind = 'offer'
                    AND request_target = target_id::text
                    AND (listing_id IS NULL OR public.c4_valid_uuid(listing_id))
                    AND operation IN ('withdraw_offer', 'accept_offer', 'reject_offer'))
                OR (target_kind = 'reservation'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation = 'expire_reservation')
                OR (target_kind = 'quarantine'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation IN ('append_quarantine_observation', 'recheck_quarantine',
                                      'release_quarantine'))
                OR (target_kind = 'final_decision'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation = 'start_disposition_write')
                OR (target_kind = 'original_attempt'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation = 'apply_mail_proof')
                OR (target_kind = 'mail_key'
                    AND request_target = target_bot_uid || '|' || target_world_id || '|'
                        || target_external_mid
                    AND listing_id IS NULL AND operation IN ('decide_envelope', 'acquire_return'))
                OR (target_kind = 'season'
                    AND request_target = target_season_id AND listing_id IS NULL
                    AND operation IN ('season_notice', 'season_close'))
                OR (target_kind = 'dispatch_round'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation IN ('authorize_dispatch', 'start_attempt'))
                OR (target_kind = 'dispatch_attempt'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation IN ('mark_write_started', 'record_evidence'))
                OR (target_kind = 'return_intake'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation IN ('start_return_take', 'consume_return', 'resolve_return'))
                OR (target_kind = 'receipt_key'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation = 'register_opening_attribution')
                OR (target_kind = 'obligation'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation IN ('certify_cod', 'prove_handoff', 'settle_cash',
                                      'convert_refund'))
                OR (target_kind = 'buyer_cycle'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation IN ('open_sanction', 'reset_cycle'))
                OR (target_kind = 'position'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation IN ('confirm_position_loss', 'record_loss_case_outcome',
                                      'record_position_loss_proof'))
                OR (target_kind = 'right'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation = 'claim_right')
                OR (target_kind = 'contract'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation IN ('remind', 'recheck', 'resolve'))
                OR (target_kind = 'sanction'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation = 'apply_sanction')
                OR (target_kind = 'notice_work'
                    AND request_target = target_id::text AND listing_id IS NULL
                    AND operation = 'deliver_right_notice')
                OR (target_kind = 'browser'
                    AND request_target COLLATE "C" ~ '^[0-9a-f]{64}$' AND listing_id IS NULL
                    AND operation IN ('locate_right', 'challenge_right', 'verify_right'))
            )
        )
    );

ALTER TABLE public.consignment_commands
    DROP CONSTRAINT consignment_command_result_code;
ALTER TABLE public.consignment_commands
    ADD CONSTRAINT consignment_command_result_code CHECK (
        (
            schema_version = 1 AND (
                (result_status = 202 AND operation = 'register' AND result_code = 'accepted')
                OR (result_status = 200 AND operation <> 'register' AND result_code = 'ok')
                OR (operation = 'register' AND (
                    (result_status = 403 AND result_code = 'participant_ineligible')
                    OR (result_status = 409 AND result_code IN (
                        'already_open', 'equipment_busy', 'history_unproven', 'history_owner_mismatch',
                        'history_alias_conflict', 'fee_changed', 'world_unavailable'
                    ))
                    OR (result_status = 429 AND result_code IN (
                        'registration_rate_limited', 'listing_limit_reached'))
                ))
                OR (operation = 'apply_lookup' AND result_status = 409
                    AND result_code = 'listing_not_active')
                OR (operation IN ('reprice', 'withdraw', 'admin_delist') AND (
                    (result_status = 404 AND result_code = 'listing_not_found')
                    OR (result_status = 409 AND result_code IN ('stale_version', 'listing_not_active'))
                ))
            )
        )
        OR (
            schema_version = 2 AND (
                (result_status IN (200, 201, 202) AND result_code = 'ok')
                OR (result_status = 403 AND result_code IN (
                    'participant_ineligible', 'bot_party', 'action_not_allowed', 'self_purchase',
                    'challenge_invalid', 'self_offer', 'comment_not_allowed'))
                OR (result_status = 404 AND result_code IN (
                    'consignment_disabled', 'listing_not_found', 'offer_not_found'))
                OR (result_status = 409 AND result_code IN (
                    'stale_version', 'listing_not_active', 'equipment_busy', 'equipment_committed',
                    'custody_unproven', 'operations_hold', 'season_closed', 'hold_mismatch',
                    'source_mismatch', 'evidence_unproven', 'evidence_conflict',
                    'disposition_conflict', 'fence_mismatch', 'price_changed', 'funding_boundary',
                    'opposite_payment_open', 'lease_lost', 'right_expired',
                    'offers_disabled', 'offer_not_pending', 'offer_expired', 'offer_already_open',
                    'price_not_lower', 'anonymous_listing_unsupported'))
                OR (result_status = 429 AND result_code = 'listing_limit_reached')
                OR (result_status = 503 AND result_code IN ('mail_unavailable', 'funding_unavailable'))
            )
        )
    );

-- 包装既有 c4_valid_v2_receipt，新增 6 个互动操作与新拒绝码的校验分支，其余完全委托给原函数。
ALTER FUNCTION public.c4_valid_v2_receipt(jsonb, uuid, text, integer)
    RENAME TO c7_valid_v2_receipt_000156;

CREATE FUNCTION public.c4_valid_v2_receipt(
    body jsonb, command_id uuid, operation text, status integer
) RETURNS boolean
LANGUAGE plpgsql STABLE PARALLEL SAFE SET search_path = pg_catalog, public
AS $function$
DECLARE
    disposition text;
BEGIN
    IF operation NOT IN (
        'update_details', 'create_comment', 'create_offer',
        'withdraw_offer', 'accept_offer', 'reject_offer'
    ) THEN
        RETURN public.c7_valid_v2_receipt_000156(body, command_id, operation, status);
    END IF;
    IF jsonb_typeof(body) <> 'object'
       OR body->'schema_version' IS DISTINCT FROM '2'::jsonb
       OR body->'command_id' IS DISTINCT FROM to_jsonb(command_id)
       OR body->>'operation' IS DISTINCT FROM operation
       OR jsonb_typeof(body->'disposition') <> 'string' THEN
        RETURN false;
    END IF;
    disposition := body->>'disposition';
    IF status >= 400 THEN
        IF disposition <> 'rejected' THEN RETURN false; END IF;
        RETURN COALESCE(
            (status = 403 AND body->>'code' IN (
                'participant_ineligible', 'bot_party', 'action_not_allowed', 'self_purchase',
                'challenge_invalid', 'self_offer', 'comment_not_allowed'))
            OR (status = 404 AND body->>'code' IN (
                'consignment_disabled', 'listing_not_found', 'offer_not_found'))
            OR (status = 409 AND body->>'code' IN (
                'stale_version', 'listing_not_active', 'equipment_busy', 'equipment_committed',
                'custody_unproven', 'operations_hold', 'season_closed', 'hold_mismatch',
                'source_mismatch', 'evidence_unproven', 'evidence_conflict',
                'disposition_conflict', 'fence_mismatch', 'price_changed', 'funding_boundary',
                'opposite_payment_open', 'lease_lost', 'right_expired',
                'offers_disabled', 'offer_not_pending', 'offer_expired', 'offer_already_open',
                'price_not_lower', 'anonymous_listing_unsupported'))
            OR (status = 503 AND body->>'code' IN ('mail_unavailable', 'funding_unavailable')),
            false
        );
    END IF;
    CASE operation
        WHEN 'update_details' THEN
            RETURN COALESCE(status = 200
                AND disposition IN ('details_updated', 'unchanged')
                AND public.c4_valid_json_uuid(body->'listing_id')
                AND public.c4_valid_json_version(body->'listing_version')
                AND jsonb_typeof(body->'state') = 'string'
                AND jsonb_typeof(body->'allow_offers') = 'boolean', false);
        WHEN 'create_comment' THEN
            RETURN COALESCE(status = 201 AND disposition = 'comment_created'
                AND public.c4_valid_json_uuid(body->'listing_id')
                AND public.c4_valid_json_uuid(body->'comment_id')
                AND public.c4_valid_json_uuid(body->'buyer_user_id')
                AND body->>'author_role' IN ('buyer', 'seller'), false);
        WHEN 'create_offer' THEN
            RETURN COALESCE(status = 201 AND disposition = 'offer_created'
                AND public.c4_valid_json_uuid(body->'listing_id')
                AND public.c4_valid_json_uuid(body->'offer_id')
                AND public.c6_valid_json_positive(body->'offered_price')
                AND public.c4_valid_json_time(body->'expires_at'), false);
        WHEN 'withdraw_offer' THEN
            RETURN COALESCE(status = 200 AND disposition = 'offer_withdrawn'
                AND public.c4_valid_json_uuid(body->'offer_id')
                AND public.c4_valid_json_uuid(body->'listing_id')
                AND body->>'state' = 'withdrawn', false);
        WHEN 'reject_offer' THEN
            RETURN COALESCE(status = 200 AND disposition = 'offer_rejected'
                AND public.c4_valid_json_uuid(body->'offer_id')
                AND public.c4_valid_json_uuid(body->'listing_id')
                AND body->>'state' = 'rejected', false);
        WHEN 'accept_offer' THEN
            RETURN COALESCE(status = 200 AND (
                (disposition = 'offer_accepted'
                    AND public.c4_valid_json_uuid(body->'offer_id')
                    AND public.c4_valid_json_uuid(body->'listing_id')
                    AND public.c4_valid_json_version(body->'listing_version')
                    AND body->>'state' = 'sale_pending'
                    AND public.c4_valid_json_uuid(body->'contract_id')
                    AND public.c4_valid_json_version(body->'contract_version')
                    AND public.c4_valid_json_uuid(body->'equipment_id')
                    AND body->>'world' IN ('main', 'isekai')
                    AND public.c6_valid_json_positive(body->'price')
                    AND body->>'order_state' = 'awaiting_payment')
                OR (disposition = 'offer_accepted_direct'
                    AND public.c4_valid_json_uuid(body->'offer_id')
                    AND public.c4_valid_json_uuid(body->'listing_id')
                    AND body->>'state' = 'accepted'
                    AND public.c6_valid_json_positive(body->'offered_price'))), false);
        ELSE
            RETURN false;
    END CASE;
END
$function$;

ALTER TABLE public.consignment_commands
    DROP CONSTRAINT consignment_command_receipt;
ALTER TABLE public.consignment_commands
    ADD CONSTRAINT consignment_command_receipt CHECK (
        (schema_version = 1
            AND public.consignment_valid_receipt(
                result_body, command_id, operation, listing_id, result_status))
        OR (schema_version = 2
            AND public.c4_valid_v2_receipt(
                result_body, command_id, operation, result_status))
    );

-- 事件边闭集：加入 details_updated（六个活动可编辑态的同态修改）与 offer_accepted（available -> sale_pending）。
ALTER TABLE public.consignment_events
    DROP CONSTRAINT consignment_event_edge;
ALTER TABLE public.consignment_events
    ADD CONSTRAINT consignment_event_edge CHECK ((
        CASE
            WHEN state_version = 1 THEN event_kind = 'registered'
                AND actor_kind IN ('public_user', 'anonymous')
                AND from_state IS NULL AND to_state = 'resolving' AND reason_code IS NULL
            WHEN from_state IN ('resolving', 'displayed', 'awaiting_deposit') THEN
                CASE event_kind
                    WHEN 'repriced' THEN actor_kind = 'public_user' AND to_state = from_state
                        AND reason_code IS NULL
                    WHEN 'details_updated' THEN actor_kind = 'public_user' AND to_state = from_state
                        AND reason_code IS NULL
                    WHEN 'published' THEN actor_kind = 'worker' AND from_state = 'resolving'
                        AND to_state IN ('displayed', 'awaiting_deposit') AND reason_code IS NULL
                    WHEN 'rejected' THEN actor_kind = 'worker' AND from_state = 'resolving'
                        AND to_state = 'rejected'
                        AND public.consignment_reason_state(reason_code) IN ('rejected', 'rejected_with_snapshot')
                    WHEN 'expired' THEN actor_kind = 'system' AND to_state = 'expired'
                        AND reason_code = CASE from_state WHEN 'resolving' THEN 'lookup_deadline'
                            WHEN 'displayed' THEN 'display_expired' ELSE 'deposit_expired' END
                    WHEN 'closed' THEN to_state = 'closed' AND
                        CASE actor_kind
                            WHEN 'public_user' THEN reason_code = 'seller_cancelled'
                            WHEN 'admin' THEN reason_code = 'admin_delisted'
                            WHEN 'system' THEN reason_code IN (
                                'auction_lot_created', 'seller_ineligible', 'service_disabled')
                        END
                    WHEN 'deposit_accepted' THEN actor_kind IN ('worker', 'admin', 'system')
                        AND from_state = 'awaiting_deposit' AND to_state = 'deposit_accepted'
                        AND reason_code IS NULL
                    WHEN 'reservation_issued' THEN actor_kind = 'public_user'
                        AND from_state = 'awaiting_deposit' AND to_state = 'awaiting_deposit'
                        AND reason_code IS NULL
                    WHEN 'reservation_retired' THEN actor_kind = 'worker'
                        AND from_state = 'awaiting_deposit' AND to_state = 'awaiting_deposit'
                        AND reason_code IS NULL
                    WHEN 'season_closed' THEN actor_kind IN ('worker', 'system')
                        AND to_state = 'closed' AND reason_code = 'season_closed'
                END
            WHEN from_state = 'deposit_accepted' THEN
                CASE event_kind
                    WHEN 'details_updated' THEN actor_kind = 'public_user'
                        AND to_state = 'deposit_accepted' AND reason_code IS NULL
                    WHEN 'available' THEN actor_kind = 'worker' AND to_state = 'available'
                        AND reason_code IS NULL
                    WHEN 'hold_set' THEN actor_kind IN ('admin', 'worker')
                        AND to_state = 'held_off_market'
                        AND reason_code IN ('unpaid_recovered', 'paid_returned', 'seller_ineligible',
                                            'service_disabled', 'quota_blocked', 'operations_hold',
                                            'review')
                    WHEN 'withdrawal_requested' THEN actor_kind = 'public_user'
                        AND to_state = 'deposit_accepted' AND reason_code IS NULL
                    WHEN 'withdrawal_pending' THEN actor_kind = 'worker'
                        AND to_state = 'withdrawal_pending' AND reason_code IS NULL
                    WHEN 'withdrawal_accepted' THEN actor_kind IN ('public_user', 'worker')
                        AND to_state = 'withdrawal_pending' AND reason_code IS NULL
                    WHEN 'season_closed' THEN actor_kind IN ('worker', 'system')
                        AND to_state = 'closed' AND reason_code = 'season_closed'
                END
            WHEN from_state = 'available' THEN
                CASE event_kind
                    WHEN 'repriced' THEN actor_kind = 'public_user'
                        AND to_state = 'available' AND reason_code IS NULL
                    WHEN 'details_updated' THEN actor_kind = 'public_user'
                        AND to_state = 'available' AND reason_code IS NULL
                    WHEN 'purchased' THEN actor_kind = 'public_user'
                        AND to_state = 'sale_pending' AND reason_code IS NULL
                    WHEN 'offer_accepted' THEN actor_kind = 'public_user'
                        AND to_state = 'sale_pending' AND reason_code IS NULL
                    WHEN 'hold_set' THEN actor_kind = 'admin' AND to_state = 'held_off_market'
                        AND reason_code IN ('unpaid_recovered', 'paid_returned', 'seller_ineligible',
                                            'service_disabled', 'quota_blocked', 'operations_hold',
                                            'review')
                    WHEN 'withdrawal_requested' THEN actor_kind = 'public_user'
                        AND to_state = 'withdrawal_pending' AND reason_code IS NULL
                    WHEN 'withdrawal_accepted' THEN actor_kind IN ('public_user', 'worker')
                        AND to_state = 'withdrawal_pending' AND reason_code IS NULL
                    WHEN 'loss_confirmed' THEN actor_kind = 'admin' AND to_state = 'closed'
                        AND reason_code = 'loss_confirmed'
                    WHEN 'season_closed' THEN actor_kind IN ('worker', 'system')
                        AND to_state = 'closed' AND reason_code = 'season_closed'
                END
            WHEN from_state = 'held_off_market' THEN
                CASE event_kind
                    WHEN 'details_updated' THEN actor_kind = 'public_user'
                        AND to_state = 'held_off_market'
                        AND reason_code IN ('unpaid_recovered', 'paid_returned', 'seller_ineligible',
                                            'service_disabled', 'quota_blocked', 'operations_hold',
                                            'review')
                    WHEN 'hold_released' THEN actor_kind = 'admin'
                        AND to_state = 'held_off_market' AND reason_code = 'review'
                    WHEN 'hold_set' THEN actor_kind = 'admin'
                        AND to_state = 'held_off_market'
                        AND reason_code IN ('unpaid_recovered', 'paid_returned', 'seller_ineligible',
                                            'service_disabled', 'quota_blocked', 'operations_hold',
                                            'review')
                    WHEN 'withdrawal_requested' THEN actor_kind = 'public_user'
                        AND to_state = 'held_off_market'
                        AND reason_code IN ('unpaid_recovered', 'paid_returned', 'seller_ineligible',
                                            'service_disabled', 'quota_blocked', 'operations_hold',
                                            'review')
                    WHEN 'withdrawal_pending' THEN actor_kind = 'worker'
                        AND to_state = 'withdrawal_pending' AND reason_code IS NULL
                    WHEN 'relisted' THEN actor_kind IN ('public_user', 'worker') AND to_state = 'available'
                        AND reason_code IS NULL
                    WHEN 'withdrawal_accepted' THEN actor_kind IN ('public_user', 'worker')
                        AND to_state = 'withdrawal_pending' AND reason_code IS NULL
                    WHEN 'loss_confirmed' THEN actor_kind = 'admin' AND to_state = 'closed'
                        AND reason_code = 'loss_confirmed'
                    WHEN 'season_closed' THEN actor_kind IN ('worker', 'system')
                        AND to_state = 'closed' AND reason_code = 'season_closed'
                END
            WHEN from_state = 'sale_pending' THEN
                CASE event_kind
                    WHEN 'closed' THEN actor_kind = 'worker'
                        AND to_state = 'closed' AND reason_code = 'sold'
                    WHEN 'hold_set' THEN actor_kind = 'worker'
                        AND to_state = 'held_off_market' AND reason_code = 'unpaid_recovered'
                END
            WHEN from_state = 'withdrawal_pending' THEN
                CASE event_kind
                    WHEN 'withdrawn_delivered' THEN actor_kind = 'worker' AND to_state = 'closed'
                        AND reason_code = 'withdrawn_delivered'
                    WHEN 'season_closed' THEN actor_kind IN ('worker', 'system')
                        AND to_state = 'closed' AND reason_code = 'season_closed'
                END
        END
    ) IS TRUE);

-- 成功回执必须与同版本事件同事务：新增 details_updated、offer_accepted。
DROP TRIGGER consignment_command_version_event ON public.consignment_commands;
CREATE CONSTRAINT TRIGGER consignment_command_version_event
    AFTER INSERT ON public.consignment_commands DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW
    WHEN (NEW.result_status < 400 AND NEW.result_body->>'disposition' IN
        ('registered', 'repriced', 'closed', 'published', 'rejected', 'expired',
         'reservation_issued', 'hold_set', 'hold_released', 'purchased', 'relisted',
         'withdrawal_accepted', 'details_updated', 'offer_accepted'))
    EXECUTE FUNCTION public.consignment_check_command_event();

-- 禁止在跨态迁移中修改 seller_note / allow_offers。
CREATE FUNCTION public.consignment_guard_listing_interaction() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NEW.state <> OLD.state AND (
        NEW.seller_note IS DISTINCT FROM OLD.seller_note
        OR NEW.allow_offers IS DISTINCT FROM OLD.allow_offers
    ) THEN
        RAISE EXCEPTION '寄售跨态迁移不能修改备注或砍价开关'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
    END IF;
    IF NEW.state = OLD.state AND NEW.price <> OLD.price AND (
        NEW.seller_note IS DISTINCT FROM OLD.seller_note
        OR NEW.allow_offers IS DISTINCT FROM OLD.allow_offers
    ) THEN
        RAISE EXCEPTION '寄售改价与修改备注开关必须在独立命令中进行'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
    END IF;
    RETURN NEW;
END
$function$;
REVOKE ALL ON FUNCTION public.consignment_guard_listing_interaction() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.consignment_guard_listing_interaction() TO auction_runtime;
CREATE TRIGGER consignment_listing_interaction_guard
    BEFORE UPDATE OF seller_note, allow_offers ON public.consignment_listings
    FOR EACH ROW EXECUTE FUNCTION public.consignment_guard_listing_interaction();

-- 更新 consignment_check_listing_event（以 000138 为底增加 details_updated 与 offer_accepted 分支）。
CREATE OR REPLACE FUNCTION public.consignment_check_listing_event() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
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

-- 8. 最小权限入口包装：授出新列与新表的最小运行权限。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000156;

CREATE FUNCTION public.apply_auction_runtime_privileges()
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $function$
DECLARE
    function_owner oid;
    grantee record;
BEGIN
    SELECT procedure.proowner INTO function_owner
    FROM pg_catalog.pg_proc AS procedure
    WHERE procedure.oid =
        'public.apply_auction_runtime_privileges()'::pg_catalog.regprocedure;
    IF function_owner IS NULL OR function_owner <> current_user::regrole::oid THEN
        RAISE EXCEPTION '运行时权限入口必须由当前迁移 owner 拥有'
            USING ERRCODE = '42501';
    END IF;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000156() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000156() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000156();

    -- 挂单扩展列级更新（备注与允许砍价开关）；
    GRANT UPDATE (seller_note, allow_offers)
        ON TABLE public.consignment_listings TO auction_runtime;

    -- 留言表只追加：仅允许查询与插入；
    REVOKE ALL ON TABLE public.consignment_listing_comments FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.consignment_listing_comments TO auction_runtime;

    -- 砍价表：允许查询、插入及有限状态列的更新；
    REVOKE ALL ON TABLE public.consignment_offers FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.consignment_offers TO auction_runtime;
    GRANT UPDATE (
        state, decision_note, cancel_reason, contract_id,
        decision_command_id, decided_at, updated_at
    ) ON TABLE public.consignment_offers TO auction_runtime;

    GRANT EXECUTE ON FUNCTION public.consignment_guard_offer() TO auction_runtime;
    GRANT EXECUTE ON FUNCTION public.consignment_guard_listing_interaction() TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000156() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000156() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000156() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (157, 'breaking');
