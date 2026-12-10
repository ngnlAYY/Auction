-- 固定楼层内容阶段的写前意图：区分“上一任持有者进入过写关键段”与“只是陈旧 claim”。
-- owner: auction-storage
--
-- 不变量：
--   1. 内容租约持有者在第一次对固定楼层发出编辑 POST 之前，先在 claim 围栏下把打算写入的
--      各楼层内容登记到 `content_write_intent`；没有意图就等于从未进入写关键段。
--   2. 过期 claim 重新领取时，只有存在意图才固定为 `write_unknown`；无意图的陈旧 claim
--      （排空、取消、崩溃发生在 POST 之前）直接重领，不误标。
--   3. 迁移时 `content_claim_token` 非空的行来自旧版本在途领取，可能已发过 POST 却没有
--      意图记录，必须保守写入 `legacy_unknown` 标记，使其被重领时仍固定为 `write_unknown`。
--      迁移前已是 `write_unknown` 的行没有可比对内容，只能靠本轮渲染或库镜像证明。
--   4. 对账（只读证明）通过时，已证明的远端内容与清除门禁、清除意图同事务落为镜像，
--      使任意时刻每个固定楼层的远端内容 ∈ {库镜像, 当前意图}。
--   5. 意图只含 Worker 自己渲染的固定楼层正文；SQL 不做任何业务判断，比较在 Worker 层完成。
--
-- 等级：breaking。旧 Worker 的领取与成功语句既不登记也不清除意图，若与新程序并存，旧版
-- 在途 claim 会被新版当成“未写过”而削弱未知写入门禁；须先停旧角色再迁移（停机迁移顺序
-- 本就如此），回退旧版本按程序回退处理。

LOCK TABLE public.auction_forum_sync IN SHARE ROW EXCLUSIVE MODE;

ALTER TABLE public.auction_forum_sync
    ADD COLUMN content_write_intent jsonb;

ALTER TABLE public.auction_forum_sync
    ADD CONSTRAINT auction_forum_sync_content_write_intent_check CHECK (
        content_write_intent IS NULL
        OR (
            jsonb_typeof(content_write_intent) = 'object'
            AND content_write_intent->>'kind' IN ('contents', 'legacy_unknown')
        )
    );

-- 旧版在途领取可能已经发出 POST 而没有意图记录。
UPDATE public.auction_forum_sync
SET content_write_intent = '{"kind": "legacy_unknown"}'::jsonb
WHERE content_claim_token IS NOT NULL;

COMMENT ON COLUMN public.auction_forum_sync.content_write_intent IS
    '固定楼层内容写前意图：NULL 表示持有者未进入写关键段；kind=contents 保存打算写入的各楼层渲染，kind=legacy_unknown 是迁移为旧版在途 claim 写入的不可比对标记；成功写入镜像、对账通过（同事务采纳已证明内容为镜像）或失败且无未确认写入时清除';

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (159, 'breaking');
