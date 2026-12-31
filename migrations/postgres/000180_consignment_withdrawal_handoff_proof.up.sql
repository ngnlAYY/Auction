-- 撤回寄还件的确领证明（owner：auction-storage 的寄售代管）。
--
-- 目的：撤回合同把装备寄还卖家，卖家领取后应写确领证明、position 记为已交付、释放实物占用并关闭挂单。
-- 挂单、position、代管事件、交接边与命令回执的守卫此前已支持这条边，只有确领证明的绑定守卫
-- c6_guard_handoff_proof（现行定义见 000136）只认成交合同的两种原件义务。
--
-- 保护的不变量：确领证明只绑定原件义务——main 的 winner_equipment_cod、isekai 的
-- winner_equipment_handoff，以及撤回合同的 withdrawn_return。卖款、退款与载体付款义务仍被拒绝。
--
-- 只替换该触发器函数的判定；CREATE OR REPLACE 保留原属主与执行权限，不改表、索引与授权。
-- 等级：breaking（修改既有触发器的判定）。

CREATE OR REPLACE FUNCTION public.c6_guard_handoff_proof() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    -- 原件确领只对 main 的 WinnerEquipmentCod、isekai 的 WinnerEquipmentHandoff 与撤回合同的
    -- WithdrawnReturn 成立。
    IF NOT EXISTS (
        SELECT 1 FROM public.settlement_obligations AS obligation
        WHERE obligation.id = NEW.obligation_id
          AND obligation.contract_id = NEW.contract_id
          AND (obligation.obligation_kind IN ('winner_equipment_cod', 'winner_equipment_handoff')
               OR (obligation.obligation_kind = 'withdrawn_return'
                   AND obligation.contract_kind = 'withdrawal'))
    ) THEN
        RAISE EXCEPTION '确领证明只能绑定原件义务'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_handoff_proof_obligation_kind';
    END IF;
    RETURN NEW;
END
$function$;

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (180, 'breaking');
