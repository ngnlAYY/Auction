-- Q02：追加额度对在途拍卖 COD 的收款预留事实（owner：auction-storage 的资金对账 settlement/funding；
-- 规则见 docs/contracts/database.md 的“资金预览的阻断类别、预留与提示”）。
--
-- 目的：已有 strict_cash 账户追加额度（funds reconcile 的 add_funds 模式）时，已外发未入账的拍卖 COD 不再阻断，
-- 改为逐笔按面额从观察现金中预留，并与新的 kind='reconciliation' 来源同事务写下“该来源已为这笔付款预留”
-- 的事实。COD 实收准入的边界只对有这条事实的 (来源, 付款, 投递, 寄出时刻, 面额) 放行，其余付款仍按
-- “寄出时刻必须晚于最近一次 opening 来源”拒绝。
--
-- 不变量：
--   2、6. 放行只凭持久事实逐笔判定：行必须指向同 UID 的 reconciliation 来源、拍卖付款义务（非寄售）及其
--        当前派发，面额等于义务 amount + carrier_credit 且等于冻结载荷的 cod，寄出时刻等于投递当前
--        sending_at 且不晚于来源建立时刻，付款尚未入账（插入守卫，失败关闭）。
--   3、8. 只追加：行触发器拒绝 UPDATE/DELETE，语句触发器拒绝 TRUNCATE；与来源、分录、命令账本同事务写入。
--   9.    本表不是缓存：缺行只会让实收被边界拒绝（失败关闭），不会放宽任何判定。
--
-- 兼容等级 compatible：纯新增一张表、它自身的守卫函数与触发器，不改任何既有表、约束、触发器与闭集；授权
-- 入口只按改名包装链追加本表与新函数的授权。旧程序在新库上不读不写本表：对已被预留的在途 COD，旧程序的
-- 实收准入仍以最近一次来源为边界拒绝入账（失败关闭、无重复计入），升回新程序后照常入账。

CREATE TABLE public.settlement_funding_collection_reserves (
    source_id uuid NOT NULL,
    uid text NOT NULL,
    payment_obligation_id uuid NOT NULL,
    delivery_id uuid NOT NULL,
    sending_at timestamptz NOT NULL,
    face_amount bigint NOT NULL,
    CONSTRAINT settlement_funding_collection_reserves_pkey
        PRIMARY KEY (source_id, payment_obligation_id),
    CONSTRAINT settlement_funding_collection_reserves_source_fkey
        FOREIGN KEY (uid, source_id)
        REFERENCES public.settlement_funding_sources (uid, id) ON DELETE RESTRICT,
    CONSTRAINT settlement_funding_collection_reserves_payment_fkey
        FOREIGN KEY (payment_obligation_id)
        REFERENCES public.settlement_obligations (id) ON DELETE RESTRICT,
    CONSTRAINT settlement_funding_collection_reserves_delivery_fkey
        FOREIGN KEY (delivery_id) REFERENCES public.deliveries (id) ON DELETE RESTRICT,
    CONSTRAINT settlement_funding_collection_reserves_face_check CHECK (face_amount > 0),
    CONSTRAINT settlement_funding_collection_reserves_time_check CHECK (isfinite(sending_at))
);

CREATE INDEX settlement_funding_collection_reserves_payment_idx
    ON public.settlement_funding_collection_reserves (payment_obligation_id);

-- 插入守卫：只读既有表，不给它们加任何触发器。运行账号对这些表都有 SELECT，函数按调用者权限执行。
CREATE FUNCTION public.guard_settlement_funding_collection_reserve_000176() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
DECLARE
    source_created_at timestamptz;
BEGIN
    SELECT source.created_at INTO source_created_at
    FROM public.settlement_funding_sources AS source
    WHERE source.id = NEW.source_id AND source.uid = NEW.uid AND source.kind = 'reconciliation';
    IF NOT FOUND THEN
        RAISE EXCEPTION '收款预留只能挂在同 UID 的 reconciliation 来源上'
            USING ERRCODE = '23514', CONSTRAINT = 'funding_collection_reserve_source';
    END IF;
    IF NEW.sending_at > source_created_at THEN
        RAISE EXCEPTION '收款预留只覆盖不晚于来源建立时刻寄出的付款邮件'
            USING ERRCODE = '23514', CONSTRAINT = 'funding_collection_reserve_time';
    END IF;
    IF NOT EXISTS (
        SELECT 1
        FROM public.settlement_obligations AS payment
        JOIN public.settlement_obligation_fulfillments AS fulfillment
          ON fulfillment.obligation_id = payment.id
        JOIN public.deliveries AS delivery ON delivery.id = fulfillment.delivery_id
        WHERE payment.id = NEW.payment_obligation_id
          AND payment.obligation_kind IN ('winner_equipment_cod', 'winner_payment_carrier_cod')
          AND payment.lot_id IS NOT NULL
          AND payment.contract_id IS NULL
          AND payment.amount + payment.carrier_credit = NEW.face_amount
          AND fulfillment.execution_state <> 'satisfied'
          AND delivery.id = NEW.delivery_id
          AND delivery.origin_kind = 'settlement'
          AND delivery.origin_id = payment.id::text
          AND delivery.sending_at = NEW.sending_at
          AND delivery.payload -> 'cod' = to_jsonb(NEW.face_amount)
    ) THEN
        RAISE EXCEPTION '收款预留必须与拍卖付款义务的当前派发、寄出时刻与 COD 面额一致'
            USING ERRCODE = '23514', CONSTRAINT = 'funding_collection_reserve_payment';
    END IF;
    IF EXISTS (
        SELECT 1 FROM public.settlement_funding_receipts AS receipt
        WHERE receipt.payment_obligation_id = NEW.payment_obligation_id
    ) OR EXISTS (
        SELECT 1 FROM public.settlement_funding_lots AS funded
        WHERE funded.payment_obligation_id = NEW.payment_obligation_id
    ) THEN
        RAISE EXCEPTION '已入账的付款不需要也不得再登记收款预留'
            USING ERRCODE = '23514', CONSTRAINT = 'funding_collection_reserve_unbooked';
    END IF;
    RETURN NEW;
END
$function$;

CREATE TRIGGER settlement_funding_collection_reserves_guard_000176
BEFORE INSERT ON public.settlement_funding_collection_reserves
FOR EACH ROW EXECUTE FUNCTION public.guard_settlement_funding_collection_reserve_000176();
CREATE TRIGGER settlement_funding_collection_reserves_append_only_000176
BEFORE UPDATE OR DELETE ON public.settlement_funding_collection_reserves
FOR EACH ROW EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();
CREATE TRIGGER settlement_funding_collection_reserves_no_truncate_000176
BEFORE TRUNCATE ON public.settlement_funding_collection_reserves
FOR EACH STATEMENT EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();

-- 最小权限入口包装：沿用改名包装链（前驱以最近一次定义它的迁移为后缀），只追加本表与新守卫函数的授权。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000175;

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
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000175() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000175() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000175();

    -- 收款预留事实只追加：运行账号仅查询与插入（SELECT 不得收回，备份以运行账号执行 pg_dump）。
    REVOKE ALL ON TABLE public.settlement_funding_collection_reserves FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.settlement_funding_collection_reserves TO auction_runtime;
    -- 插入守卫触发器函数：运行账号可执行、PUBLIC 不可执行。
    REVOKE ALL ON FUNCTION public.guard_settlement_funding_collection_reserve_000176() FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION public.guard_settlement_funding_collection_reserve_000176()
        TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000175() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000175() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000175() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (176, 'compatible');
