# 数据密钥环与凭据轮换

[ops/README.md](../README.md) · [ops/config/README.md](../config/README.md) · [ops/deploy/RECOVERY.md](../deploy/RECOVERY.md) · [apps/auction-cli/README.md](../../apps/auction-cli/README.md)

本页说明四组数据密钥的轮换、离线重加密、旧密钥保留期与外部 Cookie 轮换。所有命令都只输出非秘密元数据（`keys status` 输出 key ID、引用数量与保留时间；`keys reencrypt` 回执只含数量、来源表统计、时间与完成状态，不含任何 key ID）；密钥材料、明文、密文与指纹不得写入日志、回执或工单。

## 四个独立密钥域

| 域 | 当前配置字段 | 加密内容 | 解密消费者 |
| --- | --- | --- | --- |
| `equipment` | `equipment_data_key_id` / `equipment_data_key` | `equipment_secrets` 的装备短时 key 信封；寄售 `consignment_registration_secrets` 的活动登记信封（只计未退休的行）与 `consignment_replay_keys` 的逻辑重放比较钥包装 | Public、Admin、Worker |
| `user_login` | `user_login_data_key_id` / `user_login_data_key` | `user_login_key_envelopes` 的 MoogleMail 登录 key 信封，以及 `user_admin_commands` 中持久化的命令响应信封 | Admin、Worker |
| `credential` | `credential_data_key_id` / `credential_data_key` | `credential_keys` 的外部 Cookie 信封；寄售 `consignment_reservation_secrets` 的预约码密文与 `mail_evidence_envelopes` 的受保护证据密文（均只计未退休的行）；`consignment_right_notice_outbox` 中仍带密文（`sealed_payload` 非空）的权利通知挑战码 | Public（已配置时）、Admin、Worker |
| `mail_diagnostics` | `mail_diagnostics_data_key_id` / `mail_diagnostics_data_key` | MoogleMail 加密诊断归档 | Worker、`auction-cli mail export-evidence` |

规则：

1. 每个域使用独立的 32 字节随机材料（标准 Base64，`openssl rand -base64 32`），不同域不得复用。
2. 新写入永远使用该域的当前密钥；信封记录自己的 key ID。
3. 解密只在该域的密钥环内按信封 key ID 解析；未知 key ID 直接失败，不回退到当前密钥，也不跨域尝试。
4. `mail_diagnostics` 未配置时，诊断归档沿用 `credential`、缺失再沿用 `equipment`（历史部署兼容）；配置后新归档写入独立域，历史归档仍按文件头 `key_source` 选择对应域密钥解密。

## 处置证明签名密钥

寄售 Take / Return 证明另用一组独立的 HMAC-SHA256 密钥签名，配置为
`consignment_proof_signing_key_id` / `consignment_proof_signing_key`，旧密钥放在
`[[consignment_proof_signing_previous_keys]]` 的 `id` / `key` 中。它与四组数据密钥用途不同、材料不得复用；
未配置时适配器不签名，Worker 会把证明按证据不足隔离，不会放行为 `take_proven` / `return_proven`。

签名覆盖 `(work_id, decision_id, delivery_id, fence, attempt_id, action, validator_version, proof_digest)`
并用域分隔符 `auction/consignment/disposition-proof-signature/v1`；存储只按 key ID 在同一密钥环内验证，
未知或已移除的 key ID 失败关闭。轮换时先把原当前密钥移入旧密钥数组，三角色同时更新后旧在途证明仍可验证；
确认不再有旧 key ID 的证明后再移除。

## 轮换步骤

1. **生成新密钥**：`openssl rand -base64 32`，并选定新的 key ID（1–64 字节，字母数字开头，可含 `.`、`_`、`-`）。
2. **把原当前密钥移入旧密钥数组**，带上停止写入的时间：

   ```toml
   equipment_data_key_id = "equipment-2026-11"
   equipment_data_key = "<新密钥>"

   [[equipment_previous_data_keys]]
   id = "equipment-2025-11"
   key = "<原密钥>"
   retired_at = "2026-11-05T00:00:00Z"   # RFC 3339，不得在未来
   ```

   同样形状的数组：`user_login_previous_data_keys`、`credential_previous_data_keys`、`mail_diagnostics_previous_data_keys`。

3. **三角色同时更新**并 `auction-cli config check --strict`。该检查会拒绝成对缺失、未知字段、非法 key ID、重复 key ID、与当前密钥冲突、旧密钥材料与当前或其他旧密钥重复、跨域或与处置证明签名密钥复用标识或材料，以及未来的 `retired_at`。
4. **核对状态**：`auction-cli keys status --strict`。任一信封仍引用未配置的 key ID 时该命令以非零退出。
5. **离线重加密**：先演练，再写入。

   ```bash
   # 演练：只解密并验证，不写库
   auction-cli keys reencrypt --domain credential
   # 写入：逐行 CAS（旧 key ID 必须匹配）替换，并追加审计
   auction-cli keys reencrypt --domain credential \
       --apply --actor ops@example --receipt /var/lib/auction/keys/credential-20261105.json
   ```

   `--domain` 省略时依次处理 `equipment`、`user_login`、`credential`。`equipment` 依次扫描并重加密 `equipment_secrets`、未退休的 `consignment_registration_secrets` 与 `consignment_replay_keys`（重包装同一逻辑比较钥并绑定其 ID，账本无需重算）；`--apply` 写入完成后还会复核装备域零旧钥引用（仍有旧引用即在 `conflict` 阶段失败关闭）。`user_login` 同时重加密 `user_login_key_envelopes` 与 `user_admin_commands` 中持久化的命令响应信封；两类信封都完成后旧 key 才无引用。`credential` 依次处理上表列出的四处来源；权利通知 outbox 只改写密文三列（`sealed_payload`、`nonce`、`encryption_key_id`），按挑战行冻结的 AAD 解封后以当前 key 重封并复核，明文、AAD 与其余列不变，已发出或结果未知的通知同样重封（不会因此重发）。命令可重复执行：第二次扫描不再发现旧 key 的信封，`rewritten` 为 0，回执仍会生成（幂等）。任何信封在重加密期间被并发改写都会中止并提示重新运行。

   `--apply` 必须同时提供 `--receipt` 与 `--actor`（缺一即参数错误）。回执路径必须是绝对路径、父目录禁止 group/other 写入且文件尚不存在；`--actor` 须为 1–128 字节、首尾无空白且不含控制字符的单行文本。这些参数、`SUDO_USER` 与全部目标域的密钥环都在连接数据库之前核对，任一无效时不改写任何信封。改写中途失败时，已提交的改写不会回退：命令照常写回执（`outcome = partial`）并为已改写或最后一次写回结果未知的域追加审计，然后以原错误退出；修复原因后用新的回执路径重新运行即可继续处理剩余信封。
6. **再次核对**：`auction-cli keys status --strict`，确认各域只剩当前 key ID，且旧 key 的 `still_referenced` 为 `false`。轮换 `equipment` 域并准备移除旧钥前，另执行 `auction-cli keys status --require-current-equipment`：在停机窗口内确认装备域零旧引用，并用只含当前 `equipment_data_key` 的密钥环逐条开封复核三处来源的全部信封（输出 `old_references = 0` 与按来源统计的 `verified` 计数）。

回执（`auction-key-reencrypt-receipt-v2`）与审计元数据**不含任何 key ID**（不记录当前 key ID 或来源 key ID），只包含格式、回执 UUID、是否写入、起止时间、各域扫描/重写总计与按来源表记录的 `sources.<表>.{scanned, rewritten}`（`equipment` 与 `credential` 域即使某张来源表为空也固定写出零计数）、本机有效 UID，以及结果字段：

| 字段 | 含义 |
| --- | --- |
| `outcome` | `completed`：全部目标域处理完；`partial`：中途失败，计数只含已确认提交的改写（`write` 阶段失败时最后一条写回结果未知，实际改写数可能多 1） |
| `failure` | 成功为 `null`；`partial` 时为 `{domain, stage}`，`stage` 是固定分类 `scan`（读取信封页）、`reseal`（解密或重新封装）、`write`（写回，结果可能未知）或 `conflict`（CAS 未命中，信封被并发修改），不含错误原文 |
| `domains.<域>.sources.<表>.{scanned, rewritten}` | 按来源表统计的扫描与重写数量 |
| `domains.<域>.complete` | 该域是否处理完；未进入的域不出现 |

审计动作为 `system.data_key_reencrypt`，`entity_type = data_key`，`entity_id` 为域；完整处理的域都记一条（含 0 次改写的幂等重跑）；中途失败的域在已有改写提交时记一条，在写回阶段失败时即使确认的改写数为 0 也记一条：写回是单条自动提交的 UPDATE，服务端提交后连接中断时命令只看到错误，那条信封已换成当前 key，重跑不会再扫描到它。metadata 同样不含任何 key ID，只含 `sources`、`scanned`、`rewritten`、`outcome`（`completed`/`partial`）、`failure_stage`（完整处理的域为 `null`；为 `write` 时 `rewritten` 可能比实际少 1）、`receipt_id`、`receipt_sha256`、`receipt_written` 与 `actor`。回执写不进去时审计照常追加，命令返回合并后的两段原因。

## 旧密钥保留期

- `retain_until` 恒等于 `retired_at + 12 个月`（`DATA_KEY_RETENTION_MONTHS`），与最长备份保留期一致；配置不提供更短的覆盖值。
- 旧密钥在 12 个月内**必须**保留在密钥环中，即使数据库已无引用：备份与恢复可能带回旧信封，PITR 后仍需要它解密。
- `auction-cli keys status` 会列出每个旧 key 的 `retired_at`、`retain_until`、`still_referenced` 与 `removable`。只有 `removable = true`（超过保留期且无引用）才允许从配置删除；`retain_until` 只是下限，备份保留期从各份备份的创建时刻起算，删除前还须确认没有仍需该旧密钥解密的未到期备份。
- `--strict` 在两种情况下失败：存在引用未配置 key ID 的信封；或已过保留期却仍有引用的旧 key。第二种情况必须先完成重加密。
- 诊断归档是一次写入的加密证据文件，命令不会重写它们。旧 `credential`/`equipment` 密钥至少要保留到对应归档超过 `diagnostics.retention_days`（上限 365 天）；12 个月下限覆盖该窗口。

## 外部 Cookie 轮换

Cookie 本身不是数据密钥，但同样需要明确流程：

1. 在来源站点重新登录，取得新的 Cookie 值；不要复用旧会话。
2. 停止依赖该凭据的 Worker 能力（MoogleMail 收件/发送、论坛同步），避免读到半更新状态。
3. 用 `auction-cli credential import` 从 stdin 写入新 Cookie（不经命令行参数或环境变量），会重新密封当前 `credential` 密钥并记录审计。旧的 `credential_keys` 行随后应为 `disabled`/`invalid`，或由 Admin 处置。
4. 重启 Worker，确认 `credential_invalid` 告警消失、readiness 正常，并完成一次真实收发/读取验证。导入成功不等于远端认证成功。
5. 若轮换期间同时更换 `credential_data_key`，先完成上文的信封重加密，再更新 Cookie；两者顺序不可颠倒，否则旧 Cookie 信封可能在 Worker 重启前无法解密。
6. 论坛与邮件 Cookie 分属不同 `credential_kind`，可以独立轮换；`shared` scope 的记录会被两个世界共同使用，轮换前确认没有第二个世界仍引用旧值。

## 本地演练

`--apply` 会写库，只能在明确窗口内执行。演练请使用隔离的 PostgreSQL 18 与停机的 Worker，并在演练记录中保留非秘密元数据与回执计数，验证：

1. 演练模式下 `rewritten = 0`，且所有候选信封都能用旧 key 解密。
2. 写入模式回执的 `rewritten` 等于候选数量，第二次运行 `scanned = 0`。
3. 移除旧 key 后仅保留新 key 的进程仍能读取全部信封。
