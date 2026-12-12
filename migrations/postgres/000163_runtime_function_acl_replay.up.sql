-- 函数级执行授权并入运行账号授权入口（owner：auction-storage 最小权限，见 docs/contracts/database.md 的
-- “数据库账号与权限”）。
--
-- 目的：迁移 000093、000123–000157 在授权入口之外，为 19 个函数单独写了 REVOKE … FROM PUBLIC 或
-- GRANT EXECUTE … TO auction_runtime。`backup restore` 以 `--no-owner --no-privileges` 恢复，dump 里没有
-- 任何 ACL，恢复后只靠 `apply_auction_runtime_privileges()` 重放；这些授权不在入口里，恢复后的函数回到
-- 默认 ACL（PUBLIC 可执行），比迁移得到的库宽，线上灾备恢复同样如此。本迁移把它们并入入口，恢复后的重放
-- 与 `db grants` 都会把函数 ACL 收回到与迁移得到的库一致。
--
-- 不变量：
--   - 授权定义只有入口一份：迁移得到的库，与 `--no-privileges` 恢复后重放入口的库，public 下函数、表、
--     视图、序列与列的 ACL 逐项相同（测试 `postgres_runtime_privileges_replay_rebuilds_every_migrated_acl`）。
--     以后的迁移若在入口之外写函数级 REVOKE/GRANT，必须在同一迁移里并入入口。
--   - 只收窄 PUBLIC：运行账号对下列触发器函数与 Worker 直接调用的 `signal_delivery_ready()` 保留 EXECUTE；
--     只由 owner 执行的三个函数维持 owner 独有；每个函数的目标 ACL 与原迁移执行后的最终 ACL 一致。
--
-- 兼容等级 compatible：按迁移链得到的库在入口重放前后 ACL 不变（只重复原迁移已建立的最终授权，入口改名包装不改
-- 任何表、列、触发器与函数体）；对恢复得到的库只收回 PUBLIC 的执行权，运行账号保留原有执行权，旧程序的
-- 读写与触发器行为不受影响。

-- 最小权限入口包装：沿用 000156/000157/000161 的改名包装链（前驱以定义它的迁移 000161 为后缀），只追加
-- 函数级授权，不重写完整授权列表。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000161;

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
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000161() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000161() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000161();

    -- 只由 owner 执行（000131、000138）：资金来源两个触发器函数与匿名挂单卖家名守卫。000138 原文只收回
    -- PUBLIC，运行账号本就没有直接授权；这里一并写出 auction_runtime，显式表达 owner 独有。
    REVOKE ALL ON FUNCTION public.enforce_settlement_funding_issue_limit_000120()
        FROM PUBLIC, auction_runtime;
    REVOKE ALL ON FUNCTION public.freeze_used_settlement_funding_source_amount_000131()
        FROM PUBLIC, auction_runtime;
    REVOKE ALL ON FUNCTION public.consignment_guard_listing_seller_name()
        FROM PUBLIC, auction_runtime;

    -- 前驱入口已授运行账号执行权的寄售守卫（000157）：再收回 PUBLIC。
    REVOKE ALL ON FUNCTION public.consignment_guard_offer() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.consignment_guard_listing_interaction() FROM PUBLIC;

    -- 运行账号可执行、PUBLIC 不可执行（000093、000123–000156）：投递唤醒、恢复退件归属判定与守卫触发器函数。
    REVOKE ALL ON FUNCTION public.signal_delivery_ready() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.signal_delivery_ready() TO auction_runtime;
    REVOKE ALL ON FUNCTION public.recovery_payment_return_attributable_000123(uuid) FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.recovery_payment_return_attributable_000123(uuid)
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.validate_recovery_return_attribution_after_append_000145()
        FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.validate_recovery_return_attribution_after_append_000145()
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.validate_settlement_obligation_prerequisite_000147() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.validate_settlement_obligation_prerequisite_000147()
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.validate_settlement_return_take_identity_000148() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.validate_settlement_return_take_identity_000148()
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.enforce_consignment_withdraw_owner_000152() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.enforce_consignment_withdraw_owner_000152() TO auction_runtime;
    REVOKE ALL ON FUNCTION public.validate_settlement_funding_return_binding_000153() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.validate_settlement_funding_return_binding_000153()
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.validate_consignment_slice_use_uid_000153() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.validate_consignment_slice_use_uid_000153() TO auction_runtime;
    REVOKE ALL ON FUNCTION public.validate_recovery_return_attribution_on_payment_failure_000153()
        FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.validate_recovery_return_attribution_on_payment_failure_000153()
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.validate_consignment_dispatch_attempt_000154() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.validate_consignment_dispatch_attempt_000154()
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.reject_append_only_ledger_mutation_000155() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.reject_append_only_ledger_mutation_000155() TO auction_runtime;
    REVOKE ALL ON FUNCTION public.reject_append_only_history_truncate_000155() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.reject_append_only_history_truncate_000155()
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.guard_credential_admin_commands_update_000155() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.guard_credential_admin_commands_update_000155()
        TO auction_runtime;
    REVOKE ALL ON FUNCTION public.guard_consignment_order_head_000156() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.guard_consignment_order_head_000156() TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000161() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000161() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000161() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (163, 'compatible');
