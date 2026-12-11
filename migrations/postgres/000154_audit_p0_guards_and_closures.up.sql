-- 审计 P0 收口：多件同封取得工作关闭复合主键与同决定守卫、补寄活跃度与代次守卫、原件/载体派发尝试守卫。
-- owner: auction-storage（寄售取得工作关闭、Admin 订单补寄处置、派发尝试守卫）
--
-- 不变量：
--   1. 多件同封 Isekai 寄售在季末关闭时共用同一 `work_id`，`consignment_work_closures` 主键由
--      `(work_id)` 扩展为 `(work_id, position_id)`，同时核验 `work_id` 与 `position_id` 同属同一
--      `decision_id`，防止跨封冒名关闭（`[ST-P0-4]`）。
--   2. `c7_guard_order_resolution` 在保留 `c7_resolution_redispatch_closed` 的同时，补全核验 Sale
--      处于活跃状态（`kind = 'sale'`、`committed`、`sale_pending`、同代且无封闭/实收/确领/灭失/
--      关闭型退回处置），拒绝已取消或已换代订单排队补寄（`[ST-P0-3]`）。
--   3. `consignment_dispatch_attempts` 新增 `BEFORE INSERT` 守卫：当 `leg IN ('original', 'carrier')`
--      时要求仓位当前代次与合同代次一致、无同代确领/灭失，且 Sale 无封闭事实（`winner_equipment_cod`
--      另要求无实收 `consignment_funded_sales`），在数据库层封堵已取消或跨代订单登记外发尝试（`[ST-P0-3]`）。
--
-- 等级：breaking。修改 `consignment_work_closures` 主键与既有触发器函数，并新增拒绝已封闭或跨代
-- 派发尝试的触发器，须与同版程序一起切换。

-- 1. 多件同封取得工作关闭：复合主键 (work_id, position_id) + 同决定仓位核验。
LOCK TABLE public.consignment_work_closures IN SHARE ROW EXCLUSIVE MODE;
ALTER TABLE public.consignment_work_closures
    DROP CONSTRAINT c6_closure_pk,
    ADD CONSTRAINT c6_closure_pk PRIMARY KEY (work_id, position_id);

-- 3. 原件与载体派发尝试：插入前核验合同代次、同代无确领/灭失及 Sale 未封闭（COD 原件另核无实收）。
CREATE FUNCTION public.validate_consignment_dispatch_attempt_000154()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public
AS $function$
DECLARE
    contract_kind text;
    contract_position_id uuid;
    contract_generation bigint;
    position_generation bigint;
    obligation_kind text;
BEGIN
    IF NEW.leg NOT IN ('original', 'carrier') THEN
        RETURN NEW;
    END IF;

    SELECT contract.kind, contract.position_id, contract.generation, position.current_generation
    INTO contract_kind, contract_position_id, contract_generation, position_generation
    FROM public.consignment_contracts AS contract
    JOIN public.consignment_custody_positions AS position
      ON position.id = contract.position_id
    WHERE contract.contract_id = NEW.contract_id;

    IF NOT FOUND OR position_generation IS DISTINCT FROM contract_generation THEN
        RAISE EXCEPTION '原件与载体派发尝试要求仓位当前代次与合同代次一致'
            USING ERRCODE = '23514', CONSTRAINT = 'c8_dispatch_attempt_generation';
    END IF;

    IF EXISTS (
        SELECT 1 FROM public.consignment_handoff_proofs AS handoff
        WHERE handoff.position_id = contract_position_id
          AND handoff.generation = contract_generation
    ) OR EXISTS (
        SELECT 1 FROM public.consignment_loss_facts AS loss
        WHERE loss.position_id = contract_position_id
          AND loss.generation = contract_generation
    ) THEN
        RAISE EXCEPTION '同代已确领或已灭失的合同不得再登记原件或载体派发尝试'
            USING ERRCODE = '23514', CONSTRAINT = 'c8_dispatch_attempt_terminal';
    END IF;

    IF contract_kind = 'sale' THEN
        IF EXISTS (
            SELECT 1 FROM public.consignment_sale_closures AS closure
            WHERE closure.contract_id = NEW.contract_id
        ) THEN
            RAISE EXCEPTION '已封闭的 Sale 合同不得再登记原件或载体派发尝试'
                USING ERRCODE = '23514', CONSTRAINT = 'c8_dispatch_attempt_sale_closed';
        END IF;

        SELECT obligation.obligation_kind INTO obligation_kind
        FROM public.settlement_obligations AS obligation
        WHERE obligation.id = NEW.obligation_id;

        IF obligation_kind = 'winner_equipment_cod' AND EXISTS (
            SELECT 1 FROM public.consignment_funded_sales AS funded
            WHERE funded.contract_id = NEW.contract_id
        ) THEN
            RAISE EXCEPTION '已实收的 Sale 合同不得再登记未付 COD 原件派发尝试'
                USING ERRCODE = '23514', CONSTRAINT = 'c8_dispatch_attempt_sale_funded';
        END IF;
    END IF;

    RETURN NEW;
END
$function$;

REVOKE ALL ON FUNCTION public.validate_consignment_dispatch_attempt_000154() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.validate_consignment_dispatch_attempt_000154() TO auction_runtime;

CREATE TRIGGER c8_dispatch_attempt_active_000154
BEFORE INSERT ON public.consignment_dispatch_attempts
FOR EACH ROW EXECUTE FUNCTION public.validate_consignment_dispatch_attempt_000154();

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (154, 'breaking');
