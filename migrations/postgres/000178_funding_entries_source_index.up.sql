-- 资金分录按来源查找的索引（owner：auction-storage 的资金账本 settlement/funding）。
--
-- 目的：入账路径上还有两处按 source_id 读分录，原先没有可用索引，每次都整表扫描只增不减的
-- settlement_funding_entries：
--   1. 退回入账（kind = 'return'）时，分录守卫触发器（现行定义见 000153）核对“退回来源只发行一次”。
--      入账事务是 Serializable，整表扫描还会取整表谓词锁，使互不相关的并发资金事务可能相互判为序列化冲突；
--   2. 寄售实收落账时，平衡约束触发器 c6_check_cod_receipt_balance（000136）按来源汇总新发行额。它另按
--      在途分配（credit_id / debit_id）核对进出额，那一步不经本索引。
-- 来源的累计发行上限自 000131 起由来源行上的 issued_amount 计数把关，不读分录，与本索引无关。
--
-- 只新增普通部分索引：不改任何表、约束、触发器与判定结果；不带来源的分录（预留、转移等）不进索引。
-- 谓词 source_id IS NOT NULL 由等值条件蕴含，触发器里以参数执行的语句（含通用计划）同样能用上它。
-- 迁移只在停机门禁下执行，建索引期间的写锁不影响在线写入。
-- 等级：compatible（纯新增普通索引，旧程序读写结果不受影响）。

CREATE INDEX settlement_funding_entries_source_idx
    ON public.settlement_funding_entries (source_id)
    WHERE source_id IS NOT NULL;

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (178, 'compatible');
