-- 韩语预置规则补全：自动出价进入最终阶段后不会恢复 Slow。
-- owner: auction-storage（public/rules 的读取与发布事务）；规则见 docs/business-rules.md。
--
-- 000107 的 en / zh-CN / zh-TW / ja 都写明最终阶段“进入后不会恢复 Slow”，ko 漏了这半句，000169 也没有补。
--
-- 不变量：
--   1. 只更正发布者为 system、版本为 2 且正文 SHA-256 与 000169 更正结果相同的韩语规则；在 Admin
--      “规则内容”页发布过的文档一行都不改，由运营者自行修订。
--   2. 更正按新版本发布：版本加一、更新发布时间，发布者仍为 system。升级前打开的编辑页带着旧版本
--      提交时会按版本 CAS 拒绝，不会把旧措辞写回来。
--   3. 是否实际更正随迁移审计记录追加，不改写 000107 与 000169 的审计事实。
--
-- 等级：compatible。只更新既有行的正文、版本与发布时间，不改结构、约束与权限；旧程序把它当作
-- 普通的已发布规则读取与续编。
WITH corrected AS (
    UPDATE public.rules_documents AS document
    SET markdown = replace(
            document.markdown,
            '자동 입찰 최종 단계는 예정 종료 시각을 기준으로 시작해요.',
            '자동 입찰 최종 단계는 예정 종료 시각을 기준으로 시작하며, 진입한 뒤에는 Slow로 되돌아가지 않아요.'),
        revision = document.revision + 1,
        published_at = transaction_timestamp()
    WHERE document.kind = 'rules'
      AND document.locale = 'ko'
      AND document.published_by = 'system'
      AND document.revision = 2
      AND sha256(convert_to(document.markdown, 'UTF8'))
          = decode('f1434ab5464592d590cf16213d48f2703a18d7ec49cdcef951208b492cbc7a27', 'hex')
    RETURNING document.locale
)
INSERT INTO public.audit_records
    (id, actor_type, actor_id, action, entity_type, entity_id, result, source, metadata)
SELECT
    gen_random_uuid(), 'system', 'migration-000179', 'system.migration', 'migration',
    '000179', 'success', 'system',
    jsonb_build_object(
        'summary', 'complete unedited Korean preset rules wording',
        'corrected_locales', COALESCE((SELECT jsonb_agg(locale ORDER BY locale) FROM corrected), '[]'::jsonb),
        'compatibility', 'compatible');

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (179, 'compatible');
