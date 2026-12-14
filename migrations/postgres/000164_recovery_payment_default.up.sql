-- settlement recovery owner：付款违约（逾期提醒后宽限期内仍未付款）的持久事实与 COD 召回动作。
-- owner: auction-storage（recovery scheduler）；规则见 docs/guide/settlement.md 第 4 节。
--
-- 目的：HentaiVerse 不会自动退回未付款的 COD 邮件，买家既不付款也不退回时恢复记录永久停在
-- payment_overdue，装备挂在已寄出的邮件上、卖家收不到货款。本迁移为“违约判定 → Bot 召回原付款
-- 邮件 → 收回 → 拉黑 → 退回卖家 / 取消成交”补上持久层：
--   1. settlement_recoveries.payment_default_at：违约判定时刻。只在付款期限之后写入，写入后不再
--      回到 awaiting_payment（违约后不重寄、不改期）。
--   2. settlement_recovery_actions.kind 闭集新增 payment_recall：经投递 outbox 召回 Sent 侧原付款
--      邮件，固定 ordinal 3，不引用入站邮件、不带理由。
-- 不变量：违约时刻、召回动作与审计同事务写入（不变量 3）；非法组合在数据库层失败关闭（不变量 6）。
-- 适用范围：判定对全部已冻结恢复策略版本（v1 / v2）生效，是维护者 2026-12-14 明确同意的例外；
-- 不改写任何已冻结的策略快照、付款期限或历史事实。
-- 等级：breaking。放宽 kind 闭集后会写入旧程序不认识的 payment_recall（旧 Admin 报告解码与旧
-- Worker 的领取校验对未知种类失败关闭）；升级前须停止全部旧角色。

LOCK TABLE public.settlement_recoveries, public.settlement_recovery_actions
    IN SHARE ROW EXCLUSIVE MODE;

ALTER TABLE public.settlement_recoveries
    ADD COLUMN payment_default_at timestamptz,
    ADD CONSTRAINT settlement_recoveries_payment_default_000164 CHECK (
        payment_default_at IS NULL
        OR (payment_default_at >= payment_deadline_at AND stage <> 'awaiting_payment')
    );

ALTER TABLE public.settlement_recovery_actions
    DROP CONSTRAINT settlement_recovery_actions_kind_check,
    ADD CONSTRAINT settlement_recovery_actions_kind_check CHECK (
        kind IN (
            'payment_reminder',
            'reclaim_equipment_take',
            'cancel_carrier_take',
            'recover_equipment_take',
            'buyer_blacklist',
            'payment_recall'
        )
    ),
    ADD CONSTRAINT settlement_recovery_actions_payment_recall_000164 CHECK (
        kind <> 'payment_recall'
        OR (ordinal = 3 AND source_mail_id IS NULL AND reason IS NULL)
    );

INSERT INTO public.audit_records
    (id, actor_type, actor_id, action, entity_type, entity_id, result, source, metadata)
VALUES (
    gen_random_uuid(), 'system', 'migration-000164', 'system.migration', 'migration',
    '000164', 'success', 'system',
    jsonb_build_object(
        'summary', 'add recovery payment default fact and payment_recall action kind',
        'compatibility', 'breaking')
);

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (164, 'breaking');
