-- 寄售观察的正文预约码摘要（owner：auction-storage 的 mail/originals）。
--
-- 目的：整封接受要求正文预约码与附件对应的预约一一对应。锁外规划、锁内复算与 Admin 解除必须读同一份
-- 持久事实，因此摘要随观察行保存。
--
-- 不变量 6、7、8：只存规范令牌文本的 SHA-256 拼接（每件 32 字节，至多 20 件），不存正文与原码；
-- NULL 表示未证明（正文读不出、不合规，或本列出现前写入的观察），不得据此接受。观察行仍只追加。
--
-- 只新增可空列，旧写入省略该列得 NULL，旧程序读写结果不受影响；观察表的授权为表级，无需另授。
-- 等级：compatible。

ALTER TABLE public.mail_envelope_observations
    ADD COLUMN body_code_digests bytea
    CONSTRAINT c4_observation_body_codes_ck CHECK (
        body_code_digests IS NULL
        OR (octet_length(body_code_digests) BETWEEN 32 AND 640
            AND octet_length(body_code_digests) % 32 = 0));

INSERT INTO public.schema_migration_compatibility (version, level) VALUES (167, 'compatible');
