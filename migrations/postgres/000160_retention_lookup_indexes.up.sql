-- 保留期清理的查找索引（owner：auction-storage 保留期清理）。
--
-- 目的：
--   1. realtime_events.replay_of_event_id 与 realtime_failures.event_id / replay_event_id 带
--      ON DELETE RESTRICT 外键，演练与清理里的 NOT EXISTS 子计划以及删除时的外键检查原先对
--      每个候选行各做一次顺序扫描；补索引后变为索引探测。
--   2. `auction-cli db retention-purge` 的文件回执判重查询（purge/filesystem.rs 的
--      artifact_replay_check）在 10 秒事务内扫描 audit_records，只追加表永不清理，规模只增不减。
--
-- 为什么不改判重查询：汇总审计（action = 'auction.retention.purge'）的 entity_id 是 run_id
-- 而不是 artifact 哈希，哈希只在 metadata.filesystem 里；判重的两条腿缺一不可，单键查询会让
-- “只留汇总审计”的运行失去重放保护。因此保持查询文本不变，只用表达式部分索引加速。
-- 两个表达式必须与 filesystem.rs 的查询文本逐字等价，否则规划器不会使用。
--
-- 不变量：索引不改变任何删除或阻断谓词，被失败记录或重放引用的事件仍由 RESTRICT 外键与
-- NOT EXISTS 双重保护；审计仍只追加，不新增写入形态。realtime_events 与 audit_records 上
-- 都是部分索引，普通事件与其他 action 的审计行不入索引，出价热路径不增加索引写成本。
--
-- 兼容等级 compatible：纯新增普通/部分索引，旧程序不读取、不依赖，也不拒绝任何既有写入。
-- 迁移在停机门禁后的 SQLx 事务内执行，因此不使用 CONCURRENTLY；CREATE INDEX 取 SHARE 锁，
-- 且需整表扫描 realtime_events 与 audit_records，耗时随表大小增长，只在停机窗口内发生。

CREATE INDEX realtime_events_replay_of_event_idx
    ON public.realtime_events (replay_of_event_id)
    WHERE replay_of_event_id IS NOT NULL;

CREATE INDEX realtime_failures_event_id_idx
    ON public.realtime_failures (event_id);

CREATE INDEX realtime_failures_replay_event_id_idx
    ON public.realtime_failures (replay_event_id)
    WHERE replay_event_id IS NOT NULL;

CREATE INDEX audit_records_retention_artifact_consumed_idx
    ON public.audit_records ((metadata->>'artifact_sha256'))
    WHERE action = 'auction.retention.purge.artifact_consumed';

CREATE INDEX audit_records_retention_purge_artifact_idx
    ON public.audit_records ((metadata #>> '{filesystem,artifact_sha256}'))
    WHERE action = 'auction.retention.purge';

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (160, 'compatible');
