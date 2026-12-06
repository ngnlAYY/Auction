-- 寄售订单持久行：每份寄售合同一行，持久化订单阶段唯一入口在同事务里投影出的订单态与投影口径版本，
-- 供带订单态筛选的订单列表按索引取候选、计数与分页。
-- owner: auction-storage（寄售订单读侧与订单阶段唯一入口）
--
-- 不变量：
--   1. 订单态只由领域投影得出：行只经订单阶段唯一入口（业务行锁之后、同事务先占行再投影）与
--      `auction-cli consignment refresh-order-heads` 写入。本迁移不回填、不在 SQL 里重算订单态；
--      没有持久行的合同由读侧回退到逐份投影处理，并可由该命令补齐。
--   2. `order_state` 是领域订单态的 8 值闭集；`projection_version` 不小于 1。读侧只信任等于程序当前
--      投影口径版本的行，口径升级后旧行不再被信任，直到重算。
--   3. 行不可删除、不可清空，`contract_id` 不可改；运行账号只有 `SELECT`、`INSERT` 与
--      `order_state`、`projection_version` 两列的列级 `UPDATE`，没有 `DELETE`、`TRUNCATE`、整表 `UPDATE`。
--   4. 持久行只是读侧的候选入口，不决定金额、资格、幂等、锁、会话或审计；页内订单仍即时投影，
--      与请求的订单态不一致时读侧失败关闭。
--
-- 等级：breaking。旧程序不写这张表：若旧程序在新库上运行，订单阶段变化不会更新持久行，回到新程序后会按
-- 过期的持久行筛选（页内不一致失败关闭，不在页内的过期行会让筛选漏掉订单）。须与同版程序一起切换；
-- 旧程序在新库上运行过之后，先执行 `auction-cli consignment refresh-order-heads` 重算。

CREATE TABLE public.consignment_order_heads (
    contract_id uuid NOT NULL CONSTRAINT consignment_order_heads_pk PRIMARY KEY
        CONSTRAINT consignment_order_heads_contract_fk
        REFERENCES public.consignment_contracts(contract_id) ON DELETE RESTRICT,
    order_state text NOT NULL,
    projection_version smallint NOT NULL,
    CONSTRAINT consignment_order_heads_state_ck CHECK (order_state IN (
        'awaiting_payment', 'awaiting_handoff', 'awaiting_payout', 'refunding',
        'withdrawing', 'completed', 'cancelled', 'reconcile'
    )),
    CONSTRAINT consignment_order_heads_projection_version_ck CHECK (projection_version >= 1)
);
CREATE INDEX consignment_order_heads_state_idx
    ON public.consignment_order_heads (order_state, projection_version);

-- 合同身份不可改：运行账号在权限层已无该列的 UPDATE，这里连维护账号的普通 SQL 也拒绝。
CREATE FUNCTION public.guard_consignment_order_head_000156()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $function$
BEGIN
    IF NEW.contract_id IS DISTINCT FROM OLD.contract_id THEN
        RAISE EXCEPTION '订单持久行的合同不可修改'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_order_heads_contract_immutable';
    END IF;
    RETURN NEW;
END
$function$;
REVOKE ALL ON FUNCTION public.guard_consignment_order_head_000156() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.guard_consignment_order_head_000156() TO auction_runtime;

CREATE TRIGGER consignment_order_heads_identity_guard
BEFORE UPDATE ON public.consignment_order_heads
FOR EACH ROW EXECUTE FUNCTION public.guard_consignment_order_head_000156();
CREATE TRIGGER consignment_order_heads_no_delete
BEFORE DELETE ON public.consignment_order_heads
FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER consignment_order_heads_no_truncate
BEFORE TRUNCATE ON public.consignment_order_heads
FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();

-- 授权入口：改名 + 新包装（授权矩阵不复制，只在新包装里追加本表）。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000155;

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

    -- pg_restore --no-privileges 会把函数 ACL 还原为默认 PUBLIC EXECUTE；每次入口执行都重新收口。
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000155() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000155() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000155();

    -- 订单持久行：统一撤权后恢复 SELECT，授 INSERT 与两列的列级 UPDATE（入口的占行 upsert 与写投影态）；
    -- 不授 DELETE、TRUNCATE、整表 UPDATE。
    REVOKE ALL ON TABLE public.consignment_order_heads FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.consignment_order_heads TO auction_runtime;
    GRANT UPDATE (order_state, projection_version)
        ON TABLE public.consignment_order_heads TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000155() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000155() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000155() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (156, 'breaking');
