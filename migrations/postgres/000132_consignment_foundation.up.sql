-- 一口价挂单：登记、解析、历史碰撞证据及全局许可。
-- owner: auction-storage（consignment、maintenance）
-- 不变量 1、3、5、6、7、8、10：全局命令唯一，版本与内部事件同事务，持久许可，
-- 失败关闭，密钥仅以信封保存，历史只追加，挂单身份及计价策略冻结。
-- 等级：breaking。按停机门禁执行；真实 `pg_restore --no-privileges` 演练尚待验证。

-- 与 auction-domain::consignment::matches_historical_equipment_alias 的旧 EID 规范化一致。
-- 调用方另比较世界；不限制旧串长度、不转数字，也不把全零当成正 EID。
CREATE FUNCTION public.consignment_eid_alias(raw text) RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT CASE WHEN raw COLLATE "C" ~ '^[0-9]+$' THEN nullif(ltrim(raw, '0'), '') END
$function$;

-- 与 auction_domain::valid_text 一致：Rust 的 Unicode White_Space 和 C0/C1 控制字符。
CREATE FUNCTION public.consignment_valid_text(value text, maximum integer) RETURNS boolean
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT octet_length(value) BETWEEN 1 AND maximum
       AND value COLLATE "C" !~ U&'[\0001-\001F\007F-\009F]'
       AND value COLLATE "C" !~ (
           '^' || U&'[\0020\00A0\1680\2000-\200A\2028\2029\202F\205F\3000]'
           || '|' || U&'[\0020\00A0\1680\2000-\200A\2028\2029\202F\205F\3000]' || '$'
       )
$function$;

-- 安全观察与应用端口使用相同的单行和装备链接排除规则。
CREATE FUNCTION public.consignment_safe_observation_text(value text, maximum integer) RETURNS boolean
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT public.consignment_valid_text(value, maximum)
       AND value COLLATE "C" !~* '(/equip/|/equip[?]|key=)'
       AND value COLLATE "C" !~ U&'[\2028\2029]'
$function$;

CREATE FUNCTION public.consignment_positive_uuid(value text) RETURNS boolean
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT value COLLATE "C" ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
       AND value <> '00000000-0000-0000-0000-000000000000'
$function$;

-- 挂单原因函数扩展为全集；旧分类的返回值保持不变。
-- `rejected` 与 `rejected_with_snapshot` 是同一领域拒绝的两种投影；分流由
-- `current_snapshot_id` 是否有值决定。
CREATE OR REPLACE FUNCTION public.consignment_reason_state(reason text) RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT CASE
        WHEN reason IN ('not_tradeable', 'owner_mismatch', 'history_owner_mismatch',
                        'history_alias_conflict', 'history_unproven', 'equipment_busy')
            THEN 'rejected_with_snapshot'
        WHEN reason IN ('equipment_not_found', 'source_request_rejected', 'source_http_invalid',
                        'source_schema_invalid', 'source_too_large', 'source_shape_unconfirmed',
                        'source_identity_mismatch', 'owner_missing', 'credential_unavailable',
                        'lookup_exhausted') THEN 'rejected'
        WHEN reason IN ('lookup_deadline', 'display_expired', 'deposit_expired') THEN 'expired'
        WHEN reason IN ('auction_lot_created', 'seller_ineligible', 'service_disabled',
                        'seller_cancelled', 'admin_delisted', 'sold', 'withdrawn_delivered',
                        'season_closed', 'loss_confirmed') THEN 'closed'
    END
$function$;

CREATE TABLE public.consignment_listings (
    id uuid PRIMARY KEY CONSTRAINT consignment_listing_id CHECK (id <> uuid '00000000-0000-0000-0000-000000000000'),
    seller_user_id uuid NOT NULL REFERENCES public.users(id) ON DELETE RESTRICT
        CONSTRAINT consignment_listing_seller_user_id CHECK (seller_user_id <> uuid '00000000-0000-0000-0000-000000000000'),
    world_id text NOT NULL REFERENCES public.worlds(id) ON DELETE RESTRICT
        CONSTRAINT consignment_listing_world_id CHECK (world_id IN ('main', 'isekai')),
    external_equipment_id text NOT NULL
        CONSTRAINT consignment_listing_external_equipment_id CHECK (external_equipment_id COLLATE "C" ~ '^[1-9][0-9]{0,31}$'),
    mode text NOT NULL CONSTRAINT consignment_listing_mode CHECK (mode IN ('direct', 'consigned')),
    state text NOT NULL,
    price bigint NOT NULL CONSTRAINT consignment_listing_price CHECK (price BETWEEN 1 AND 1000000000),
    pricing_version smallint NOT NULL CONSTRAINT consignment_listing_pricing_version CHECK (pricing_version = 1),
    fee_bps smallint NOT NULL
        CONSTRAINT consignment_listing_fee_bps CHECK (fee_bps BETWEEN 0 AND 9999 AND (mode <> 'direct' OR fee_bps = 0)),
    state_version bigint NOT NULL
        CONSTRAINT consignment_listing_state_version CHECK (state_version BETWEEN 1 AND 9007199254740991),
    service_epoch bigint NOT NULL
        CONSTRAINT consignment_listing_service_epoch CHECK (service_epoch BETWEEN 1 AND 9007199254740991),
    blacklist_count_at_register bigint NOT NULL
        CONSTRAINT consignment_listing_blacklist_count_at_register CHECK (blacklist_count_at_register >= 0),
    blacklist_baseline_ids uuid[] NOT NULL
        CONSTRAINT consignment_listing_blacklist_ids_at_register CHECK (
            CASE WHEN array_ndims(blacklist_baseline_ids) > 1 THEN false ELSE
                array_position(blacklist_baseline_ids, NULL) IS NULL
                    AND cardinality(blacklist_baseline_ids) = blacklist_count_at_register
            END
        ),
    current_snapshot_id uuid
        CONSTRAINT consignment_listing_current_snapshot_id CHECK (current_snapshot_id <> uuid '00000000-0000-0000-0000-000000000000'),
    reason_code text,
    created_at timestamptz NOT NULL CONSTRAINT consignment_listing_created_at CHECK (isfinite(created_at)),
    updated_at timestamptz NOT NULL
        CONSTRAINT consignment_listing_updated_at CHECK (isfinite(updated_at) AND updated_at >= created_at),
    expires_at timestamptz NOT NULL
        CONSTRAINT consignment_listing_expires_at CHECK (isfinite(expires_at) AND expires_at > created_at),
    -- 内部登记事务标记由 INSERT 触发器写入全宽 XID，避免仅比较 xmin 的回绕歧义。
    registration_xact_id xid8 NOT NULL,
    CONSTRAINT consignment_listing_state_shape CHECK ((
        CASE state
            WHEN 'resolving' THEN reason_code IS NULL AND current_snapshot_id IS NULL
            WHEN 'displayed' THEN reason_code IS NULL AND mode = 'direct' AND current_snapshot_id IS NOT NULL
            WHEN 'awaiting_deposit' THEN reason_code IS NULL AND mode = 'consigned' AND current_snapshot_id IS NOT NULL
            WHEN 'rejected' THEN public.consignment_reason_state(reason_code) =
                CASE WHEN current_snapshot_id IS NULL THEN 'rejected' ELSE 'rejected_with_snapshot' END
            WHEN 'expired' THEN public.consignment_reason_state(reason_code) = 'expired'
            WHEN 'closed' THEN public.consignment_reason_state(reason_code) = 'closed'
        END
    ) IS TRUE)
);

CREATE INDEX consignment_listings_seller_idx
    ON public.consignment_listings (seller_user_id, created_at DESC, id DESC);
CREATE INDEX consignment_listings_state_idx
    ON public.consignment_listings (state, updated_at DESC, id DESC);
CREATE INDEX consignment_listings_world_mode_idx
    ON public.consignment_listings (world_id, mode, updated_at DESC, id DESC);
CREATE INDEX consignment_listings_expiry_idx ON public.consignment_listings (expires_at, id)
    WHERE state IN ('resolving', 'displayed', 'awaiting_deposit');
CREATE UNIQUE INDEX consignment_listings_seller_active_idx
    ON public.consignment_listings (seller_user_id, world_id, external_equipment_id)
    WHERE state IN ('resolving', 'displayed', 'awaiting_deposit');
CREATE UNIQUE INDEX consignment_listings_equipment_published_idx
    ON public.consignment_listings (world_id, external_equipment_id)
    WHERE state IN ('displayed', 'awaiting_deposit');

-- 快照采用安全投影数组。上游对象里的未知字段不会穿过这条预算及字段白名单。
CREATE FUNCTION public.consignment_valid_stat_groups(groups jsonb) RETURNS boolean
LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, public
AS $function$
DECLARE
    stat_group jsonb;
    stat jsonb;
    total integer := 0;
    group_names text[] := ARRAY[]::text[];
    stat_names text[];
BEGIN
    IF jsonb_typeof(groups) <> 'array' THEN RETURN false; END IF;
    IF jsonb_array_length(groups) > 128 THEN RETURN false; END IF;
    FOR stat_group IN SELECT value FROM jsonb_array_elements(groups) LOOP
        IF jsonb_typeof(stat_group) <> 'object' THEN RETURN false; END IF;
        IF NOT (
            stat_group - ARRAY['name', 'stats'] = '{}'::jsonb
            AND jsonb_typeof(stat_group->'name') = 'string'
            AND public.consignment_safe_observation_text(stat_group->>'name', 128)
            AND jsonb_typeof(stat_group->'stats') = 'array'
            AND NOT ((stat_group->>'name') COLLATE "C" = ANY (group_names))
        ) IS TRUE THEN RETURN false; END IF;
        group_names := array_append(group_names, stat_group->>'name');
        total := total + jsonb_array_length(stat_group->'stats');
        IF total > 256 OR jsonb_array_length(stat_group->'stats') > 128 THEN RETURN false; END IF;
        stat_names := ARRAY[]::text[];
        FOR stat IN SELECT value FROM jsonb_array_elements(stat_group->'stats') LOOP
            IF jsonb_typeof(stat) <> 'object' THEN RETURN false; END IF;
            IF NOT (
                stat - ARRAY['name', 'value', 'base'] = '{}'::jsonb
                AND jsonb_typeof(stat->'name') = 'string'
                AND public.consignment_safe_observation_text(stat->>'name', 128)
                AND NOT ((stat->>'name') COLLATE "C" = ANY (stat_names))
                AND CASE WHEN jsonb_typeof(stat->'value') = 'number'
                         THEN abs((stat->>'value')::numeric) <= 1000000000 ELSE false END
                AND CASE jsonb_typeof(stat->'base')
                        WHEN 'null' THEN true
                        WHEN 'number' THEN abs((stat->>'base')::numeric) <= 1000000000
                        ELSE false END
            ) IS TRUE THEN RETURN false; END IF;
            stat_names := array_append(stat_names, stat->>'name');
        END LOOP;
    END LOOP;
    RETURN true;
END
$function$;

CREATE TABLE public.consignment_snapshots (
    id uuid PRIMARY KEY CONSTRAINT consignment_snapshot_id CHECK (id <> uuid '00000000-0000-0000-0000-000000000000'),
    listing_id uuid NOT NULL REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    generation bigint NOT NULL
        CONSTRAINT consignment_snapshot_generation CHECK (generation BETWEEN 1 AND 9007199254740991),
    adapter text NOT NULL CONSTRAINT consignment_snapshot_adapter CHECK (adapter = 'hvdata-equip-v1'),
    observed_at timestamptz NOT NULL CONSTRAINT consignment_snapshot_observed_at CHECK (isfinite(observed_at)),
    digest bytea NOT NULL CONSTRAINT consignment_snapshot_digest CHECK (octet_length(digest) = 32),
    world_id text NOT NULL CONSTRAINT consignment_snapshot_world_id CHECK (world_id IN ('main', 'isekai')),
    external_equipment_id text NOT NULL
        CONSTRAINT consignment_snapshot_external_equipment_id CHECK (external_equipment_id COLLATE "C" ~ '^[1-9][0-9]{0,31}$'),
    name text NOT NULL CONSTRAINT consignment_snapshot_name CHECK (public.consignment_safe_observation_text(name, 512)),
    category text NOT NULL
        CONSTRAINT consignment_snapshot_category CHECK (public.consignment_safe_observation_text(category, 128)),
    alt_name text
        CONSTRAINT consignment_snapshot_alt_name CHECK (public.consignment_safe_observation_text(alt_name, 512)),
    level_kind text NOT NULL,
    level_number integer,
    tradeable boolean NOT NULL,
    owner_name text NOT NULL
        CONSTRAINT consignment_snapshot_owner_name CHECK (public.consignment_safe_observation_text(owner_name, 256)),
    stat_groups jsonb NOT NULL
        CONSTRAINT consignment_snapshot_stat_groups CHECK (public.consignment_valid_stat_groups(stat_groups)),
    UNIQUE (listing_id, id),
    UNIQUE (listing_id, generation),
    CONSTRAINT consignment_snapshot_level CHECK ((
        CASE level_kind
            WHEN 'soulbound' THEN level_number IS NULL AND NOT tradeable
            WHEN 'unassigned' THEN level_number IS NULL
            WHEN 'assigned' THEN level_number BETWEEN 1 AND 100000
        END
    ) IS TRUE)
);

ALTER TABLE public.consignment_listings
    ADD CONSTRAINT consignment_listing_current_snapshot_fk FOREIGN KEY (id, current_snapshot_id)
    REFERENCES public.consignment_snapshots(listing_id, id) ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE public.consignment_registration_secrets (
    listing_id uuid PRIMARY KEY REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    aad_equipment_id uuid NOT NULL UNIQUE
        CONSTRAINT consignment_registration_aad_equipment_id CHECK (aad_equipment_id <> uuid '00000000-0000-0000-0000-000000000000'),
    ciphertext bytea,
    nonce bytea,
    encryption_key_id text,
    fingerprint text,
    created_at timestamptz NOT NULL CONSTRAINT consignment_registration_created_at CHECK (isfinite(created_at)),
    updated_at timestamptz NOT NULL
        CONSTRAINT consignment_registration_updated_at CHECK (isfinite(updated_at) AND updated_at >= created_at),
    retired_at timestamptz CONSTRAINT consignment_registration_retired_at CHECK (isfinite(retired_at)),
    CONSTRAINT consignment_registration_envelope CHECK ((
        CASE WHEN retired_at IS NULL THEN
            octet_length(ciphertext) > 0 AND octet_length(nonce) = 12
            AND encryption_key_id COLLATE "C" ~ '^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$'
            AND fingerprint COLLATE "C" ~ '^[a-f0-9]{64}$'
        ELSE ciphertext IS NULL AND nonce IS NULL AND encryption_key_id IS NULL AND fingerprint IS NULL
             AND retired_at = updated_at END
    ) IS TRUE)
);

CREATE INDEX consignment_registration_active_key_idx ON public.consignment_registration_secrets
    (encryption_key_id, listing_id) WHERE retired_at IS NULL;

CREATE TABLE public.consignment_replay_keys (
    id uuid PRIMARY KEY CONSTRAINT consignment_replay_key_id CHECK (id <> uuid '00000000-0000-0000-0000-000000000000'),
    write_current boolean NOT NULL,
    -- 32 字节比较密钥和 AES-GCM 的 16 字节认证标签。
    wrapped_key bytea NOT NULL CONSTRAINT consignment_replay_key_wrapped_key CHECK (octet_length(wrapped_key) = 48),
    nonce bytea NOT NULL CONSTRAINT consignment_replay_key_nonce CHECK (octet_length(nonce) = 12),
    encryption_key_id text NOT NULL
        CONSTRAINT consignment_replay_key_encryption_key_id CHECK (encryption_key_id COLLATE "C" ~ '^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$'),
    created_at timestamptz NOT NULL CONSTRAINT consignment_replay_key_created_at CHECK (isfinite(created_at)),
    updated_at timestamptz NOT NULL
        CONSTRAINT consignment_replay_key_updated_at CHECK (isfinite(updated_at) AND updated_at >= created_at)
);

CREATE UNIQUE INDEX consignment_replay_keys_write_current_idx ON public.consignment_replay_keys
    (write_current) WHERE write_current;
CREATE INDEX consignment_replay_keys_encryption_key_idx ON public.consignment_replay_keys
    (encryption_key_id, id);

-- 链接目标、身份及数值从原命令列和结构化回执交叉核对；没有任意文本字段。
-- 合同只定义了玩家/Admin 回执。内部成功回执补充端口重放所需的冻结时刻与安全原因。
-- UTC 文本固定形状后再校验真实日期，排除易变的时区别名、相对日期和无穷时刻。
CREATE FUNCTION public.consignment_result_time(value text) RETURNS boolean
LANGUAGE sql STABLE STRICT PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT value COLLATE "C" ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}([.][0-9]{1,6})?Z$'
       AND pg_input_is_valid(value, 'timestamp with time zone')
$function$;

CREATE FUNCTION public.consignment_valid_receipt(
    body jsonb, command_id uuid, operation text, listing_id uuid, status smallint
) RETURNS boolean
LANGUAGE sql STABLE PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT (
        CASE WHEN jsonb_typeof(body) = 'object' THEN
            body - ARRAY['command_id', 'operation', 'listing_id', 'listing_version',
                         'state', 'disposition', 'price']
                - CASE
                    WHEN status = 200 AND operation = 'apply_lookup' AND body->>'disposition' = 'rescheduled'
                        THEN ARRAY['next_attempt_at', 'last_reason']
                    WHEN status = 200 AND operation IN ('apply_lookup', 'auto_close')
                        AND body->>'disposition' IN ('published', 'rejected', 'closed', 'expired')
                        THEN ARRAY['expires_at', 'reason_code']
                    ELSE ARRAY[]::text[]
                  END = '{}'::jsonb
            AND body->'command_id' = to_jsonb(command_id)
            AND body->'operation' = to_jsonb(operation)
            AND body->'listing_id' = coalesce(to_jsonb(listing_id), 'null'::jsonb)
            AND CASE jsonb_typeof(body->'listing_version')
                    WHEN 'null' THEN true
                    WHEN 'number' THEN (body->>'listing_version') COLLATE "C" ~ '^[1-9][0-9]{0,15}$'
                        AND (body->>'listing_version')::numeric <= 9007199254740991
                    ELSE false END
            AND (body->'state' = 'null'::jsonb OR body->>'state' IN (
                'resolving', 'displayed', 'awaiting_deposit', 'rejected', 'expired', 'closed'
            ))
            AND CASE jsonb_typeof(body->'price')
                    WHEN 'null' THEN true
                    WHEN 'number' THEN (body->>'price') COLLATE "C" ~ '^[1-9][0-9]{0,9}$'
                        AND (body->>'price')::numeric <= 1000000000
                    ELSE false END
            AND CASE
                WHEN status >= 400 AND operation = 'apply_lookup' THEN listing_id IS NOT NULL AND body->>'disposition' = 'rejected'
                    AND body->'listing_version' = 'null'::jsonb AND body->'state' = 'null'::jsonb
                    AND body->'price' = 'null'::jsonb
                WHEN status >= 400 THEN body->>'disposition' = 'rejected'
                WHEN operation = 'register' THEN body->>'disposition' = 'registered'
                    AND listing_id IS NOT NULL AND body->>'listing_version' = '1'
                    AND body->>'state' = 'resolving' AND body->'price' <> 'null'::jsonb
                WHEN operation = 'reprice' THEN body->>'disposition' IN ('repriced', 'unchanged')
                    AND listing_id IS NOT NULL AND body->'listing_version' <> 'null'::jsonb
                    AND body->>'state' IN ('resolving', 'displayed', 'awaiting_deposit')
                    AND body->'price' <> 'null'::jsonb
                WHEN operation IN ('withdraw', 'admin_delist') THEN body->>'disposition' = 'closed'
                    AND listing_id IS NOT NULL AND body->'listing_version' <> 'null'::jsonb
                    AND body->>'state' = 'closed'
                WHEN operation = 'apply_lookup' AND body->>'disposition' = 'rescheduled' THEN
                    listing_id IS NOT NULL AND body->'state' = 'null'::jsonb
                    AND body->'listing_version' = 'null'::jsonb AND body->'price' = 'null'::jsonb
                    AND public.consignment_result_time(body->>'next_attempt_at')
                    AND body->>'last_reason' IN ('source_unavailable', 'source_timeout', 'source_rate_limited')
                WHEN operation = 'auto_close' AND body->>'disposition' IN ('unchanged', 'conflicts_recorded') THEN
                    listing_id IS NOT NULL AND body->'state' = 'null'::jsonb
                    AND body->'listing_version' = 'null'::jsonb AND body->'price' = 'null'::jsonb
                WHEN operation IN ('apply_lookup', 'auto_close') THEN
                    listing_id IS NOT NULL AND body->'listing_version' <> 'null'::jsonb
                    AND body->'price' <> 'null'::jsonb
                    AND public.consignment_result_time(body->>'expires_at')
                    AND CASE body->>'disposition'
                        WHEN 'published' THEN operation = 'apply_lookup'
                            AND body->>'state' IN ('displayed', 'awaiting_deposit')
                            AND body->'reason_code' = 'null'::jsonb
                        WHEN 'rejected' THEN operation = 'apply_lookup' AND body->>'state' = 'rejected'
                            AND public.consignment_reason_state(body->>'reason_code') IN ('rejected', 'rejected_with_snapshot')
                        WHEN 'closed' THEN body->>'state' = 'closed'
                            AND public.consignment_reason_state(body->>'reason_code') = 'closed'
                        WHEN 'expired' THEN body->>'state' = 'expired'
                            AND public.consignment_reason_state(body->>'reason_code') = 'expired'
                        END
            END
        END
    ) IS TRUE
$function$;

CREATE TABLE public.consignment_commands (
    command_id uuid PRIMARY KEY
        CONSTRAINT consignment_command_command_id CHECK (command_id <> uuid '00000000-0000-0000-0000-000000000000'),
    actor_kind text NOT NULL,
    actor_ref text NOT NULL,
    operation text NOT NULL,
    request_target text NOT NULL,
    request_digest bytea NOT NULL
        CONSTRAINT consignment_command_request_digest CHECK (octet_length(request_digest) = 32),
    replay_key_id uuid REFERENCES public.consignment_replay_keys(id) ON DELETE RESTRICT,
    listing_id uuid REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    result_status smallint NOT NULL,
    result_code text NOT NULL,
    result_body jsonb NOT NULL,
    created_at timestamptz NOT NULL CONSTRAINT consignment_command_created_at CHECK (isfinite(created_at)),
    CONSTRAINT consignment_command_actor CHECK ((
        CASE actor_kind
            WHEN 'public_user' THEN operation IN ('register', 'reprice', 'withdraw')
                AND public.consignment_positive_uuid(actor_ref)
            WHEN 'admin' THEN operation = 'admin_delist'
                AND public.consignment_valid_text(actor_ref, 256) AND strpos(actor_ref, ':') = 0
            WHEN 'worker' THEN operation = 'apply_lookup' AND public.consignment_valid_text(actor_ref, 256)
            WHEN 'system' THEN operation = 'auto_close' AND public.consignment_valid_text(actor_ref, 256)
        END
    ) IS TRUE),
    -- 不变量 1、6：玩家和 Admin 不能占用 Worker 或系统派生的 UUIDv5。
    CONSTRAINT consignment_command_uuid_version CHECK ((
        pg_catalog.uuid_extract_version(command_id) =
        CASE actor_kind
            WHEN 'public_user' THEN 4
            WHEN 'admin' THEN 4
            WHEN 'worker' THEN 5
            WHEN 'system' THEN 5
        END
    ) IS TRUE),
    CONSTRAINT consignment_command_target CHECK (
        (operation = 'register' AND request_target = 'new' AND replay_key_id IS NOT NULL
            AND (result_status = 202) = (listing_id IS NOT NULL))
        OR (operation <> 'register' AND public.consignment_positive_uuid(request_target)
            AND replay_key_id IS NULL AND (listing_id IS NULL OR listing_id::text = request_target))
    ),
    CONSTRAINT consignment_command_result_code CHECK (
        (result_status = 202 AND operation = 'register' AND result_code = 'accepted')
        OR (result_status = 200 AND operation <> 'register' AND result_code = 'ok')
        OR (operation = 'register' AND (
            (result_status = 403 AND result_code = 'participant_ineligible')
            OR (result_status = 409 AND result_code IN (
                'already_open', 'equipment_busy', 'history_unproven', 'history_owner_mismatch',
                'history_alias_conflict', 'fee_changed', 'world_unavailable'
            ))
            OR (result_status = 429 AND result_code IN ('registration_rate_limited', 'listing_limit_reached'))
        ))
        OR (operation = 'apply_lookup' AND result_status = 409 AND result_code = 'listing_not_active')
        OR (operation IN ('reprice', 'withdraw', 'admin_delist') AND (
            (result_status = 404 AND result_code = 'listing_not_found')
            OR (result_status = 409 AND result_code IN ('stale_version', 'listing_not_active'))
        ))
    ),
    CONSTRAINT consignment_command_receipt CHECK (
        public.consignment_valid_receipt(result_body, command_id, operation, listing_id, result_status)
    )
);

CREATE INDEX consignment_commands_actor_idx ON public.consignment_commands (actor_kind, actor_ref, created_at);
CREATE INDEX consignment_commands_listing_idx ON public.consignment_commands (listing_id);
CREATE INDEX consignment_commands_replay_key_idx ON public.consignment_commands (replay_key_id);

CREATE TABLE public.consignment_events (
    listing_id uuid NOT NULL REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    state_version bigint NOT NULL
        CONSTRAINT consignment_event_state_version CHECK (state_version BETWEEN 1 AND 9007199254740991),
    command_id uuid NOT NULL REFERENCES public.consignment_commands(command_id) ON DELETE RESTRICT,
    actor_kind text NOT NULL,
    event_kind text NOT NULL,
    from_state text,
    to_state text NOT NULL,
    reason_code text,
    price bigint NOT NULL CONSTRAINT consignment_event_price CHECK (price BETWEEN 1 AND 1000000000),
    occurred_at timestamptz NOT NULL CONSTRAINT consignment_event_occurred_at CHECK (isfinite(occurred_at)),
    PRIMARY KEY (listing_id, state_version),
    CONSTRAINT consignment_event_edge CHECK ((
        CASE
            WHEN state_version = 1 THEN event_kind = 'registered' AND actor_kind = 'public_user'
                AND from_state IS NULL AND to_state = 'resolving' AND reason_code IS NULL
            WHEN from_state IN ('resolving', 'displayed', 'awaiting_deposit') THEN
                CASE event_kind
                    WHEN 'repriced' THEN actor_kind = 'public_user' AND to_state = from_state AND reason_code IS NULL
                    WHEN 'published' THEN actor_kind = 'worker' AND from_state = 'resolving'
                        AND to_state IN ('displayed', 'awaiting_deposit') AND reason_code IS NULL
                    WHEN 'rejected' THEN actor_kind = 'worker' AND from_state = 'resolving' AND to_state = 'rejected'
                        AND public.consignment_reason_state(reason_code) IN ('rejected', 'rejected_with_snapshot')
                    WHEN 'expired' THEN actor_kind = 'system' AND to_state = 'expired' AND reason_code =
                        CASE from_state WHEN 'resolving' THEN 'lookup_deadline'
                            WHEN 'displayed' THEN 'display_expired' ELSE 'deposit_expired' END
                    WHEN 'closed' THEN to_state = 'closed' AND
                        CASE actor_kind
                            WHEN 'public_user' THEN reason_code = 'seller_cancelled'
                            WHEN 'admin' THEN reason_code = 'admin_delisted'
                            WHEN 'system' THEN reason_code IN ('auction_lot_created', 'seller_ineligible', 'service_disabled')
                        END
                END
        END
    ) IS TRUE)
);

CREATE INDEX consignment_events_command_idx ON public.consignment_events (command_id);

CREATE TABLE public.consignment_listing_lot_baselines (
    listing_id uuid NOT NULL REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    lot_id uuid NOT NULL REFERENCES public.lots(id) ON DELETE RESTRICT
        CONSTRAINT consignment_baseline_lot_id CHECK (lot_id <> uuid '00000000-0000-0000-0000-000000000000'),
    PRIMARY KEY (listing_id, lot_id)
);
CREATE INDEX consignment_listing_lot_baselines_lot_idx
    ON public.consignment_listing_lot_baselines (lot_id, listing_id);

CREATE TABLE public.consignment_listing_auction_conflicts (
    listing_id uuid NOT NULL REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    lot_id uuid NOT NULL REFERENCES public.lots(id) ON DELETE RESTRICT
        CONSTRAINT consignment_conflict_lot_id CHECK (lot_id <> uuid '00000000-0000-0000-0000-000000000000'),
    detected_at timestamptz NOT NULL CONSTRAINT consignment_conflict_detected_at CHECK (isfinite(detected_at)),
    command_id uuid NOT NULL REFERENCES public.consignment_commands(command_id) ON DELETE RESTRICT,
    PRIMARY KEY (listing_id, lot_id)
);
CREATE INDEX consignment_listing_auction_conflicts_lot_idx
    ON public.consignment_listing_auction_conflicts (lot_id, listing_id);
CREATE INDEX consignment_listing_auction_conflicts_command_idx
    ON public.consignment_listing_auction_conflicts (command_id);

CREATE TABLE public.consignment_lookup_work (
    id uuid PRIMARY KEY CONSTRAINT consignment_lookup_work_id CHECK (id <> uuid '00000000-0000-0000-0000-000000000000'),
    listing_id uuid NOT NULL REFERENCES public.consignment_listings(id) ON DELETE RESTRICT,
    generation bigint NOT NULL
        CONSTRAINT consignment_lookup_work_generation CHECK (generation BETWEEN 1 AND 9007199254740991),
    state text NOT NULL,
    attempt_count smallint NOT NULL
        CONSTRAINT consignment_lookup_work_attempt_count CHECK (attempt_count BETWEEN 0 AND 6),
    fence bigint NOT NULL CONSTRAINT consignment_lookup_work_fence CHECK (fence >= 0),
    next_attempt_at timestamptz CONSTRAINT consignment_lookup_work_next_attempt_at CHECK (isfinite(next_attempt_at)),
    lease_owner text,
    token uuid CONSTRAINT consignment_lookup_work_token CHECK (token <> uuid '00000000-0000-0000-0000-000000000000'),
    lease_until timestamptz CONSTRAINT consignment_lookup_work_lease_until CHECK (isfinite(lease_until)),
    network_deadline timestamptz,
    last_reason text
        CONSTRAINT consignment_lookup_work_last_reason CHECK (last_reason IN ('source_unavailable', 'source_timeout', 'source_rate_limited')),
    completed_at timestamptz CONSTRAINT consignment_lookup_work_completed_at CHECK (isfinite(completed_at)),
    created_at timestamptz NOT NULL CONSTRAINT consignment_lookup_work_created_at CHECK (isfinite(created_at)),
    updated_at timestamptz NOT NULL
        CONSTRAINT consignment_lookup_work_updated_at CHECK (isfinite(updated_at) AND updated_at >= created_at),
    UNIQUE (listing_id, generation),
    CONSTRAINT consignment_lookup_work_state CHECK ((
        CASE state
            WHEN 'queued' THEN next_attempt_at IS NOT NULL AND completed_at IS NULL
            WHEN 'leased' THEN next_attempt_at IS NULL AND completed_at IS NULL
                AND fence > 0 AND attempt_count > 0
            WHEN 'done' THEN next_attempt_at IS NULL AND completed_at IS NOT NULL
            WHEN 'cancelled' THEN next_attempt_at IS NULL AND completed_at IS NOT NULL
        END
        AND CASE WHEN state = 'leased' THEN
            public.consignment_valid_text(lease_owner, 256) AND token IS NOT NULL AND lease_until IS NOT NULL
            AND network_deadline IS NOT NULL AND isfinite(network_deadline) AND network_deadline <= lease_until
        ELSE lease_owner IS NULL AND token IS NULL AND lease_until IS NULL AND network_deadline IS NULL END
    ) IS TRUE)
);
CREATE INDEX consignment_lookup_work_queued_idx ON public.consignment_lookup_work
    (next_attempt_at, id) WHERE state = 'queued';
CREATE INDEX consignment_lookup_work_leased_idx ON public.consignment_lookup_work
    (lease_until, id) WHERE state = 'leased';

CREATE TABLE public.consignment_lookup_control (
    id smallint PRIMARY KEY CONSTRAINT consignment_lookup_control_id CHECK (id = 1),
    enabled_epoch bigint NOT NULL
        CONSTRAINT consignment_lookup_control_enabled_epoch CHECK (enabled_epoch BETWEEN 1 AND 9007199254740991),
    admitting boolean NOT NULL,
    next_allowed_at timestamptz NOT NULL
        CONSTRAINT consignment_lookup_control_next_allowed_at CHECK (isfinite(next_allowed_at)),
    cooldown_until timestamptz CONSTRAINT consignment_lookup_control_cooldown_until CHECK (isfinite(cooldown_until)),
    holder_work_id uuid REFERENCES public.consignment_lookup_work(id) ON DELETE RESTRICT,
    holder_fence bigint CONSTRAINT consignment_lookup_control_holder_fence CHECK (holder_fence > 0),
    holder_token uuid
        CONSTRAINT consignment_lookup_control_holder_token CHECK (holder_token <> uuid '00000000-0000-0000-0000-000000000000'),
    permit_until timestamptz CONSTRAINT consignment_lookup_control_permit_until CHECK (isfinite(permit_until)),
    worker_ready_until timestamptz
        CONSTRAINT consignment_lookup_control_worker_ready_until CHECK (isfinite(worker_ready_until)),
    scan_after uuid
        CONSTRAINT consignment_lookup_control_scan_after CHECK (scan_after <> uuid '00000000-0000-0000-0000-000000000000'),
    CONSTRAINT consignment_lookup_control_holder CHECK (
        num_nonnulls(holder_work_id, holder_fence, holder_token, permit_until) IN (0, 4)
    )
);

INSERT INTO public.consignment_lookup_control (
    id, enabled_epoch, admitting, next_allowed_at, cooldown_until, holder_work_id,
    holder_fence, holder_token, permit_until, worker_ready_until, scan_after
) VALUES (1, 1, false, transaction_timestamp(), NULL, NULL, NULL, NULL, NULL, NULL, NULL);

-- 挂单迁移（7A-2）：含 sale_pending -> held_off_market（未付收回）分支。
CREATE OR REPLACE FUNCTION public.consignment_guard_listing() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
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
        -- 成交（000136）：只有买家确领原件（position 同事务进入 handed_over）才关闭为 sold；
        -- 未付收回转下架（7A-2）见下方 held_off_market 分支；止售转移与撤回另有归属。
        IF NEW.state = 'closed' THEN
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS DISTINCT FROM 'sold'
               OR NOT EXISTS (
                   SELECT 1 FROM public.consignment_custody_positions AS position_row
                   WHERE position_row.listing_id = NEW.id AND position_row.state = 'handed_over'
                     AND position_row.xmin = pg_current_xact_id()::xid
               ) THEN
                RAISE EXCEPTION '寄售成交关闭必须同事务确领原件，且不能改价、快照或期限'
                    USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_transition';
            END IF;
        ELSIF NEW.state = 'held_off_market' THEN
            -- 未付收回（7A-2）：同事务必须已写入本挂单 Sale 的处置行（关闭原买方交割、挂单效果为
            -- held_unpaid_recovered）与 cancelled_unpaid 封闭事实；事件与回执由 consignment_check_listing_event
            -- 绑定 worker 的 resolve_return 命令（不变量 2、3、6）。
            IF NEW.price <> OLD.price
               OR NEW.current_snapshot_id IS DISTINCT FROM OLD.current_snapshot_id
               OR NEW.expires_at <> OLD.expires_at
               OR NEW.reason_code IS DISTINCT FROM 'unpaid_recovered'
               OR NOT EXISTS (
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

CREATE TRIGGER consignment_guard_listing BEFORE INSERT OR UPDATE ON public.consignment_listings
FOR EACH ROW EXECUTE FUNCTION public.consignment_guard_listing();

-- 挂单版本的同事务事件核对（含 details_updated 与 offer_accepted 分支）。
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

CREATE CONSTRAINT TRIGGER consignment_listing_version_event
AFTER INSERT OR UPDATE ON public.consignment_listings DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.consignment_check_listing_event();

-- 成功回执必须与同版本事件同事务；v2 的止售与预约同态增版也走这条检查。
CREATE OR REPLACE FUNCTION public.consignment_check_command_event() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM public.consignment_events AS e
        WHERE e.command_id = NEW.command_id AND e.listing_id = NEW.listing_id
          AND e.state_version = (NEW.result_body->>'listing_version')::bigint
          AND e.event_kind = NEW.result_body->>'disposition'
          AND e.xmin = pg_current_xact_id()::xid
    ) THEN
        RAISE EXCEPTION '寄售成功回执缺少同事务的匹配事件'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_command_version_event';
    END IF;
    RETURN NULL;
END
$function$;

CREATE CONSTRAINT TRIGGER consignment_command_version_event
AFTER INSERT ON public.consignment_commands DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
WHEN (NEW.result_status < 400 AND NEW.result_body->>'disposition' IN
    ('registered', 'repriced', 'closed', 'published', 'rejected', 'expired'))
EXECUTE FUNCTION public.consignment_check_command_event();

CREATE FUNCTION public.consignment_check_event_version() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM public.consignment_listings AS l
        WHERE l.id = NEW.listing_id AND l.state_version >= NEW.state_version
    ) THEN
        RAISE EXCEPTION '寄售事件没有对应的挂单版本'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_event_has_version';
    END IF;
    RETURN NULL;
END
$function$;

CREATE CONSTRAINT TRIGGER consignment_event_has_version
AFTER INSERT ON public.consignment_events DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.consignment_check_event_version();

CREATE FUNCTION public.consignment_check_snapshot_identity() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM public.consignment_listings AS l
        WHERE l.id = NEW.listing_id AND l.world_id = NEW.world_id
          AND l.external_equipment_id = NEW.external_equipment_id
    ) THEN
        RAISE EXCEPTION '寄售快照与挂单装备身份不一致'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_snapshot_identity';
    END IF;
    RETURN NEW;
END
$function$;

CREATE TRIGGER consignment_snapshot_identity AFTER INSERT ON public.consignment_snapshots
FOR EACH ROW EXECUTE FUNCTION public.consignment_check_snapshot_identity();

-- 不变量 6、8：登记集合只能在首条登记命令的事务内建立，事后碰撞不能被补成历史。
CREATE FUNCTION public.consignment_check_lot_link() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM public.consignment_listings AS l
        CROSS JOIN public.lots AS a
        JOIN public.equipment AS equip ON equip.id = a.equipment_id
        WHERE l.id = NEW.listing_id AND a.id = NEW.lot_id AND equip.world_id = l.world_id
          AND public.consignment_eid_alias(equip.external_equipment_id) = l.external_equipment_id
          -- 寄售写入使用顶层事务；拍卖收件在独立顶层事务建立 lot。
          AND a.xmin <> pg_current_xact_id()::xid
    ) THEN
        RAISE EXCEPTION '寄售关联 lot 与挂单装备身份或提交快照不一致'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_lot_identity';
    END IF;

    IF TG_TABLE_NAME = 'consignment_listing_lot_baselines' THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_listings AS l
            JOIN public.consignment_events AS e ON e.listing_id = l.id AND e.state_version = 1
            JOIN public.consignment_commands AS c ON c.command_id = e.command_id
            WHERE l.id = NEW.listing_id AND l.registration_xact_id = pg_current_xact_id()
              -- 寄售登记必须在顶层事务写挂单；保存点行的 xmin 不匹配。
              AND l.xmin = pg_current_xact_id()::xid
              AND c.operation = 'register' AND c.result_status = 202 AND c.listing_id = l.id
              -- 寄售登记命令也必须在同一个顶层事务写入。
              AND c.xmin = pg_current_xact_id()::xid
        ) THEN
            RAISE EXCEPTION '寄售基线必须随首次登记提交'
                USING ERRCODE = '23514', CONSTRAINT = 'consignment_baseline_registration';
        END IF;
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_listing_auction_conflicts AS c
            WHERE c.listing_id = NEW.listing_id AND c.lot_id = NEW.lot_id
        ) THEN RETURN NULL; END IF;
    ELSE
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_listing_lot_baselines AS b
            WHERE b.listing_id = NEW.listing_id AND b.lot_id = NEW.lot_id
        ) THEN RETURN NULL; END IF;
    END IF;
    RAISE EXCEPTION '寄售登记基线与碰撞事实重叠'
        USING ERRCODE = '23514', CONSTRAINT = 'consignment_lot_baseline_disjoint';
END
$function$;

CREATE CONSTRAINT TRIGGER consignment_baseline_lot_identity
AFTER INSERT ON public.consignment_listing_lot_baselines DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.consignment_check_lot_link();
CREATE CONSTRAINT TRIGGER consignment_conflict_lot_identity
AFTER INSERT ON public.consignment_listing_auction_conflicts DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.consignment_check_lot_link();

-- 不变量 7：退休只清除信封，轮换不得恢复已退休的登记凭证。
CREATE FUNCTION public.consignment_guard_retired_envelope() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF OLD.retired_at IS NOT NULL AND OLD IS DISTINCT FROM NEW THEN
        RAISE EXCEPTION '已退休的寄售信封不能修改'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_registration_retirement';
    END IF;
    RETURN NEW;
END
$function$;

CREATE TRIGGER consignment_registration_retirement BEFORE UPDATE ON public.consignment_registration_secrets
FOR EACH ROW EXECUTE FUNCTION public.consignment_guard_retired_envelope();

-- 不变量 1、3、8：事实只追加，维护账号也不能经普通 SQL 改写。
CREATE FUNCTION public.consignment_reject_fact_mutation() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    RAISE EXCEPTION '寄售历史事实只允许追加' USING ERRCODE = '55000';
END
$function$;

CREATE TRIGGER consignment_commands_append_only BEFORE UPDATE OR DELETE ON public.consignment_commands
FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_commands_no_truncate BEFORE TRUNCATE ON public.consignment_commands
FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_events_append_only BEFORE UPDATE OR DELETE ON public.consignment_events
FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_events_no_truncate BEFORE TRUNCATE ON public.consignment_events
FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_snapshots_append_only BEFORE UPDATE OR DELETE ON public.consignment_snapshots
FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_snapshots_no_truncate BEFORE TRUNCATE ON public.consignment_snapshots
FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_baselines_append_only BEFORE UPDATE OR DELETE ON public.consignment_listing_lot_baselines
FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_baselines_no_truncate BEFORE TRUNCATE ON public.consignment_listing_lot_baselines
FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_conflicts_append_only BEFORE UPDATE OR DELETE ON public.consignment_listing_auction_conflicts
FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_conflicts_no_truncate BEFORE TRUNCATE ON public.consignment_listing_auction_conflicts
FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();

-- 以 000131 的授权入口为底稿：先经 000122 校验并重建基线 ACL，再收紧资金来源写入面。
-- 不变量 7、8：寄售信封按列更新，只追加事实不授予改写权限。恢复重授权也沿用同一入口。
CREATE OR REPLACE FUNCTION public.apply_auction_runtime_privileges()
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $function$
DECLARE
    function_owner oid;
    grantee record;
BEGIN
    PERFORM public.apply_auction_runtime_privileges_000122();
    REVOKE INSERT, UPDATE, DELETE ON TABLE public.settlement_funding_sources FROM auction_runtime;
    REVOKE INSERT (issued_amount), UPDATE (issued_amount)
        ON TABLE public.settlement_funding_sources FROM auction_runtime;
    GRANT INSERT (id, uid, kind, source_key, amount, proof_digest)
        ON TABLE public.settlement_funding_sources TO auction_runtime;

    GRANT INSERT ON TABLE
        consignment_commands, consignment_events, consignment_snapshots,
        consignment_listing_lot_baselines, consignment_listing_auction_conflicts,
        consignment_listings, consignment_registration_secrets, consignment_replay_keys,
        consignment_lookup_work TO auction_runtime;

    GRANT UPDATE (state, price, state_version, current_snapshot_id, reason_code, updated_at, expires_at)
        ON public.consignment_listings TO auction_runtime;
    GRANT UPDATE (ciphertext, nonce, encryption_key_id, fingerprint, updated_at, retired_at)
        ON public.consignment_registration_secrets TO auction_runtime;
    GRANT UPDATE (write_current, wrapped_key, nonce, encryption_key_id, updated_at)
        ON public.consignment_replay_keys TO auction_runtime;
    GRANT UPDATE (state, attempt_count, fence, next_attempt_at, lease_owner, token, lease_until, network_deadline,
                  last_reason, completed_at, updated_at)
        ON public.consignment_lookup_work TO auction_runtime;
    GRANT UPDATE (enabled_epoch, admitting, next_allowed_at, cooldown_until, holder_work_id,
                  holder_fence, holder_token, permit_until, worker_ready_until, scan_after)
        ON public.consignment_lookup_control TO auction_runtime;

    -- 与 000131 入口一致：运行账号不能执行授权链上的任何函数；`pg_restore --no-privileges`
    -- 恢复默认 ACL 后，重放本入口必须重新收口入口与 `_000122`（`_000117` 由 `_000122` 收口）。
    SELECT procedure.proowner INTO function_owner
    FROM pg_catalog.pg_proc AS procedure
    WHERE procedure.oid = 'public.apply_auction_runtime_privileges()'::pg_catalog.regprocedure;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000122() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname
        FROM pg_catalog.pg_roles AS role
        WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000122() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000122() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (132, 'breaking');
