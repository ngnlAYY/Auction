-- 周轮次唯一性收窄到 active，并为同周（同槽位）的非首个轮次持久化阶段命令键
-- （owner：auction-storage 的周排期，见 docs/contracts/database.md 的“周排期与论坛”）。
--
-- 目的：000065 的两个部分唯一索引不区分 status。场次取消后轮次置为 missed，仍永久占住
-- (world_id, local_week) 或 (world_id, slot_key)：该周再也建不出轮次，开拍或取消预览时要建的后继
-- 撞唯一键，整个生命周期事务回滚。Preview/Open 阶段命令 ID 又按 world 与周（槽位）派生，同一身份的
-- 第二个轮次会与第一个轮次撞命令 ID。
--
-- 不变量：
--   - 一个世界一个本地周（早鸟为一个槽位）最多一个 active 轮次：收窄后的部分唯一索引对 active 行的口径
--     与原索引完全一致，missed 行不再参与唯一性。
--   - 命令幂等（同 ID 同请求）：phase_command_key 只在插入时写入，之后不可修改；为空的轮次（全部既有行，
--     以及某周或某槽位的第一个轮次）沿用原派生，阶段命令 ID 逐字节不变。
--   - 不改写任何既有行：新列对历史行为 NULL，不回填。
--
-- 读取路径仍按 (world_id, local_week) 与 (world_id, slot_key) 定位，另建同列普通索引。
-- 运行账号对本表是表级 SELECT/INSERT/UPDATE/DELETE，新列自动继承，不需要补授权；新触发器函数保持默认
-- ACL（与 000088、000108 的只追加触发器函数一致），不进入运行账号授权入口。
--
-- 兼容等级 breaking：同周允许出现 missed 与 active 并存的多行，旧程序按 (world_id, local_week) 取单行且
-- 没有确定顺序，阶段命令 ID 也不读 phase_command_key；换回旧程序前必须先确认没有同身份多行，否则只能恢复
-- 升级前备份（迁移只向前，没有回退脚本）。执行前停止全部旧 Worker 与 Admin。

LOCK TABLE public.scheduled_rounds IN SHARE ROW EXCLUSIVE MODE;

DROP INDEX public.scheduled_rounds_weekly_identity_key;
DROP INDEX public.scheduled_rounds_slot_identity_key;

CREATE UNIQUE INDEX scheduled_rounds_weekly_active_key
    ON public.scheduled_rounds (world_id, local_week)
    WHERE slot_key IS NULL AND status = 'active';

CREATE UNIQUE INDEX scheduled_rounds_slot_active_key
    ON public.scheduled_rounds (world_id, slot_key)
    WHERE slot_key IS NOT NULL AND status = 'active';

CREATE INDEX scheduled_rounds_weekly_lookup_idx
    ON public.scheduled_rounds (world_id, local_week);

CREATE INDEX scheduled_rounds_slot_lookup_idx
    ON public.scheduled_rounds (world_id, slot_key)
    WHERE slot_key IS NOT NULL;

ALTER TABLE public.scheduled_rounds
    ADD COLUMN phase_command_key text,
    ADD CONSTRAINT scheduled_rounds_phase_command_key_check CHECK (
        phase_command_key IS NULL OR char_length(phase_command_key) BETWEEN 1 AND 64
    );

-- 阶段命令键参与 Preview/Open 命令 ID 的派生：写入后改动会让同一轮次的重试得到另一个命令 ID。
CREATE FUNCTION public.guard_scheduled_round_phase_command_key_000170()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $function$
BEGIN
    IF NEW.phase_command_key IS DISTINCT FROM OLD.phase_command_key THEN
        RAISE EXCEPTION '轮次的阶段命令键写入后不可修改'
            USING ERRCODE = '23514',
                  CONSTRAINT = 'scheduled_rounds_phase_command_key_immutable';
    END IF;
    RETURN NEW;
END
$function$;

CREATE TRIGGER scheduled_rounds_phase_command_key_immutable
BEFORE UPDATE ON public.scheduled_rounds
FOR EACH ROW EXECUTE FUNCTION public.guard_scheduled_round_phase_command_key_000170();

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (170, 'breaking');
