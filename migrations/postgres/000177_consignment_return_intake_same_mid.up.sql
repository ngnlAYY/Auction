-- 000177：寄售退件接管的 K 就是原发送那一封。
--
-- MoogleMail 退回邮件时沿用原邮件的 MID，000136 的 c6_intake_mail_distinct_ck 要求两者不同，
-- 使真实退件无法写入 intake。这里换成相等约束；NOT VALID 只约束新写入与更新，存量行（如有）
-- 是历史事实，不回溯校验、不改写（审计只追加），之后也不执行 VALIDATE CONSTRAINT。
-- 保护不变量 6：intake 的 K 必须指向 delivery_sent_bindings 里原轮那条已绑定的 Sent MID
-- （与 c6_intake_sent_fk 合起来，库层即保证“被接管的信是本轮寄出的那一封”）。
-- 只换一个 CHECK：不建表、不动数据行、不动权限。

ALTER TABLE public.consignment_return_intakes
    DROP CONSTRAINT c6_intake_mail_distinct_ck;

ALTER TABLE public.consignment_return_intakes
    ADD CONSTRAINT c6_intake_mail_same_ck CHECK (external_mid = sent_mid) NOT VALID;

-- 改变既有约束的语义：旧程序按“MID 必须不同”写入的行会被拒绝，按默认等级登记。
INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (177, 'breaking');
