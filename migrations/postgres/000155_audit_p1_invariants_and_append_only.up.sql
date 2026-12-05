-- 审计 P1 收口：补齐 000123 Sent MID 归属判定、放行灭失证据异命令幂等复用回执，
-- 将 12 张只追加命令账本与资金事实表收口为运行账号只授 INSERT 且触发器拒绝改写/清空，
-- 并为全库其余缺失 `BEFORE TRUNCATE` 的只追加历史表与已冻结 `settlement_pools` 补齐语句级阻断。
-- owner: auction-storage（恢复归属、灭失证据命令账本、运行账号权限与只追加守卫）
--
-- 不变量：
--   1. `recovery_payment_return_attributable_000123` 保留原逐区间 `interval_counts` 计数规则，
--      并补齐 `sent_mid` 规则与在途 `in_flight` 守卫，与 `binding/predicate.rs` 1:1 对齐，
--      消除 `sent_mid` 成立后闭账提交被 `23514` 误拒的问题（`[ST-P1-9]`）。
--   2. `c7_check_command_loss_fact` 在 `record_position_loss_proof` 分支允许同事务新建或异
--      `command_id` 合法复用同 `position_id`、同 `proof_id` 且摘要一致的既有 `consignment_loss_proofs`
--      行；伪造 `proof_id` 或摘要不符仍被 `23514` 拒绝（`[ST-P1-18]`）。
--   3. 12 张只追加命令账本与资金事实表对 `auction_runtime` 撤销 `UPDATE, DELETE` 并补齐
--      `BEFORE UPDATE / DELETE`（逐行）与 `BEFORE TRUNCATE`（语句）阻断触发器；其中
--      `credential_admin_commands` 仅放行删除父凭据时的 `ON DELETE SET NULL` 动作（`[ST-P1-20]`）。
--   4. 全库其余只追加历史表（含 000086 的 `realtime_events` 等）与已冻结 `settlement_pools`
--      补齐语句级 `BEFORE TRUNCATE` 阻断触发器，防止对象 owner 执行 `TRUNCATE` 抹除历史（`[ST-P2-6]`）。
--
-- 等级：breaking。新增拒绝只追加表改写与整表清空、收窄运行账号写入面，须与同版程序一起切换。

-- 1. 恢复 Send/退件归属函数：保留逐区间 count 规则，补齐 in_flight 守卫与 sent_mid 规则。
CREATE OR REPLACE FUNCTION public.recovery_payment_return_attributable_000123(target_recovery_id uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SET search_path = pg_catalog, public
AS $function$
WITH recovery AS (
    SELECT id, resolution, payment_obligation_id, return_mail_id
    FROM public.settlement_recoveries
    WHERE id = target_recovery_id
), obligation_deliveries AS (
    SELECT delivery.id, delivery.status, delivery.sending_at,
           delivery.fencing_version, delivery.external_reference,
           delivery.result_metadata,
           current_attempt.sending_fencing_version AS current_fence,
           COALESCE(delivery.id = (
               SELECT fulfillment.delivery_id
               FROM public.settlement_obligation_fulfillments AS fulfillment
               WHERE fulfillment.obligation_id = recovery.payment_obligation_id
           ), false) AS current_dispatch
    FROM public.deliveries AS delivery
    CROSS JOIN recovery
    LEFT JOIN LATERAL public.delivery_current_send_attempt(delivery.id) AS current_attempt
      ON true
    WHERE delivery.origin_kind = 'settlement'
      AND delivery.origin_id = recovery.payment_obligation_id::text
), proven_unsent AS (
    SELECT delivery.id
    FROM obligation_deliveries AS delivery
    WHERE delivery.status = 'failed'
      AND delivery.external_reference IS NULL
      AND COALESCE(delivery.result_metadata
              @> '{"write_started": false, "outcome_unknown": false}'::jsonb, false)
      AND NOT EXISTS (
          SELECT 1
          FROM public.delivery_sent_bindings AS binding
          WHERE binding.delivery_id = delivery.id
            AND binding.fencing_version = COALESCE(delivery.current_fence, delivery.fencing_version)
      )
), sends AS (
    SELECT attempt.sending_at,
           COALESCE(attempt.fencing_version = delivery.current_fence, false)
               AND delivery.id IN (SELECT id FROM proven_unsent) AS unsent,
           true AS frozen,
           attempt_binding.world_id || ':' || attempt_binding.external_mail_id AS mid
    FROM obligation_deliveries AS delivery
    JOIN public.delivery_send_attempts AS attempt ON attempt.delivery_id = delivery.id
    LEFT JOIN public.delivery_sent_bindings AS attempt_binding
      ON attempt_binding.delivery_id = attempt.delivery_id
     AND attempt_binding.fencing_version = attempt.fencing_version
    UNION ALL
    SELECT delivery.sending_at, delivery.id IN (SELECT id FROM proven_unsent), false, NULL
    FROM obligation_deliveries AS delivery
    WHERE delivery.sending_at IS NOT NULL AND delivery.current_fence IS NULL
    UNION ALL
    SELECT quarantine.sent_at, false, false, NULL
    FROM obligation_deliveries AS delivery
    JOIN public.delivery_external_quarantines AS quarantine
      ON quarantine.delivery_id = delivery.id
    UNION ALL
    SELECT NULL::timestamptz, false, false, NULL
    FROM obligation_deliveries AS delivery
    JOIN public.delivery_sent_bindings AS binding ON binding.delivery_id = delivery.id
    WHERE binding.expectation_fencing_version IS NULL
      AND NOT (delivery.sending_at IS NOT NULL AND delivery.current_fence IS NULL
               AND binding.fencing_version = delivery.fencing_version)
), returns AS (
    SELECT consumption.return_mail_id,
           LEAST(consumption.recorded_at,
                 inbound.received_at + interval '3 minutes') AS cutoff,
           inbound.id = recovery.return_mail_id AS current_return
    FROM recovery
    JOIN public.settlement_recovery_return_consumptions AS consumption
      ON consumption.recovery_id = recovery.id
    JOIN public.inbound_mail AS inbound ON inbound.id = consumption.return_mail_id
    WHERE inbound.mail_kind = 'delivery'
      AND inbound.status = 'accepted'
      AND inbound.decision_code = 'settlement_recovery_returned'
      AND inbound.decision_metadata ->> 'obligation_id' = recovery.payment_obligation_id::text
      AND COALESCE(
          inbound.sender = 'MoogleMail'
          AND translate(inbound.subject, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ',
                        'abcdefghijklmnopqrstuvwxyz') COLLATE "C" IN (
              '[rts] auction equipment delivery [' || recovery.payment_obligation_id::text || ']',
              '[rts] auction payment request [' || recovery.payment_obligation_id::text || ']',
              '[rts] auction seller payout [' || recovery.payment_obligation_id::text || ']',
              '[rts] auction buyer refund [' || recovery.payment_obligation_id::text || ']'),
          false)
), ordered_returns AS (
    SELECT return_row.*,
           lag(return_row.cutoff) OVER (ORDER BY return_row.cutoff, return_row.return_mail_id)
               AS previous_cutoff
    FROM returns AS return_row
), possible_sends AS (
    SELECT sending_at
    FROM sends
    WHERE NOT unsent
), interval_counts AS (
    SELECT return_row.return_mail_id, count(send_row.sending_at) AS send_count
    FROM ordered_returns AS return_row
    LEFT JOIN possible_sends AS send_row
      ON send_row.sending_at IS NOT NULL
     AND (return_row.previous_cutoff IS NULL OR send_row.sending_at >= return_row.previous_cutoff)
     AND send_row.sending_at < return_row.cutoff
    GROUP BY return_row.return_mail_id
)
SELECT COALESCE(
    (SELECT count(*) FROM returns WHERE current_return) = 1
    AND NOT EXISTS (
        SELECT 1
        FROM obligation_deliveries AS queued
        WHERE queued.status IN ('prepared', 'pending', 'claimed', 'sending')
          AND NOT (queued.current_dispatch
                   AND queued.status IN ('pending', 'claimed')
                   AND queued.sending_at IS NULL)
    )
    AND (SELECT count(*) FROM possible_sends) = (SELECT count(*) FROM returns)
    AND (SELECT min(sending_at) FROM possible_sends) < (SELECT min(cutoff) FROM returns)
    AND (
        (
            NOT EXISTS (SELECT 1 FROM possible_sends WHERE sending_at IS NULL)
            AND NOT EXISTS (SELECT 1 FROM interval_counts WHERE send_count <> 1)
            AND NOT EXISTS (
                SELECT 1 FROM possible_sends AS send_row
                WHERE NOT EXISTS (
                    SELECT 1 FROM ordered_returns AS return_row
                    WHERE (return_row.previous_cutoff IS NULL
                           OR send_row.sending_at >= return_row.previous_cutoff)
                      AND send_row.sending_at < return_row.cutoff
                )
            )
            AND NOT EXISTS (
                SELECT 1 FROM sends AS send_row
                CROSS JOIN ordered_returns AS return_row
                WHERE return_row.current_return AND send_row.sending_at >= return_row.cutoff
            )
        )
        OR (
            NOT EXISTS (
                SELECT 1
                FROM sends
                WHERE NOT sends.unsent AND (NOT sends.frozen OR sends.mid IS NULL)
            )
            AND (SELECT count(DISTINCT sends.mid)
                 FROM sends
                 WHERE NOT sends.unsent AND sends.mid IS NOT NULL)
                = (SELECT count(*) FROM possible_sends)
        )
    ),
    false)
$function$;

-- 2. 灭失证据命令原子性守卫：允许异 command_id 重放幂等复用既有同 position 同摘要证据行。
CREATE OR REPLACE FUNCTION public.c7_check_command_loss_fact() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NEW.operation = 'confirm_position_loss' THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_loss_facts AS fact
            JOIN public.consignment_loss_cases AS case_row
              ON case_row.loss_fact_id = fact.loss_fact_id
            WHERE fact.loss_fact_id = (NEW.result_body->>'loss_fact_id')::uuid
              AND fact.position_id = NEW.target_id AND fact.origin_command_id = NEW.command_id
              AND case_row.case_id = (NEW.result_body->>'loss_case_id')::uuid
              AND fact.xmin = pg_current_xact_id()::xid
        ) THEN
            RAISE EXCEPTION '灭失确认回执缺少同事务的损失事实与案件'
                USING ERRCODE = '23514', CONSTRAINT = 'c7_command_loss_fact';
        END IF;
    ELSIF NEW.operation = 'record_position_loss_proof' THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_loss_proofs AS proof
            WHERE proof.proof_id = (NEW.result_body->>'proof_id')::uuid
              AND proof.position_id = NEW.target_id
              AND (
                  (proof.origin_command_id = NEW.command_id
                   AND proof.xmin = pg_current_xact_id()::xid)
                  OR (
                      proof.origin_command_id <> NEW.command_id
                      AND proof.digest = pg_catalog.decode(NEW.result_body->>'proof_digest', 'hex')
                  )
              )
        ) THEN
            RAISE EXCEPTION '灭失证据回执缺少同事务或可复用的证据行'
                USING ERRCODE = '23514', CONSTRAINT = 'c7_command_loss_fact';
        END IF;
    ELSIF NEW.operation = 'record_loss_case_outcome' THEN
        IF NOT EXISTS (
            SELECT 1 FROM public.consignment_loss_case_outcomes AS outcome
            WHERE outcome.outcome_id = (NEW.result_body->>'outcome_id')::uuid
              AND outcome.case_id = (NEW.result_body->>'case_id')::uuid
              AND outcome.command_id = NEW.command_id
              AND outcome.xmin = pg_current_xact_id()::xid
        ) THEN
            RAISE EXCEPTION '案件结果回执缺少同事务的结果行'
                USING ERRCODE = '23514', CONSTRAINT = 'c7_command_loss_fact';
        END IF;
    END IF;
    RETURN NULL;
END
$function$;

-- 3. 12 张只追加命令账本与资金事实表：补齐阻断触发器并收紧运行账号写权限。
LOCK TABLE
    public.credential_admin_commands,
    public.delivery_admin_commands,
    public.forum_sync_admin_commands,
    public.mail_admin_commands,
    public.mail_commands,
    public.rules_admin_commands,
    public.settlement_funding_commands,
    public.settlement_funding_entries,
    public.settlement_funding_receipts,
    public.settlement_internal_commands,
    public.settlement_recovery_commands,
    public.user_mail_commands
IN SHARE ROW EXCLUSIVE MODE;

CREATE FUNCTION public.reject_append_only_ledger_mutation_000155()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $function$
BEGIN
    RAISE EXCEPTION '命令账本与资金只追加表不允许改写或清空'
        USING ERRCODE = '55000';
END
$function$;
REVOKE ALL ON FUNCTION public.reject_append_only_ledger_mutation_000155() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.reject_append_only_ledger_mutation_000155() TO auction_runtime;

-- `credential_admin_commands.credential_id` 带 000009 的 `ON DELETE SET NULL` 外键；
-- 仅在父凭据已删除且其余不可变列逐字不变时放行置空，其余任何 UPDATE 均拒绝。
CREATE FUNCTION public.guard_credential_admin_commands_update_000155()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $function$
BEGIN
    IF NEW.credential_id IS NULL
       AND OLD.credential_id IS NOT NULL
       AND ROW(NEW.command_id, NEW.command_kind, NEW.request_digest, NEW.result_payload,
               NEW.created_at)
           IS NOT DISTINCT FROM
           ROW(OLD.command_id, OLD.command_kind, OLD.request_digest, OLD.result_payload,
               OLD.created_at)
       AND NOT EXISTS (
           SELECT 1
           FROM public.credential_keys AS key_row
           WHERE key_row.id = OLD.credential_id
       ) THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION '凭据命令账本只允许追加，仅可随父凭据删除置空 credential_id'
        USING ERRCODE = '55000';
END
$function$;
REVOKE ALL ON FUNCTION public.guard_credential_admin_commands_update_000155() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.guard_credential_admin_commands_update_000155() TO auction_runtime;

CREATE TRIGGER credential_admin_commands_no_update_000155
BEFORE UPDATE ON public.credential_admin_commands
FOR EACH ROW EXECUTE FUNCTION public.guard_credential_admin_commands_update_000155();
CREATE TRIGGER credential_admin_commands_no_delete_000155
BEFORE DELETE ON public.credential_admin_commands
FOR EACH ROW EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();
CREATE TRIGGER credential_admin_commands_no_truncate_000155
BEFORE TRUNCATE ON public.credential_admin_commands
FOR EACH STATEMENT EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();

DO $block$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY[
        'delivery_admin_commands',
        'forum_sync_admin_commands',
        'mail_admin_commands',
        'mail_commands',
        'rules_admin_commands',
        'settlement_funding_commands',
        'settlement_funding_entries',
        'settlement_funding_receipts',
        'settlement_internal_commands',
        'settlement_recovery_commands',
        'user_mail_commands'
    ] LOOP
        EXECUTE format(
            'CREATE TRIGGER %I BEFORE UPDATE OR DELETE ON public.%I
             FOR EACH ROW EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155()',
            table_name || '_append_only_000155', table_name
        );
        EXECUTE format(
            'CREATE TRIGGER %I BEFORE TRUNCATE ON public.%I
             FOR EACH STATEMENT EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155()',
            table_name || '_no_truncate_000155', table_name
        );
    END LOOP;
END
$block$;

ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000153;

CREATE FUNCTION public.apply_auction_runtime_privileges()
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $function$
DECLARE
    function_owner oid;
    grantee record;
    append_only_table text;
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
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000153() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000153() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000153();

    -- 12 张只追加命令账本与资金事实表：运行账号仅保留 SELECT 与 INSERT，撤销 UPDATE 与 DELETE。
    FOREACH append_only_table IN ARRAY ARRAY[
        'credential_admin_commands',
        'delivery_admin_commands',
        'forum_sync_admin_commands',
        'mail_admin_commands',
        'mail_commands',
        'rules_admin_commands',
        'settlement_funding_commands',
        'settlement_funding_entries',
        'settlement_funding_receipts',
        'settlement_internal_commands',
        'settlement_recovery_commands',
        'user_mail_commands'
    ] LOOP
        EXECUTE format(
            'REVOKE UPDATE, DELETE ON TABLE public.%I FROM auction_runtime',
            append_only_table
        );
        EXECUTE format(
            'GRANT SELECT, INSERT ON TABLE public.%I TO auction_runtime',
            append_only_table
        );
    END LOOP;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000153() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000153() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000153() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

-- 4. 补齐其余缺失语句级 BEFORE TRUNCATE 的只追加历史表与已冻结 settlement_pools（[ST-P2-6]）。
LOCK TABLE
    public.auction_settlements,
    public.bid_proxy_authorization_transitions,
    public.compensation_ledger,
    public.compensation_pool_reversals,
    public.delivery_dispositions,
    public.delivery_external_quarantines,
    public.delivery_send_attempts,
    public.delivery_sent_bindings,
    public.delivery_sent_confirmations,
    public.delivery_take_attempts,
    public.lot_settlements,
    public.operations_alert_acknowledgements,
    public.realtime_events,
    public.settlement_equipment_losses,
    public.settlement_legacy_bot_seller_claims,
    public.settlement_legacy_self_reconciliations,
    public.settlement_pools,
    public.settlement_recovery_return_consumptions,
    public.user_blacklist_history
IN SHARE ROW EXCLUSIVE MODE;

CREATE FUNCTION public.reject_append_only_history_truncate_000155()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $function$
BEGIN
    RAISE EXCEPTION '只追加历史表与已冻结表不允许 TRUNCATE 清空'
        USING ERRCODE = '55000';
END
$function$;
REVOKE ALL ON FUNCTION public.reject_append_only_history_truncate_000155() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.reject_append_only_history_truncate_000155() TO auction_runtime;

DO $block$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY[
        'auction_settlements',
        'bid_proxy_authorization_transitions',
        'compensation_ledger',
        'compensation_pool_reversals',
        'delivery_dispositions',
        'delivery_external_quarantines',
        'delivery_send_attempts',
        'delivery_sent_bindings',
        'delivery_sent_confirmations',
        'delivery_take_attempts',
        'lot_settlements',
        'operations_alert_acknowledgements',
        'realtime_events',
        'settlement_equipment_losses',
        'settlement_legacy_bot_seller_claims',
        'settlement_legacy_self_reconciliations',
        'settlement_pools',
        'settlement_recovery_return_consumptions',
        'user_blacklist_history'
    ] LOOP
        EXECUTE format(
            'CREATE TRIGGER %I BEFORE TRUNCATE ON public.%I
             FOR EACH STATEMENT EXECUTE FUNCTION public.reject_append_only_history_truncate_000155()',
            table_name || '_no_truncate_000155', table_name
        );
    END LOOP;
END
$block$;

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (155, 'breaking');
