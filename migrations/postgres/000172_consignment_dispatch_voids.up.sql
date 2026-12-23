-- 寄售派发“已起写但系统证明未写信”的作废事实（owner：auction-storage 的寄售派发 consignment/dispatch；
-- 规则见 docs/contracts/database.md 的“投递与邮件”）。
--
-- 目的：寄售轮起写提交后，若系统能证明这次起写没有往写信页写过东西（执行器零写），或写过的草稿已被本系统
-- 在一次 POST 中确认丢弃，就追加一条作废事实。作废只授予同一轮、同一投递以新 fence 重新起写的资格；
-- 在重发取得 Sent 绑定之前，恢复类判据仍把这条腿当作未收口。
--
-- 不变量：
--   1. command_id 唯一且带请求摘要：同命令同摘要重放原事实，同命令异摘要冲突（由存储写端判定）。
--   4、6. 已有 Sent 绑定的尝试不得作废；只能作废投递当前 fence 上仍在 sending 的尝试（本表自身的插入守卫
--      c9_guard_dispatch_void，失败关闭）。每个尝试、每个 (投递, fence) 至多一条作废。
--   8. 只追加：行触发器拒绝 UPDATE/DELETE，语句触发器拒绝 TRUNCATE。
-- basis 闭集预留 admin_attested（人工认定），当前写端不接受它，表内不会出现该值。
--
-- 兼容等级 compatible：纯新增一张表、它自身的守卫函数与触发器，不改任何既有表、约束、触发器与闭集；授权
-- 入口只按改名包装链追加本表与新函数的授权。旧程序在新库上不读不写本表；遇到“投递 pending 但已有旧起写
-- 事实”的行，旧 mark_write_started 仍回答“已提交”（零 POST），旧的未知派发判据仍为真——失败关闭、无双发。

CREATE TABLE public.consignment_dispatch_voids (
    attempt_id uuid NOT NULL CONSTRAINT c9_void_pk PRIMARY KEY,
    delivery_id uuid NOT NULL,
    fence bigint NOT NULL,
    basis text NOT NULL,
    basis_code text NOT NULL,
    actor_type text NOT NULL,
    actor_id text NOT NULL,
    reason text,
    command_id uuid NOT NULL,
    request_digest bytea NOT NULL,
    voided_at timestamptz NOT NULL,
    CONSTRAINT c9_void_attempt_fk FOREIGN KEY (attempt_id, delivery_id, fence)
        REFERENCES public.consignment_dispatch_attempts (attempt_id, delivery_id, fence)
        ON DELETE RESTRICT,
    CONSTRAINT c9_void_delivery_fence_uq UNIQUE (delivery_id, fence),
    CONSTRAINT c9_void_basis_ck
        CHECK (basis IN ('executor_no_write', 'compose_discarded', 'admin_attested')),
    CONSTRAINT c9_void_actor_ck CHECK (
        actor_type IN ('worker', 'admin')
        AND (basis = 'admin_attested') = (actor_type = 'admin')
        AND public.consignment_valid_text(actor_id, 256)),
    CONSTRAINT c9_void_reason_ck CHECK ((basis = 'admin_attested') = (reason IS NOT NULL)),
    CONSTRAINT c9_void_code_ck CHECK (basis_code ~ '^[a-z][a-z0-9_]{0,63}$'),
    CONSTRAINT c9_void_digest_ck CHECK (octet_length(request_digest) = 32),
    CONSTRAINT c9_void_time_ck CHECK (isfinite(voided_at)),
    CONSTRAINT c9_void_command_uq UNIQUE (command_id)
);

-- 插入守卫：只读两张既有表，不给它们加任何触发器（给既有表加会拒绝旧写入的触发器属 breaking）。
-- “已作废的尝试不得再绑定 Sent”一侧由存储写端 record_evidence 在投递行锁下承担。
CREATE FUNCTION public.c9_guard_dispatch_void() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF EXISTS (SELECT 1 FROM public.delivery_sent_bindings AS sent
               WHERE sent.delivery_id = NEW.delivery_id AND sent.fencing_version = NEW.fence) THEN
        RAISE EXCEPTION '已有 Sent 绑定的派发尝试不得作废'
            USING ERRCODE = '23514', CONSTRAINT = 'c9_void_not_sent';
    END IF;
    IF NOT EXISTS (SELECT 1 FROM public.deliveries AS delivery
                   WHERE delivery.id = NEW.delivery_id AND delivery.status = 'sending'
                     AND delivery.fencing_version = NEW.fence) THEN
        RAISE EXCEPTION '只能作废投递当前 fence 上仍在 sending 的派发尝试'
            USING ERRCODE = '23514', CONSTRAINT = 'c9_void_current_sending';
    END IF;
    RETURN NEW;
END
$function$;

CREATE TRIGGER c9_dispatch_void_guard
BEFORE INSERT ON public.consignment_dispatch_voids
FOR EACH ROW EXECUTE FUNCTION public.c9_guard_dispatch_void();
CREATE TRIGGER c9_dispatch_voids_append_only
BEFORE UPDATE OR DELETE ON public.consignment_dispatch_voids
FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER c9_dispatch_voids_no_truncate
BEFORE TRUNCATE ON public.consignment_dispatch_voids
FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();

-- 最小权限入口包装：沿用 000156/000157/000161/000163/000165 的改名包装链（前驱以定义它的迁移 000165 为后缀），
-- 只追加本表与新守卫函数的授权，不重写完整授权列表。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000165;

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
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000165() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000165() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000165();

    -- 作废事实只追加：运行账号仅查询与插入。
    REVOKE ALL ON TABLE public.consignment_dispatch_voids FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.consignment_dispatch_voids TO auction_runtime;
    -- 插入守卫触发器函数：运行账号可执行、PUBLIC 不可执行。
    REVOKE ALL ON FUNCTION public.c9_guard_dispatch_void() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.c9_guard_dispatch_void() TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000165() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000165() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000165() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (172, 'compatible');
