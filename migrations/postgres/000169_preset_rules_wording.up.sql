-- 预置规则更正：把 000107 写入且从未被编辑过的规则文档，改成与现行结算和收件规则一致的措辞。
-- owner: auction-storage（public/rules 的读取与发布事务）；规则见 docs/guide/settlement.md（累计领先时长）
-- 与 docs/business-rules.md（赛季开始前停止接收装备，整封退回）。
--
-- 更正两句：
--   1. 价格调整按胜者领先的累计时长计算，不是“连续保持领先”的时长（五种语言）。
--   2. 赛季开始前的停收期内寄达的投稿会整封退回，不再写成寄早寄晚都不会退回
--      （ko 原文没有“不会退回”，补上同一句说明，五种语言内容一致）。
--
-- 不变量：
--   1. 只更正发布者为 system、版本为 1 且正文 SHA-256 与 000107 原文相同的行；在 Admin
--      “规则内容”页发布过的文档（包括正文恰好相同的）一行都不改，由运营者自行修订。
--   2. 更正按新版本发布：版本加一、更新发布时间，发布者仍为 system。升级前打开的编辑页带着旧版本
--      提交时会按版本 CAS 拒绝，不会把旧措辞写回来。
--   3. 实际更正了哪些语言随迁移审计记录追加，不改写 000107 的审计事实。
--
-- 等级：compatible。只更新既有行的正文、版本与发布时间，不改结构、约束与权限；旧程序把它当作
-- 普通的已发布规则读取与续编。
WITH correction (locale, original_sha256, held_before, held_after, intake_before, intake_after) AS (
    VALUES
        ('en', '8cb89f17ad1d2f4b66afbb8f2b3322ff5092c08f5329ac5463e3fe466114c49f',
         'by how long the winner continuously held the lead, as a share of',
         'by the total time the winner held the lead, as a share of',
         'queued for the next one—nothing is returned for being early or late.',
         'queued for the next one. If intake is paused ahead of a season start, mail arriving during the pause is returned in full; otherwise nothing is returned for being early or late.'),
        ('zh-CN', 'de822e57da719ab87c6cdf8b3ee63256947815d4ccafadc33017b94438eec8a2',
         '按胜者连续保持领先的时长占', '按胜者累计领先的时长占',
         '自动排入下一届，不会因寄早或寄晚被退回。',
         '自动排入下一届。如遇赛季开始前的停收期，期间寄达的会整封退回；除此之外不会因寄早或寄晚被退回。'),
        ('zh-TW', '7f91d8bede31d28b1ef438e0b03257ec4623a07137e1aca59d93bf99994a1e46',
         '依勝者連續保持領先的時長佔', '依勝者累計領先的時長佔',
         '自動排入下一屆，不會因寄早或寄晚而被退回。',
         '自動排入下一屆。如遇賽季開始前的停收期，期間寄達的會整封退回；除此之外不會因寄早或寄晚而被退回。'),
        ('ja', '250300ed3fddc8a5945e63b4986847fec190ca9d15302fa2d307bec60ef1c186',
         '落札者が連続してリードを保持した時間の割合', '落札者がリードを保持した累計時間の割合',
         '自動的に次回へ回され、早すぎても遅すぎても返送されることはありません。',
         '自動的に次回へ回されます。シーズン開始前の受付停止期間がある場合、その期間に届いたメールは全体が返送されます。それ以外で、早すぎることや遅すぎることを理由に返送されることはありません。'),
        ('ko', 'bb21a83c4a8f13bd5a38b5f9ff5778ef9cafa488afa239fa3089200ea0397389',
         '낙찰자가 연속으로 선두를 유지한 비율', '낙찰자가 선두를 유지한 누적 시간의 비율',
         '자동으로 다음 경매로 넘어가요.',
         '자동으로 다음 경매로 넘어가요. 시즌 시작 전 접수 중단 기간이 있으면 그 기간에 도착한 메일은 통째로 반송되고, 그 외에는 이르거나 늦었다는 이유로 반송되지 않아요.')
),
corrected AS (
    UPDATE public.rules_documents AS document
    SET markdown = replace(
            replace(document.markdown, correction.held_before, correction.held_after),
            correction.intake_before, correction.intake_after),
        revision = document.revision + 1,
        published_at = transaction_timestamp()
    FROM correction
    WHERE document.kind = 'rules'
      AND document.locale = correction.locale
      AND document.published_by = 'system'
      AND document.revision = 1
      AND sha256(convert_to(document.markdown, 'UTF8')) = decode(correction.original_sha256, 'hex')
    RETURNING document.locale
)
INSERT INTO public.audit_records
    (id, actor_type, actor_id, action, entity_type, entity_id, result, source, metadata)
SELECT
    gen_random_uuid(), 'system', 'migration-000169', 'system.migration', 'migration',
    '000169', 'success', 'system',
    jsonb_build_object(
        'summary', 'correct unedited preset rules wording',
        'corrected_locales', COALESCE((SELECT jsonb_agg(locale ORDER BY locale) FROM corrected), '[]'::jsonb),
        'compatibility', 'compatible');

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (169, 'compatible');
