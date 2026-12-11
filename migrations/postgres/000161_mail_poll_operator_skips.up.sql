-- 邮件轮询的人工单封跳过清单（owner：auction-storage 的 mail 轮询）。
--
-- 目的：非寄售形状的单封邮件若让严格详情解析确定性失败（或发件人被白名单拒绝），整个世界的
-- 收件会按指数退避永久卡在同一封上。本表只记录操作员经 `auction-cli mail skip-message` 显式、
-- 逐封、带确认串与“附件仍在游戏邮箱”声明下登记的 (邮箱, 世界, MID)；Worker 拼窗口时对清单内
-- 且列表投影不是寄售形状的 MID 不再 GET 详情，改写 rejected 入站事实
-- （decision_code=mail_operator_skipped）并随批次推进游标。
--
-- 不变量：
--   1. command_id 唯一且带请求摘要：同 ID 同请求重放原结果，同 ID 不同请求冲突。
--   5. 清单是持久行，Worker 每轮从库读取，内存状态不参与。
--   6. 只记录已显式登记的 MID，没有范围跳过，也没有自动写入路径。
--   8. 只追加：行触发器拒绝 UPDATE/DELETE，语句触发器拒绝 TRUNCATE；一封一次，没有解除入口。
-- 本表同时是人工跳过的审计事实（操作者、主机身份、原因、命令 ID），不另起审计表。
--
-- 兼容等级 compatible：纯新增表，旧程序不读不写，也不依赖其存在。

CREATE TABLE public.mail_poll_operator_skips (
    id uuid PRIMARY KEY CHECK (public.c4_valid_uuid(id)),
    command_id uuid NOT NULL UNIQUE CHECK (public.c4_valid_uuid(command_id)),
    request_digest bytea NOT NULL CHECK (octet_length(request_digest) = 32),
    mailbox_key text NOT NULL REFERENCES public.mail_poll_state(mailbox_key) ON DELETE RESTRICT
        CHECK (mailbox_key = btrim(mailbox_key) AND mailbox_key <> ''),
    world_id text NOT NULL CHECK (world_id IN ('main', 'isekai')),
    external_mail_id text NOT NULL
        CHECK (external_mail_id = btrim(external_mail_id)
               AND octet_length(external_mail_id) BETWEEN 1 AND 256
               AND external_mail_id !~ '[[:cntrl:]]'),
    reason_code text NOT NULL
        CHECK (reason_code IN ('parse_failure', 'allowlist_block', 'other_deterministic')),
    reason text NOT NULL CHECK (public.consignment_valid_text(reason, 512)),
    actor_id text NOT NULL CHECK (public.consignment_valid_text(actor_id, 128)),
    operator_identity jsonb NOT NULL CHECK (jsonb_typeof(operator_identity) = 'object'),
    entrypoint text NOT NULL CHECK (entrypoint = 'cli'),
    attachments_acknowledged boolean NOT NULL CHECK (attachments_acknowledged),
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    UNIQUE (mailbox_key, world_id, external_mail_id)
);

CREATE TRIGGER mail_poll_operator_skips_no_update_000161
BEFORE UPDATE OR DELETE ON public.mail_poll_operator_skips
FOR EACH ROW EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();
CREATE TRIGGER mail_poll_operator_skips_no_truncate_000161
BEFORE TRUNCATE ON public.mail_poll_operator_skips
FOR EACH STATEMENT EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();

-- 最小权限入口包装：沿用 000156/000157 的改名包装链（前驱以定义它的迁移 000157 为后缀），只追加
-- 本表的授权，不重写完整授权列表。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000157;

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
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000157() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000157() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000157();

    -- 人工跳过清单只追加：运行账号仅查询与插入。
    REVOKE ALL ON TABLE public.mail_poll_operator_skips FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.mail_poll_operator_skips TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000157() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000157() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000157() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (161, 'compatible');
