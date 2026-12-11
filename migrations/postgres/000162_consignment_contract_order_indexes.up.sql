-- 读路径排序索引（owner：auction-storage 寄售订单 / 挂单读与 Admin 审计读）。
--
-- 目的：Admin 订单列表（`ORDER BY created_at DESC, contract_id DESC`）、Admin 挂单列表
-- （`ORDER BY updated_at DESC, id DESC`）与 Admin 审计列表（`ORDER BY occurred_at DESC, id DESC`）
-- 原先没有与排序同序的索引：无筛选页是整表扫描加 top-N 排序，随行数线性增长。补索引后页查询为
-- 索引顺序扫描、读到页大小即停；带世界筛选的订单页走 (world_id, created_at, contract_id)。
--
-- 只新增普通索引：不改任何表、列、约束、触发器与查询结果。迁移只在停机门禁下执行，建索引期间的写锁
-- 不影响在线写入；对线上已有数据量的建索引耗时没有实测。每条新合同 / 挂单更新 / 审计多一次 B-tree
-- 插入；审计时间单调递增，只写索引右缘。
-- 等级：compatible（纯新增普通索引，旧程序读写结果不受影响）。

CREATE INDEX c5_contract_created_idx
    ON public.consignment_contracts (created_at DESC, contract_id DESC);
CREATE INDEX c5_contract_world_created_idx
    ON public.consignment_contracts (world_id, created_at DESC, contract_id DESC);

CREATE INDEX consignment_listings_updated_idx
    ON public.consignment_listings (updated_at DESC, id DESC);

CREATE INDEX audit_records_occurred_idx
    ON public.audit_records (occurred_at DESC, id DESC);

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (162, 'compatible');
