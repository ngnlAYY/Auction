-- 寄售挂单留言改为公开问答区并支持未登录访客提交选填称呼的留言。
-- owner: auction-storage（consignment_listing_comments 公开问答线程与访客署名、
--                        consignment_commands v2 anonymous/create_comment 仲裁）
--
-- 不变量：
--   1. consignment_listing_comments 只追加：回填 thread_id 后立即重建 append-only 触发器，
--      行仍拒绝 UPDATE / DELETE / TRUNCATE；每条记录归属唯一非零 thread_id。
--   2. 已登录买家线程固定 thread_id = buyer_user_id 且 buyer_guest_name 为空；
--      未登录访客每次发问生成独立 thread_id = id，不可被他人冒充追加，且称呼与正文均须通过安全文本检查。
--   3. consignment_commands v2 放行 actor_kind = 'anonymous' 的 create_comment，
--      actor_ref 固定为 'anonymous' 或带 'guest:' 前缀的安全文本，不与已登录账号混淆，同时保留对 000157 既有回执的兼容。
--
-- 等级：breaking。本迁移扩展 consignment_listing_comments 列与约束、替换 v2 回执校验函数及
-- 命令行为者闭集，须与同版程序一起在停机门禁下切换。

LOCK TABLE public.consignment_listing_comments, public.consignment_commands IN ACCESS EXCLUSIVE MODE;

-- 临时摘除只追加触发器以便确定性回填历史 thread_id = buyer_user_id，并在同一事务末尾前立即恢复。
DROP TRIGGER consignment_listing_comments_append_only ON public.consignment_listing_comments;

ALTER TABLE public.consignment_listing_comments
    DROP CONSTRAINT consignment_comments_role_match_ck;

ALTER TABLE public.consignment_listing_comments
    ALTER COLUMN buyer_user_id DROP NOT NULL,
    ALTER COLUMN author_user_id DROP NOT NULL,
    ADD COLUMN thread_id uuid NULL,
    ADD COLUMN buyer_guest_name text NULL,
    ADD COLUMN author_guest_name text NULL;

UPDATE public.consignment_listing_comments
   SET thread_id = buyer_user_id
 WHERE thread_id IS NULL;

ALTER TABLE public.consignment_listing_comments
    ALTER COLUMN thread_id SET NOT NULL,
    ADD CONSTRAINT consignment_comments_thread_id_ck CHECK (public.c4_valid_uuid(thread_id)),
    ADD CONSTRAINT consignment_comments_thread_buyer_ck CHECK (
        (buyer_user_id IS NOT NULL AND thread_id = buyer_user_id AND buyer_guest_name IS NULL)
        OR (buyer_user_id IS NULL AND (
            buyer_guest_name IS NULL
            OR (public.consignment_safe_observation_text(buyer_guest_name, 128)
                AND buyer_guest_name COLLATE "C" !~* 'C1-[A-Za-z0-9_-]{20,}')
        ))
    ),
    ADD CONSTRAINT consignment_comments_role_match_ck CHECK (
        (author_role = 'buyer' AND (
            (buyer_user_id IS NOT NULL AND author_user_id = buyer_user_id AND author_guest_name IS NULL)
            OR (buyer_user_id IS NULL AND author_user_id IS NULL AND thread_id = id
                AND author_guest_name IS NOT DISTINCT FROM buyer_guest_name)
        ))
        OR (author_role = 'seller' AND author_user_id IS NOT NULL AND author_guest_name IS NULL
            AND (buyer_user_id IS NULL OR author_user_id <> buyer_user_id))
    );

CREATE TRIGGER consignment_listing_comments_append_only
    BEFORE UPDATE OR DELETE ON public.consignment_listing_comments
    FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();

DROP INDEX public.consignment_listing_comments_thread_idx;
CREATE INDEX consignment_listing_comments_thread_idx
    ON public.consignment_listing_comments (listing_id, thread_id, created_at ASC, id ASC);

ALTER TABLE public.consignment_commands
    DROP CONSTRAINT consignment_command_actor;
ALTER TABLE public.consignment_commands
    ADD CONSTRAINT consignment_command_actor CHECK ((
        CASE
            WHEN schema_version = 1 THEN CASE actor_kind
                WHEN 'public_user' THEN operation IN ('register', 'reprice', 'withdraw')
                    AND public.consignment_positive_uuid(actor_ref)
                WHEN 'anonymous' THEN operation = 'register'
                    AND public.consignment_safe_observation_text(actor_ref, 128)
                WHEN 'admin' THEN operation = 'admin_delist'
                    AND public.consignment_valid_text(actor_ref, 256) AND strpos(actor_ref, ':') = 0
                WHEN 'worker' THEN operation = 'apply_lookup' AND public.consignment_valid_text(actor_ref, 256)
                WHEN 'system' THEN operation = 'auto_close' AND public.consignment_valid_text(actor_ref, 256)
            END
            WHEN schema_version = 2 THEN CASE actor_kind
                WHEN 'public_user' THEN operation IN (
                    'issue_reservation', 'withdraw', 'purchase', 'reprice', 'relist',
                    'update_details', 'create_comment', 'create_offer',
                    'withdraw_offer', 'accept_offer', 'reject_offer')
                    AND public.consignment_positive_uuid(actor_ref)
                WHEN 'anonymous' THEN operation = 'create_comment'
                    AND (actor_ref = 'anonymous'
                         OR (actor_ref LIKE 'guest:%'
                             AND public.consignment_safe_observation_text(substr(actor_ref, 7), 128)
                             AND substr(actor_ref, 7) COLLATE "C" !~* 'C1-[A-Za-z0-9_-]{20,}'))
                WHEN 'admin' THEN operation IN (
                    'recheck_quarantine', 'release_quarantine', 'admin_delist', 'release_hold',
                    'confirm_position_loss', 'record_loss_case_outcome', 'recheck', 'resolve',
                    'record_position_loss_proof')
                    AND public.consignment_valid_text(actor_ref, 256) AND strpos(actor_ref, ':') = 0
                WHEN 'worker' THEN operation IN (
                    'expire_reservation', 'decide_envelope', 'append_quarantine_observation',
                    'start_disposition_write', 'apply_mail_proof', 'season_notice', 'season_close',
                    'authorize_dispatch', 'start_attempt', 'mark_write_started', 'record_evidence',
                    'acquire_return', 'start_return_take', 'consume_return',
                    'register_opening_attribution', 'certify_cod', 'prove_handoff', 'settle_cash',
                    'convert_refund', 'open_sanction',
                    'fulfill_withdraw_intent', 'resolve_return', 'auto_relist', 'remind',
                    'apply_sanction', 'deliver_right_notice')
                    AND public.consignment_valid_text(actor_ref, 256)
                WHEN 'system' THEN operation IN (
                    'release_quarantine', 'recheck_quarantine', 'acquire_return', 'reset_cycle')
                    AND public.consignment_valid_text(actor_ref, 256)
                WHEN 'browser' THEN operation IN ('locate_right', 'challenge_right', 'verify_right')
                    AND actor_ref COLLATE "C" ~ '^[0-9a-f]{64}$'
                WHEN 'right_holder' THEN operation = 'claim_right'
                    AND public.consignment_positive_uuid(actor_ref)
            END
        END
    ) IS TRUE);

ALTER FUNCTION public.c4_valid_v2_receipt(jsonb, uuid, text, integer)
    RENAME TO c8_valid_v2_receipt_000157;

CREATE FUNCTION public.c4_valid_v2_receipt(
    body jsonb, command_id uuid, operation text, status integer
) RETURNS boolean
LANGUAGE plpgsql STABLE PARALLEL SAFE SET search_path = pg_catalog, public
AS $function$
BEGIN
    IF operation <> 'create_comment' OR status >= 400 THEN
        RETURN public.c8_valid_v2_receipt_000157(body, command_id, operation, status);
    END IF;
    IF jsonb_typeof(body) <> 'object'
       OR body->'schema_version' IS DISTINCT FROM '2'::jsonb
       OR body->'command_id' IS DISTINCT FROM to_jsonb(command_id)
       OR body->>'operation' IS DISTINCT FROM 'create_comment'
       OR body->>'disposition' IS DISTINCT FROM 'comment_created'
       OR status <> 201
       OR NOT public.c4_valid_json_uuid(body->'listing_id')
       OR NOT public.c4_valid_json_uuid(body->'comment_id')
       OR (body->>'author_role') NOT IN ('buyer', 'seller') THEN
        RETURN false;
    END IF;
    IF body ? 'thread_id' THEN
        RETURN COALESCE(
            public.c4_valid_json_uuid(body->'thread_id')
            AND (
                body->'buyer_user_id' = 'null'::jsonb
                OR (public.c4_valid_json_uuid(body->'buyer_user_id')
                    AND body->'thread_id' = body->'buyer_user_id')
            ),
            false
        );
    END IF;
    RETURN COALESCE(public.c4_valid_json_uuid(body->'buyer_user_id'), false);
END
$function$;

ALTER TABLE public.consignment_commands
    DROP CONSTRAINT consignment_command_receipt;
ALTER TABLE public.consignment_commands
    ADD CONSTRAINT consignment_command_receipt CHECK (
        (schema_version = 1
            AND public.consignment_valid_receipt(
                result_body, command_id, operation, listing_id, result_status))
        OR (schema_version = 2
            AND public.c4_valid_v2_receipt(
                result_body, command_id, operation, result_status))
    );

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (158, 'breaking');
