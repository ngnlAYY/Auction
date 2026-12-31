-- 000184：再次上拍的 lot 冻结自己的装备属性。
--
-- owner：auction-storage 的 lots。equipment 按 (world, 外部 ID) 每件装备一行，由历次 lot 共用；装备
-- 在两次拍卖之间升级或重铸后，公开属性会与登记时不同。复用已登记装备的新 lot 把本次读到的属性与采集
-- 时刻写在自己这一行，equipment 不改写，以前场次的显示与证据保持不变（不变量 8、10）。
--
-- 两列为空表示沿用 equipment 的属性：首次登记的 lot、Admin 录入与本迁移之前的所有 lot 都是空，不
-- 回填。读取属性一律取 COALESCE(lots.equipment_attributes, equipment.attributes)，采集时刻同理。
--
-- 旧程序不读取、不写入这两列，读写结果不变，等级为 compatible。
ALTER TABLE public.lots
    ADD COLUMN equipment_attributes jsonb,
    ADD COLUMN equipment_collected_at timestamptz,
    ADD CONSTRAINT lots_equipment_snapshot_check CHECK (
        (equipment_attributes IS NULL AND equipment_collected_at IS NULL)
        OR (equipment_attributes IS NOT NULL
            AND equipment_collected_at IS NOT NULL
            AND jsonb_typeof(equipment_attributes) = 'object')
    );

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (184, 'compatible');
