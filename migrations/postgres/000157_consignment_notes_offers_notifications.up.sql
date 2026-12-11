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
