-- 审计收口：把 000115/000122/000136/000145 只在部分写入路径成立的跨行关系补成数据库层约束。
-- owner: auction-storage（资金返还、运行账号授权、寄售资金/处罚、恢复归属）
--
-- 不变量：
--   1. `settlement_funding_returns` 的退件案件、Take 投递与 `returned_delivery` 来源必须引用同一份
--      `settlement_return_takes` 证明，且来源键就是原派发；独立外键只能证明各自存在。
--   2. 运行账号授权入口在 000122 的全局默认 ACL 撤销之外，逐 creator 撤销 `public` schema 级
--      `PUBLIC` 默认 ACL；schema 级授予会叠加在全局默认之上。
--   3. `consignment_opening_slice_uses` 只能消费与实收同 UID 的 opening 份额；份额与收据的
--      `receipt_key_id` 绑定本身不比较 UID。
--   4. 寄售合同分配的 `collected_payment` 发行必须来自同一合同的 COD 收据，不能用另一合同的
--      收据把资金发行到本合同的分配。
--   5. 处罚构成项与触发事实必须属于处罚的买家、拒收周期与规则种类，不能拿他人或别类返回事实凑数。
--   6. 付款履约在闭账恢复之后才转为 `failed(recovery_reclaimed|recovery_cancelled)` 时，提交前
--      重跑 000123 的 Send/退件唯一归属，避免已闭账恢复被迟到的履约状态破坏。
--
-- 等级：breaking。新增会拒绝旧程序可能写入的跨行不一致事实与更窄的默认 ACL，须与同版程序一起切换。

-- 1. 资金返还必须绑定同一份退件领回证明与对应原派发的 returned_delivery 来源。
CREATE FUNCTION public.validate_settlement_funding_return_binding_000153()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public
AS $function$
DECLARE
    take_original_delivery_id uuid;
    take_delivery_id uuid;
    source_kind text;
    source_key uuid;
BEGIN
    SELECT take.original_delivery_id, take.take_delivery_id
    INTO take_original_delivery_id, take_delivery_id
    FROM public.settlement_return_takes AS take
    WHERE take.return_mail_id = NEW.return_mail_id;
    IF NOT FOUND
       OR take_original_delivery_id IS DISTINCT FROM NEW.delivery_id
       OR take_delivery_id IS DISTINCT FROM NEW.take_delivery_id THEN
        RAISE EXCEPTION '资金返还必须绑定同一案件的精确领回证明与原派发'
            USING ERRCODE = '23514';
    END IF;

    SELECT source.kind, source.source_key
    INTO source_kind, source_key
    FROM public.settlement_funding_sources AS source
    WHERE source.id = NEW.source_id;
    IF NOT FOUND
       OR source_kind IS DISTINCT FROM 'returned_delivery'
       OR source_key IS DISTINCT FROM NEW.delivery_id THEN
        RAISE EXCEPTION '资金返还来源必须是该原派发的 returned_delivery 来源'
            USING ERRCODE = '23514';
    END IF;
    RETURN NULL;
END
$function$;
REVOKE ALL ON FUNCTION public.validate_settlement_funding_return_binding_000153()
    FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.validate_settlement_funding_return_binding_000153()
    TO auction_runtime;

CREATE CONSTRAINT TRIGGER settlement_funding_returns_attribution_000153
AFTER INSERT ON public.settlement_funding_returns
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.validate_settlement_funding_return_binding_000153();

-- 2. 运行账号入口：补撤 public schema 级 PUBLIC 默认 ACL（000122 只撤了全局默认）。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000143;

CREATE FUNCTION public.apply_auction_runtime_privileges()
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $function$
DECLARE
    function_owner oid;
    creator record;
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
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000143() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000143() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000143();

    -- schema 级默认 ACL 会叠加在全局默认之上：逐 creator 撤销 PUBLIC 的 schema 级默认写面。
    FOR creator IN
        SELECT role.oid, role.rolname
        FROM pg_catalog.pg_roles AS role
        WHERE NOT role.rolsuper
          AND role.rolname <> 'pg_database_owner'
          AND pg_catalog.has_schema_privilege(role.oid, 'public', 'CREATE')
        ORDER BY role.oid
    LOOP
        IF creator.oid <> function_owner
           AND NOT pg_catalog.pg_has_role(function_owner, creator.oid, 'MEMBER') THEN
            RAISE EXCEPTION '迁移 owner 不能为 public object creator % 撤销 schema 级默认 ACL',
                creator.rolname
                USING ERRCODE = '42501';
        END IF;
        EXECUTE format(
            'ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA public REVOKE ALL ON TABLES FROM PUBLIC',
            creator.rolname
        );
        EXECUTE format(
            'ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA public REVOKE ALL ON SEQUENCES FROM PUBLIC',
            creator.rolname
        );
    END LOOP;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000143() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000143() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000143() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

-- 3. opening 份额消费必须与实收同 UID。
CREATE FUNCTION public.validate_consignment_slice_use_uid_000153()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public
AS $function$
DECLARE
    receipt_uid text;
    slice_uid text;
BEGIN
    SELECT receipt.uid, slice.uid
    INTO receipt_uid, slice_uid
    FROM public.consignment_cod_receipts AS receipt
    JOIN public.consignment_opening_slices AS slice ON slice.id = NEW.slice_id
    WHERE receipt.source_id = NEW.receipt_source_id;
    IF NOT FOUND OR receipt_uid IS DISTINCT FROM slice_uid THEN
        RAISE EXCEPTION 'opening 份额只能被同 UID 的实收消费'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_slice_use_uid';
    END IF;
    RETURN NEW;
END
$function$;
REVOKE ALL ON FUNCTION public.validate_consignment_slice_use_uid_000153() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.validate_consignment_slice_use_uid_000153()
    TO auction_runtime;

CREATE TRIGGER consignment_opening_slice_uses_uid_000153
BEFORE INSERT ON public.consignment_opening_slice_uses
FOR EACH ROW EXECUTE FUNCTION public.validate_consignment_slice_use_uid_000153();

-- 4. 寄售合同分配的 collected_payment 发行必须来自同一合同的 COD 收据。
CREATE OR REPLACE FUNCTION public.enforce_settlement_funding_issue_limit_000120()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $function$
DECLARE
    source_uid text;
    source_kind text;
    source_key uuid;
    source_amount bigint;
    source_proof_digest bytea;
    counted_source uuid;
BEGIN
    IF NEW.kind NOT IN ('issue', 'return') THEN
        RETURN NEW;
    END IF;
    SELECT source.uid, source.kind, source.source_key, source.amount, source.proof_digest
    INTO source_uid, source_kind, source_key, source_amount, source_proof_digest
    FROM public.settlement_funding_sources AS source
    WHERE source.id = NEW.source_id
    FOR UPDATE;
    IF NOT FOUND OR source_uid IS DISTINCT FROM NEW.uid THEN
        RAISE EXCEPTION '资金分录来源不存在或 UID 不匹配'
            USING ERRCODE = '23514';
    END IF;
    IF NEW.kind = 'issue'
       AND source_kind NOT IN ('reconciliation', 'collected_payment')
       AND NOT (
           (source_kind = 'record_carrier'
            AND NEW.amount = 1
            AND (public.settlement_record_carrier_source_valid_000120(NEW.source_id, true)
                 OR public.settlement_record_carrier_consignment_valid_000136(
                        NEW.source_id, NEW.credit_id)))
           OR (source_kind = 'record_opening'
               AND NEW.command_id = source_key
               AND NEW.proof_digest = source_proof_digest
               AND public.settlement_record_opening_credit_valid_000120(NEW.uid, NEW.credit_id))
           OR (
               source_kind IN (
                   'record_internal_purchase',
                   'record_operator_equipment_loss',
                   'record_compensation'
               )
               AND NEW.proof_digest = source_proof_digest
               AND public.settlement_record_only_source_valid_000120(
                   NEW.source_id, NEW.credit_id, true
               )
           )
       ) THEN
        RAISE EXCEPTION 'issue 来源必须匹配冻结结算与 record_only 责任事实'
            USING ERRCODE = '23514';
    END IF;
    -- 000136 新增：寄售合同分配只接受绑定了收据的付款 source 或 record_carrier 的发行；
    -- 000153 追加：收据必须属于目标分配所在的寄售合同。
    IF NEW.kind = 'issue' AND EXISTS (
        SELECT 1 FROM public.settlement_funding_allocations AS credit
        WHERE credit.id = NEW.credit_id AND credit.consignment_contract_id IS NOT NULL
    ) AND NOT (
        (source_kind = 'collected_payment' AND EXISTS (
            SELECT 1
            FROM public.consignment_cod_receipts AS receipt
            JOIN public.settlement_funding_allocations AS credit
              ON credit.id = NEW.credit_id
            WHERE receipt.source_id = NEW.source_id
              AND receipt.new_issue = source_amount
              AND receipt.contract_id = credit.consignment_contract_id))
        OR source_kind = 'record_carrier'
    ) THEN
        RAISE EXCEPTION '寄售合同分配只能由同一合同收据的付款来源发行'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_issue_cross_source';
    END IF;
    IF NEW.kind = 'return' THEN
        IF source_kind <> 'returned_delivery' OR NEW.amount <> source_amount
           OR EXISTS (
               SELECT 1 FROM public.settlement_funding_entries AS entry
               WHERE entry.source_id = NEW.source_id
           ) THEN
            RAISE EXCEPTION 'returned_delivery 来源必须唯一发行一笔完整 return'
                USING ERRCODE = '23514';
        END IF;
    END IF;
    UPDATE public.settlement_funding_sources AS source
    SET issued_amount = source.issued_amount + NEW.amount
    WHERE source.id = NEW.source_id
      AND source.uid = NEW.uid
      AND source.issued_amount::numeric + NEW.amount::numeric <= source.amount::numeric
    RETURNING source.id INTO counted_source;
    IF counted_source IS NULL THEN
        RAISE EXCEPTION '资金来源分录超过冻结额度'
            USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END
$function$;
-- 5. 处罚构成项与触发事实绑定处罚的买家、周期与规则种类。
CREATE OR REPLACE FUNCTION public.c6_check_sanction_members() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
DECLARE
    checked uuid;
    required smallint;
    present integer;
BEGIN
    IF TG_TABLE_NAME = 'consignment_sanctions' THEN
        checked := NEW.id;
    ELSE
        checked := NEW.sanction_id;
    END IF;
    SELECT sanction.threshold INTO required
    FROM public.consignment_sanctions AS sanction WHERE sanction.id = checked;
    SELECT count(*) INTO present
    FROM public.consignment_sanction_members AS member WHERE member.sanction_id = checked;
    -- 处罚、恰 threshold 个构成项、唯一账号工作在 COMMIT 前整体成形（触发返回事实必为构成项之一）；
    -- 每个构成项还必须属于处罚的买家与周期，且事实种类与规则一致。
    IF required IS NULL OR present <> required
       OR NOT EXISTS (
           SELECT 1 FROM public.consignment_sanctions AS sanction
           JOIN public.consignment_sanction_members AS member
             ON member.sanction_id = sanction.id
            AND member.return_fact_id = sanction.trigger_return_fact_id
           WHERE sanction.id = checked)
       OR NOT EXISTS (
           SELECT 1 FROM public.consignment_account_work AS work WHERE work.sanction_id = checked)
       OR EXISTS (
           SELECT 1
           FROM public.consignment_sanctions AS sanction
           JOIN public.consignment_sanction_members AS member
             ON member.sanction_id = sanction.id
           JOIN public.consignment_return_facts AS fact
             ON fact.return_fact_id = member.return_fact_id
           WHERE sanction.id = checked
             AND (fact.buyer_user_id IS DISTINCT FROM sanction.buyer_user_id
                  OR fact.cycle_id IS DISTINCT FROM sanction.cycle_id
                  OR NOT (
                      (sanction.rule = 'main_cod_returns'
                          AND fact.kind = 'main_cod_return')
                      OR (sanction.rule = 'isekai_unpaid_carrier_returns'
                          AND fact.kind = 'isekai_unpaid_carrier_return')
                  ))) THEN
        RAISE EXCEPTION '处罚必须同事务带齐构成项与唯一账号工作，且构成项属于同一买家、周期与规则'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_sanction_shape';
    END IF;
    RETURN NULL;
END
$function$;

-- 6. 付款履约在闭账恢复之后转为 recovery 失败码时，提交前重跑 Send/退件唯一归属。
CREATE FUNCTION public.validate_recovery_return_attribution_on_payment_failure_000153()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public
AS $function$
DECLARE
    checked_recovery_id uuid;
BEGIN
    IF NEW.execution_state IS DISTINCT FROM 'failed'
       OR NEW.last_error_code IS NULL
       OR NEW.last_error_code NOT IN ('recovery_reclaimed', 'recovery_cancelled') THEN
        RETURN NULL;
    END IF;
    IF TG_OP = 'UPDATE'
       AND OLD.execution_state IS NOT DISTINCT FROM NEW.execution_state
       AND OLD.last_error_code IS NOT DISTINCT FROM NEW.last_error_code THEN
        RETURN NULL;
    END IF;

    FOR checked_recovery_id IN
        SELECT recovery.id
        FROM public.settlement_recoveries AS recovery
        WHERE recovery.payment_obligation_id = NEW.obligation_id
          AND recovery.resolution IN ('reclaimed', 'cancelled')
        ORDER BY recovery.id
    LOOP
        IF NOT public.recovery_payment_return_attributable_000123(checked_recovery_id) THEN
            RAISE EXCEPTION '闭账恢复的 Send/退件归属在付款履约失败时不能唯一成立；须人工核对'
                USING ERRCODE = '23514';
        END IF;
    END LOOP;
    RETURN NULL;
END
$function$;
REVOKE ALL ON FUNCTION public.validate_recovery_return_attribution_on_payment_failure_000153()
    FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.validate_recovery_return_attribution_on_payment_failure_000153()
    TO auction_runtime;

CREATE CONSTRAINT TRIGGER settlement_obligation_fulfillments_recovery_attribution_000153
AFTER INSERT OR UPDATE OF execution_state, last_error_code
ON public.settlement_obligation_fulfillments
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION public.validate_recovery_return_attribution_on_payment_failure_000153();

-- 7. 强制清退同件旧挂单：命令在同一事务写入系统关闭/到期事件后，允许以 `cancelled`
--    退休该挂单仍在等待寄件的预约。系统事件证明关闭是强制的，不是卖家取消。
--    强制终止命令（409）与成功 register/apply_lookup 都适用，因此系统事件分支不受
--    `result_status/result_code` 成功回执限制；000134 的全部正常分支仍保留该限制。
CREATE OR REPLACE FUNCTION public.c4_reservation_retirement_command_ok(
    p_reservation_id uuid,
    p_listing_id uuid,
    p_state text,
    p_reason text,
    p_command_id uuid
) RETURNS boolean
LANGUAGE sql SET search_path = pg_catalog
AS $function$
    SELECT EXISTS (
        SELECT 1
        FROM public.consignment_commands AS command_row
        WHERE command_row.command_id = p_command_id
          AND command_row.xmin = pg_current_xact_id()::xid
          AND (
              (command_row.result_status < 400
               AND command_row.result_code = 'ok'
               AND (
                   (p_state = 'retired'
                    AND p_reason IN ('expired', 'identity_lost', 'service_disabled')
                    AND command_row.operation = 'expire_reservation'
                    AND command_row.target_kind = 'reservation'
                    AND command_row.target_id = p_reservation_id
                    AND command_row.result_body->>'disposition' = 'reservation_retired'
                    AND command_row.result_body->>'reservation_id' = p_reservation_id::text)
                   OR (p_state = 'retired' AND p_reason = 'cancelled'
                       AND (
                           (command_row.schema_version = 2
                            AND command_row.operation = 'withdraw'
                            AND command_row.target_kind = 'listing'
                            AND command_row.target_id = p_listing_id
                            AND command_row.result_body->>'disposition' IN (
                                'withdrawal_requested', 'closed')
                            AND command_row.result_body->>'listing_id' = p_listing_id::text)
                           OR (command_row.schema_version = 1
                               AND command_row.operation = 'withdraw'
                               AND command_row.listing_id = p_listing_id
                               AND command_row.result_body->>'disposition' = 'closed'
                               AND command_row.result_body->>'listing_id' = p_listing_id::text)
                       ))
                   OR (p_state = 'retired' AND p_reason = 'cancelled'
                       AND (
                           (command_row.schema_version = 2
                            AND command_row.operation = 'admin_delist'
                            AND command_row.target_kind = 'listing'
                            AND command_row.target_id = p_listing_id
                            AND command_row.result_body->>'disposition' IN ('closed', 'hold_set')
                            AND command_row.result_body->>'listing_id' = p_listing_id::text)
                           OR (command_row.schema_version = 1
                               AND command_row.operation = 'admin_delist'
                               AND command_row.listing_id = p_listing_id
                               AND command_row.result_body->>'disposition' = 'closed'
                               AND command_row.result_body->>'listing_id' = p_listing_id::text)
                       ))
                   OR (p_state = 'retired' AND p_reason IN ('identity_lost', 'service_disabled')
                       AND (
                           (command_row.schema_version = 2
                            AND command_row.operation = 'admin_delist'
                            AND command_row.target_kind = 'listing'
                            AND command_row.target_id = p_listing_id
                            AND command_row.result_body->>'disposition' IN ('closed', 'hold_set')
                            AND command_row.result_body->>'listing_id' = p_listing_id::text)
                           OR (command_row.schema_version = 1
                               AND command_row.operation = 'admin_delist'
                               AND command_row.listing_id = p_listing_id
                               AND command_row.result_body->>'disposition' = 'closed'
                               AND command_row.result_body->>'listing_id' = p_listing_id::text)
                       ))
                   OR (p_state = 'retired' AND p_reason = 'reissued'
                       AND command_row.operation = 'issue_reservation'
                       AND command_row.target_kind = 'listing'
                       AND command_row.target_id = p_listing_id
                       AND command_row.result_body->>'disposition' = 'reservation_issued'
                       AND command_row.result_body->>'listing_id' = p_listing_id::text)
                   OR (p_state = 'consumed'
                       AND ((command_row.operation = 'decide_envelope'
                             AND command_row.target_kind = 'mail_key'
                             AND command_row.result_body->>'disposition' = 'accepted')
                            OR (command_row.operation = 'release_quarantine'
                                AND command_row.target_kind = 'quarantine'
                                AND command_row.result_body->>'decision_kind' = 'accept')))
               ))
              OR (p_state = 'retired'
                  AND p_reason = 'cancelled'
                  AND EXISTS (
                      SELECT 1
                      FROM public.consignment_events AS event_row
                      WHERE event_row.command_id = p_command_id
                        AND event_row.listing_id = p_listing_id
                        AND event_row.actor_kind = 'system'
                        AND event_row.event_kind IN ('closed', 'expired')
                        AND event_row.to_state IN ('closed', 'expired')
                        AND event_row.reason_code IN (
                            'auction_lot_created', 'seller_ineligible',
                            'service_disabled', 'deposit_expired')))
          )
    )
$function$;

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (153, 'breaking');
