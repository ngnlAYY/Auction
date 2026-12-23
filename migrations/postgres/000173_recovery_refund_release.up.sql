-- 恢复记录的买方退款放行时刻（owner：auction-storage 的恢复命令 recovery/commands；规则见
-- docs/guide/settlement.md 的“恢复：付款超时与拒收”）。
--
-- 目的：isekai 已付款成交的装备被收回（resolution = 'equipment_recovered'）后，重挂若被
-- relist_season_closed / relist_equipment_held 阻断，恢复记录停在 relist_pending，买方退款原先要等阶段
-- 进入 refunding 才能领取，于是被一起卡住。新程序在写入这两种重挂阻断的同一条 UPDATE 里记下
-- refund_released_at；退款资格谓词在 relist_pending 分支要求该列非空。
--
-- 不变量：
--   2、6. 退款资格仍在锁定恢复记录与义务的事务内判定；装备在库证明（custody_proof_digest）、无人工核对
--      指针、阻断码只能是这两种重挂码，任一不满足即失败关闭。
--   8、10. 历史行不回填：本迁移之前已被重挂阻断的恢复记录该列保持 NULL，不会因升级而自动付出退款；
--      逐单放行须另由显式运维命令写入并追加审计（本迁移不提供）。
--
-- 运行账号对 settlement_recoveries 是表级 INSERT / UPDATE / DELETE（000081 的可变表列表，见
-- ci/checks/runtime-privileges.manifest），新列自动继承，不需要改 apply_auction_runtime_privileges()。
--
-- 兼容等级 compatible：纯新增一个可空、无默认值的列，不改既有约束、触发器与闭集；旧程序不读不写该列，
-- 旧写入省略它即为 NULL，旧程序的退款门仍只认 refunding，行为与升级前相同。

ALTER TABLE public.settlement_recoveries
    ADD COLUMN refund_released_at timestamptz;

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (173, 'compatible');
