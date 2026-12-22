-- 履约同装备加锁的查找索引（owner：auction-storage 的结算履约加锁）。
--
-- 目的：内部履约、COD 收款与投递准备/激活/对账的事务在持有全部 world 行排他锁期间，要按外部装备 ID
-- 找出同装备的义务、恢复记录与投递并逐类加锁。此前这些条件没有索引，只能整表扫描只增不减的历史表，
-- 期间出价（对 world 行取共享锁）全部排队。查询改写见
-- crates/auction-storage/src/database/settlement/fulfillment/internal/locks.rs。
--
-- 四个索引：
--   1. 义务按 equipment 行查找；
--   2. 恢复记录按 lot 查找（已有唯一键以 auction_id 开头，不能单独按 lot 使用）；
--   3、4. 投递载荷里直接引用装备的两种写法：普通投递的 attachment_ids（外部装备 ID）与结算投递的
--        equipment_secret_refs（本地 equipment 行 ID）。部分索引只收确实携带引用的投递，空数组和
--        没有该键的通知不进入索引。关闭 fastupdate：待处理列表会让每次查找多读未归并的条目，并把
--        Serializable 的谓词锁放大到整个索引；这类投递写入很少，直接维护更合适。
--
-- 不变量：索引只是候选入口，加锁集合、顺序、上限与冲突判定仍由查询决定。只新增普通索引，不改任何表、
-- 列、约束、触发器与查询结果。
--
-- 写入成本：三张表已有以状态列为键或谓词的索引，状态更新本来就不是 HOT；因此除插入外，每次状态推进也会
-- 给新行版本在适用的新索引里各插入一次，即使 equipment_id、lot_id 与载荷没有变化。
--
-- 耗时：迁移只在停机门禁下执行，用普通 CREATE INDEX（持 SHARE 锁，阻止写入）。每个索引一次整表扫描；
-- 实测数据见 docs/contracts/database.md 本迁移条目。
-- 等级：compatible（纯新增普通索引，旧程序读写结果不受影响）。

CREATE INDEX settlement_obligations_equipment_idx
    ON public.settlement_obligations (equipment_id);

CREATE INDEX settlement_recoveries_lot_idx
    ON public.settlement_recoveries (lot_id);

CREATE INDEX deliveries_attachment_ids_idx
    ON public.deliveries USING gin ((payload -> 'attachment_ids') jsonb_path_ops)
    WITH (fastupdate = off)
    WHERE (payload -> 'attachment_ids') <> '[]'::jsonb;

CREATE INDEX deliveries_equipment_secret_refs_idx
    ON public.deliveries USING gin ((payload -> 'equipment_secret_refs') jsonb_path_ops)
    WITH (fastupdate = off)
    WHERE (payload -> 'equipment_secret_refs') <> '[]'::jsonb;

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (168, 'compatible');
