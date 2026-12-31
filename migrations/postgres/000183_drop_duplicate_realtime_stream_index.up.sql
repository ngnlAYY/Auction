-- 000183：删除与唯一约束重复的实时事件流索引。
--
-- owner：auction-storage 的实时事件表。realtime_events_stream_idx 与 000001 建表时的
-- UNIQUE (stream_key, stream_sequence) 列、顺序一致且都没有谓词，读取由唯一约束的索引完成；
-- 序号在流内唯一的不变量仍由该约束保护。
--
-- 按默认等级登记。
DROP INDEX public.realtime_events_stream_idx;

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (183, 'breaking');
