-- 000182：runtime 配置命令账本增加“候选未通过校验”分类。
--
-- owner：auction-storage 的 runtime 配置命令账本。保护的不变量：账本里同时至多一条结果未定的命令
-- （它可能已经写过文件，处理清楚前不得叠加新的写入）；只有确定没有写成过文件、候选又通不过校验的
-- pending 命令才记为 candidate_rejected 并离开该槽位，其他 unknown 不改为该分类。
--
-- 本迁移只改约束与索引，不改任何历史行；升级后由 Admin 启动恢复逐条判定。旧程序留下的 pending
-- 不带“是否开始写过文件”的信息，升级前先清点并收口，见 ops/deploy/RECOVERY.md。
--
-- 按默认等级登记：新分类写入后，旧程序解码该行会判为账本损坏。
ALTER TABLE public.runtime_config_admin_commands
    DROP CONSTRAINT runtime_config_admin_commands_unknown_category_check,
    ADD CONSTRAINT runtime_config_admin_commands_unknown_category_check CHECK (
        unknown_category IN ('', 'current_unavailable', 'current_corrupt', 'replace_unknown',
            'result_corrupt', 'file_conflict', 'candidate_rejected'));

DROP INDEX public.runtime_config_admin_commands_unresolved_idx;

CREATE UNIQUE INDEX runtime_config_admin_commands_unresolved_idx
    ON public.runtime_config_admin_commands ((1))
    WHERE state IN ('pending', 'unknown') AND unknown_category <> 'candidate_rejected';

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (182, 'breaking');
