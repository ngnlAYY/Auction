-- 投递未收口部分索引（owner：auction-storage 的运维告警快照）。
--
-- 目的：告警快照每轮按非 `succeeded` 状态统计投递与通知的积压、失败和人工对账水位，原先没有可用
-- 索引，只能整表扫描只增不减的 `deliveries`，成本随历史线性增长。部分索引只含未收口行；
-- `status = 'failed'` 蕴含 `status <> 'succeeded'`，只数失败投递的查询也可使用它。
--
-- 只新增普通索引：不改任何表、列、约束、触发器与查询结果。迁移只在停机门禁下执行，建索引期间的写锁
-- 不影响在线写入。未收口行的插入与状态变化多一次 B-tree 维护。
-- 等级：compatible（纯新增普通索引，旧程序读写结果不受影响）。

CREATE INDEX deliveries_unsettled_idx
    ON public.deliveries (status, created_at)
    WHERE status <> 'succeeded';

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (166, 'compatible');
