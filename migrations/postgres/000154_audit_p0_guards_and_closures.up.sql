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

CREATE OR REPLACE FUNCTION public.c6_guard_work_closure() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    -- 已起写的工作不可关闭：起写后只能核对，不能终结（不变量 4）。
    IF EXISTS (SELECT 1 FROM public.mail_disposition_write_starts AS start
               WHERE start.work_id = NEW.work_id) THEN
        RAISE EXCEPTION '已起写的取得工作不能关闭'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_closure_started_work';
    END IF;
    -- 关闭记录引用的取得工作与仓位必须属于同一最终决定，防止跨封冒名关闭（不变量 2、6）。
    IF NOT EXISTS (
        SELECT 1
        FROM public.mail_disposition_work AS work
        JOIN public.consignment_deposit_items AS item
          ON item.decision_id = work.decision_id
        JOIN public.consignment_custody_positions AS position
          ON position.item_id = item.id
        WHERE work.id = NEW.work_id
          AND work.action = 'take'
          AND position.id = NEW.position_id
    ) THEN
        RAISE EXCEPTION '取得工作关闭记录的工作与仓位必须属于同一决定'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_closure_position_match';
    END IF;
    RETURN NEW;
END
$function$;

-- 2. Admin 订单补寄处置前置：在保留已消费上一轮核验之外，补全 Sale 活跃、同代与未封闭校验。
CREATE OR REPLACE FUNCTION public.c7_guard_order_resolution() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NEW.action IN ('refund_returned', 'refund_lost', 'refund_season') THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_funded_sales AS funded
            WHERE funded.contract_id = NEW.contract_id AND funded.disposition = 'refund_converted'
        ) THEN
            RAISE EXCEPTION '退款类处置要求该合同已转换为买家退款'
                USING ERRCODE = '23514', CONSTRAINT = 'c7_resolution_refund_converted';
        END IF;
    ELSIF NEW.action = 'cancel_unpaid' THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_sale_closures AS closure
            WHERE closure.contract_id = NEW.contract_id AND closure.closure_kind = 'cancelled_unpaid'
              AND closure.basis_ref = 'unpaid-recovery:' || NEW.evidence_id::text
        ) THEN
            RAISE EXCEPTION '未付取消要求该合同已有同一处置的取消封闭事实'
                USING ERRCODE = '23514', CONSTRAINT = 'c7_resolution_cancel_closed';
        END IF;
    ELSIF NEW.action = 'retain_entitlement' THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_return_dispositions AS disposition
            JOIN public.consignment_funding_returns AS funding_return
              ON funding_return.consumption_id = disposition.consumption_id
             AND funding_return.contract_id = disposition.contract_id
            WHERE disposition.disposition_id = NEW.evidence_id
              AND disposition.contract_id = NEW.contract_id
              AND disposition.leg IN ('cash_refund', 'cash_payout')
        ) THEN
            RAISE EXCEPTION '权利保留要求现金腿退回处置已有资金回补'
                USING ERRCODE = '23514', CONSTRAINT = 'c7_resolution_retain_returned';
        END IF;
    ELSIF NEW.action = 'redispatch_original' THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_return_consumptions AS consumption
            WHERE consumption.intake_id = NEW.evidence_id
              AND consumption.contract_id = NEW.contract_id
              AND consumption.leg = 'original'
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_dispatch_rounds AS newer
                  WHERE newer.contract_id = consumption.contract_id
                    AND newer.obligation_id = consumption.obligation_id
                    AND newer.round > consumption.original_round)
        ) THEN
            RAISE EXCEPTION '补寄要求上一轮原件退件已消费封闭且尚无更新的轮'
                USING ERRCODE = '23514', CONSTRAINT = 'c7_resolution_redispatch_closed';
        END IF;
        IF NOT EXISTS (
            SELECT 1
            FROM public.consignment_contracts AS contract
            JOIN public.consignment_custody_positions AS position
              ON position.id = contract.position_id
            JOIN public.consignment_listings AS listing
              ON listing.id = contract.listing_id
            WHERE contract.contract_id = NEW.contract_id
              AND contract.kind = 'sale'
              AND position.current_generation = contract.generation
              AND position.state = 'committed'
              AND listing.state = 'sale_pending'
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_sale_closures AS closure
                  WHERE closure.contract_id = contract.contract_id)
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_funded_sales AS funded
                  WHERE funded.contract_id = contract.contract_id)
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_handoff_proofs AS handoff
                  WHERE handoff.position_id = contract.position_id
                    AND handoff.generation = contract.generation)
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_loss_facts AS loss
                  WHERE loss.position_id = contract.position_id
                    AND loss.generation = contract.generation)
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_return_dispositions AS disp
                  WHERE disp.contract_id = contract.contract_id
                    AND disp.leg = 'original'
                    AND disp.buyer_right IN (
                        'close_at_limit', 'terminate_unpaid', 'convert_to_refund',
                        'close_old_season'))
        ) THEN
            RAISE EXCEPTION '补寄要求 Sale 活跃、同代 committed/sale_pending 且无封闭、实收、确领、灭失或关闭型退回处置'
                USING ERRCODE = '23514', CONSTRAINT = 'c7_resolution_redispatch_active';
        END IF;
    END IF;
    RETURN NEW;
END
$function$;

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
