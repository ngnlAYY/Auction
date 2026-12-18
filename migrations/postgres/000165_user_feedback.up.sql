-- 用户反馈与运营处置（owner：auction-storage 的 feedback；规则见 docs/business-rules.md 的“用户反馈”）。
--
-- 目的：玩家在 Public 站点提交实际使用中的问题与建议，运营在 Admin 反馈台查看并标记“已处理”或
-- “不采纳”。反馈不触及拍卖、竞价、结算与账号状态，也不产生任何外部写入。
--
-- 不变量：
--   1. 两张表的 command_id 唯一且带请求摘要：同 ID 同请求重放原结果，同 ID 不同请求冲突。
--   6. 类别、提交者形状、正文与备注的边界在数据库层失败关闭：正文 1–2000 个字符，除换行外不含
--      控制字符，不含 U+2028/U+2029，无首尾空白；访客称呼与备注是规范单行文本。
--   8. 只追加：行触发器拒绝 UPDATE/DELETE，语句触发器拒绝 TRUNCATE。反馈一经受理不再修改；
--      处置以反馈 ID 为主键，一条反馈至多一条处置，更正只能由后续迁移以新事实表达。
-- 处置同时在 audit_records 追加一条 Admin 审计（由存储层同事务写入），本迁移不改审计表。
--
-- 兼容等级 compatible：纯新增两张表与两个索引，旧程序不读不写，也不依赖其存在；授权入口只按
-- 改名包装链追加这两张表的授权。

CREATE TABLE public.feedback_submissions (
    id uuid PRIMARY KEY CHECK (public.c4_valid_uuid(id)),
    command_id uuid NOT NULL UNIQUE CHECK (public.c4_valid_uuid(command_id)),
    request_digest bytea NOT NULL CHECK (octet_length(request_digest) = 32),
    submitter_kind text NOT NULL CHECK (submitter_kind IN ('user', 'anonymous')),
    -- 账号只取自已认证会话；沿用 000137/000157 的 RESTRICT，账号没有删除路径。
    user_id uuid REFERENCES public.users(id) ON DELETE RESTRICT,
    -- 访客自填称呼，未经核实，仅供运营参考。
    guest_name text CHECK (public.consignment_valid_text(guest_name, 64)),
    category text NOT NULL CHECK (category IN ('problem', 'suggestion')),
    body text NOT NULL
        CHECK (char_length(body) BETWEEN 1 AND 2000
               AND body COLLATE "C" !~ U&'[\0001-\0009\000B-\001F\007F-\009F\2028\2029]'
               AND body COLLATE "C" !~ (
                   '^' || U&'[\000A\0020\00A0\1680\2000-\200A\202F\205F\3000]'
                   || '|' || U&'[\000A\0020\00A0\1680\2000-\200A\202F\205F\3000]' || '$'
               )),
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT feedback_submissions_submitter_shape_000165 CHECK (
        (submitter_kind = 'user' AND user_id IS NOT NULL AND guest_name IS NULL)
        OR (submitter_kind = 'anonymous' AND user_id IS NULL)
    )
);

-- 反馈台按受理时间倒序翻页。
CREATE INDEX feedback_submissions_created_idx
    ON public.feedback_submissions (created_at DESC, id DESC);
-- 单个账号的小时额度按账号与时间窗口计数，同时支撑 users 外键；访客合计额度走上面的时间索引。
CREATE INDEX feedback_submissions_user_created_idx
    ON public.feedback_submissions (user_id, created_at DESC)
    WHERE user_id IS NOT NULL;

CREATE TRIGGER feedback_submissions_no_update_000165
BEFORE UPDATE OR DELETE ON public.feedback_submissions
FOR EACH ROW EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();
CREATE TRIGGER feedback_submissions_no_truncate_000165
BEFORE TRUNCATE ON public.feedback_submissions
FOR EACH STATEMENT EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();

CREATE TABLE public.feedback_dispositions (
    -- 主键即“一条反馈至多一条处置”：并发的第二条处置在唯一约束上失败关闭。
    feedback_id uuid PRIMARY KEY
        REFERENCES public.feedback_submissions(id) ON DELETE RESTRICT,
    command_id uuid NOT NULL UNIQUE CHECK (public.c4_valid_uuid(command_id)),
    request_digest bytea NOT NULL CHECK (octet_length(request_digest) = 32),
    disposition text NOT NULL CHECK (disposition IN ('resolved', 'declined')),
    -- 内部备注可以留空；不向玩家展示。
    note text NOT NULL CHECK (note = '' OR public.consignment_valid_text(note, 1024)),
    actor_id text NOT NULL CHECK (public.consignment_valid_text(actor_id, 256)),
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp()
);

CREATE TRIGGER feedback_dispositions_no_update_000165
BEFORE UPDATE OR DELETE ON public.feedback_dispositions
FOR EACH ROW EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();
CREATE TRIGGER feedback_dispositions_no_truncate_000165
BEFORE TRUNCATE ON public.feedback_dispositions
FOR EACH STATEMENT EXECUTE FUNCTION public.reject_append_only_ledger_mutation_000155();

-- 最小权限入口包装：沿用 000156/000157/000161/000163 的改名包装链（前驱以定义它的迁移 000163 为后缀），
-- 只追加这两张表的授权，不重写完整授权列表。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000163;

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
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000163() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000163() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000163();

    -- 反馈与处置只追加：运行账号仅查询与插入。
    REVOKE ALL ON TABLE public.feedback_submissions FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.feedback_submissions TO auction_runtime;
    REVOKE ALL ON TABLE public.feedback_dispositions FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE public.feedback_dispositions TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000163() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000163() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000163() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (165, 'compatible');
