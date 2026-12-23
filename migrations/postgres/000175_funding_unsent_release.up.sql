-- 资金占用释放事实与释放授权的补寄（owner：auction-storage 的 delivery/unsent_release 与
-- settlement/funding/release；规则见 docs/contracts/database.md 的“结算、资金、恢复与投递”）。
--
-- 目的：带资金占用的货款、退款投递若被系统确定地记为“未开始外写且结果确定”，资金分配却停在 unknown，
-- 此前没有任何出口。运维命令 auction-cli settlement release-unsent 在一个事务里把该分配恢复为 available、
-- 退役旧投递，并把履约重置为下一派发编号，由既有履约 Worker 换新投递身份重寄。
--
-- 不变量：
--   1. 释放命令以 command_id 为主键并带请求摘要：同命令同摘要重放原结果，同命令异摘要拒绝（写端判定）。
--   3、8. 释放事实、状态分录 release 与派发历史都只追加：行触发器拒绝 UPDATE、DELETE，语句触发器拒绝
--      TRUNCATE。
--   6. 每个投递至多释放一次；每个 (义务, 派发编号) 至多由一条释放事实授权。补寄的授权来源恰为一种：退件
--      案件或释放事实；释放授权的派发行必须与释放事实的义务和派发编号一致（复合外键，失败关闭）。
--   proof_tier 闭集只有 system_not_started：只接受系统已持久记录的未外写事实，不接受操作者声明。
--
-- 兼容等级 breaking：旧程序不认识分录种类 release、失败码 funding_released_unsent 与第二种派发授权来源
-- （旧的 record_dispatch 对释放授权的派发写不出授权来源，会被新约束拒绝）。回退旧程序前须确认
-- settlement_unsent_releases 为空，或其授权的补寄都已完成。

LOCK TABLE public.settlement_funding_entries, public.settlement_fulfillment_dispatches
    IN SHARE ROW EXCLUSIVE MODE;

ALTER TABLE public.settlement_funding_entries
    DROP CONSTRAINT c6_entry_kind_ck,
    ADD CONSTRAINT c6_entry_kind_ck CHECK (kind IN (
        'issue', 'transfer', 'reserve', 'in_flight', 'unknown', 'spent', 'return', 'claimed',
        'release'
    ));

CREATE TABLE public.settlement_unsent_releases (
    command_id uuid PRIMARY KEY
        CHECK (command_id <> '00000000-0000-0000-0000-000000000000'),
    -- 被释放的旧投递；每个投递至多释放一次。
    delivery_id uuid NOT NULL UNIQUE REFERENCES public.deliveries(id) ON DELETE RESTRICT,
    obligation_id uuid NOT NULL REFERENCES public.settlement_obligations(id) ON DELETE RESTRICT,
    uid text NOT NULL REFERENCES public.settlement_funding_accounts(uid) ON DELETE RESTRICT,
    allocation_id uuid NOT NULL
        REFERENCES public.settlement_funding_allocations(id) ON DELETE RESTRICT,
    amount bigint NOT NULL CHECK (amount > 0),
    proof_tier text NOT NULL CHECK (proof_tier IN ('system_not_started')),
    -- 本次释放授权的补寄派发编号。
    released_dispatch_no integer NOT NULL CHECK (released_dispatch_no >= 2),
    request_digest bytea NOT NULL CHECK (octet_length(request_digest) = 32),
    actor text NOT NULL CHECK (
        length(actor) BETWEEN 1 AND 128 AND actor = btrim(actor) AND actor !~ '[[:cntrl:]]'
    ),
    reason text NOT NULL CHECK (
        length(reason) BETWEEN 1 AND 2048 AND reason = btrim(reason) AND reason !~ '[[:cntrl:]]'
    ),
    original_snapshot jsonb NOT NULL CHECK (jsonb_typeof(original_snapshot) = 'object'),
    result jsonb NOT NULL CHECK (jsonb_typeof(result) = 'object'),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp() CHECK (isfinite(created_at)),
    UNIQUE (obligation_id, released_dispatch_no),
    -- 供派发历史的复合外键引用。
    UNIQUE (command_id, obligation_id, released_dispatch_no)
);

COMMENT ON TABLE public.settlement_unsent_releases IS
    '系统已证明未开始外写的带资金投递的占用释放事实（只追加）：释放命令账本、原快照与其授权的补寄派发编号';

CREATE TRIGGER settlement_unsent_releases_append_only
BEFORE UPDATE OR DELETE ON public.settlement_unsent_releases
FOR EACH ROW EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();
CREATE TRIGGER settlement_unsent_releases_no_truncate
BEFORE TRUNCATE ON public.settlement_unsent_releases
FOR EACH STATEMENT EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();

-- 派发历史的第二种授权来源。新列可空且无默认值，不触发既有的只追加行触发器。
ALTER TABLE public.settlement_fulfillment_dispatches
    ADD COLUMN authorized_by_release uuid UNIQUE,
    ADD CONSTRAINT settlement_fulfillment_dispatches_release_fk
        FOREIGN KEY (authorized_by_release, obligation_id, dispatch_no)
        REFERENCES public.settlement_unsent_releases
            (command_id, obligation_id, released_dispatch_no)
        ON DELETE RESTRICT,
    DROP CONSTRAINT settlement_fulfillment_dispatches_check,
    ADD CONSTRAINT settlement_fulfillment_dispatches_check CHECK (
        (dispatch_no = 1 AND authorized_by IS NULL AND authorized_by_release IS NULL)
        OR (dispatch_no > 1 AND num_nonnulls(authorized_by, authorized_by_release) = 1)
    );

COMMENT ON COLUMN public.settlement_fulfillment_dispatches.authorized_by_release IS
    '授权这次补寄的资金占用释放事实；与 authorized_by（退件案件）恰有一个非空，首寄两者皆空';

-- 最小权限入口包装：沿用 000156/000157/000161/000163/000165/000172 的改名包装链（前驱以定义它的迁移
-- 000172 为后缀），只追加本表的授权，不重写既有授权列表。运行账号对新表必须保留 SELECT（备份以运行
-- 账号执行 pg_dump）。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000172;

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
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000172() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000172() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000172();

    -- 释放事实只追加：运行账号仅查询与插入。
    REVOKE ALL ON TABLE public.settlement_unsent_releases FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.settlement_unsent_releases TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000172() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000172() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000172() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (175, 'breaking');
