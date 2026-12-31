# PostgreSQL 迁移

[docs/README.md](../../docs/README.md) · [docs/contracts/database.md](../../docs/contracts/database.md) · [crates/auction-storage/README.md](../../crates/auction-storage/README.md)

本目录是 Auction schema 的唯一定义。迁移文件在编译期由 `sqlx::migrate!` 内嵌进各二进制，并由 `auction-cli db migrate`（或 `service start/restart`、合并部署首次初始化）在 SQLx 迁移锁内执行。目标数据库为 PostgreSQL 18。

## 规则

1. **只追加。** 已发布的迁移文件永远不能修改、重命名或删除——数据库按版本记录 checksum，任何改动都会让已部署环境的迁移校验失败。修正错误只能新增迁移。“已发布”指文件已存在于任一 `v<版本>` 发布 tag；CI 的 `published-migrations` 检查逐字节比对 tag 与当前工作树，发布工作流在构建前强制执行。尚未进入任何发布 tag 的迁移不受此限：`000117`–`000161` 在 v0.1.9 发布前做过一次就地收敛（只删除被后文覆盖的中间版本文本，最终 schema 与 116 起的升级结果逐字节不变），此前应用过这些版本的本机、预发布或测试库及其备份须重建，因为它们记录的 checksum 已不同。
2. **命名**：`NNNNNN_<snake_case 描述>.up.sql`，编号连续递增；只有向前迁移，没有 `down` 文件。
3. **一个迁移一个主题**，文件开头用中文注释说明目的、owner 与不变量。
4. **不静默改写历史事实。** 修复数据时只修复有确凿证据的部分（例如能由追加式事实重建的投影），无法证明的保持原样并留给人工核对；需要前置条件时在迁移内检查并以明确的错误终止（`RAISE EXCEPTION`），而不是猜测。
5. **并发安全**：修改被运行中进程写入的表时，先 `LOCK TABLE … IN SHARE ROW EXCLUSIVE MODE` 等方式阻止并发写，再检查与改写。迁移本身只在停机门禁下执行。
6. **约束在数据库层强制**：状态闭集、金额范围、互斥字段、只追加（触发器）等规则写成 CHECK、唯一约束或触发器，不只依赖应用代码。
7. **同步更新**：每次新增迁移都把[ops/deploy/retention-policy.v2.json](../../ops/deploy/retention-policy.v2.json)的 `database_schema_version` 更新为新的最高版本（否则 `auction-cli db inventory`、`db retention-dry-run` 与 `db retention-purge` 拒绝运行）；新增表还须加入对应数据族；同步[docs/contracts/database.md](../../docs/contracts/database.md)。
8. **运行账号授权**：迁移 `000081` 起 Public/Admin/Worker 共用的 `auction_runtime` 只有读取面与显式写入面，权限矩阵见[docs/contracts/database.md#数据库账号与权限](../../docs/contracts/database.md#数据库账号与权限)。owner 之后新建的表默认只获得 `SELECT`（序列 `USAGE`/`SELECT`），因此**新增表或新增写入面的迁移必须按该矩阵显式 `GRANT`**，授权对象固定为 `auction_runtime`。新增写入面还必须加入 `public.apply_auction_runtime_privileges()` 并重新执行该函数。普通可变表加入整表授权列表；按列控制的投影在统一撤权并恢复 `SELECT` 后单独授权。恢复不带原 ACL 时靠该函数重建写入面。函数级授权同理：迁移对函数写的 `REVOKE … FROM PUBLIC` 或 `GRANT EXECUTE` 必须在同一迁移里并入该函数（`000163` 补齐了此前散落的 19 处），否则 `--no-privileges` 恢复后该函数回到 PUBLIC 可执行；测试 `postgres_runtime_privileges_replay_rebuilds_every_migrated_acl` 比对迁移后与模拟恢复并重放后的全部 ACL。
9. **部署顺序**：迁移若要求旧 Worker 先停止（例如新增发送证明字段），在文件注释中写明；分体部署的 `service restart` 与合并部署的停服迁移都满足这一点。
10. **兼容登记**：075 起每个文件在自身事务末尾恰好登记本版本一次；规范与默认 breaking 规则见下节，CI 静态门禁强制。

## 兼容分级与登记

001–074 保持原文件，不回填兼容表；缺行即 `breaking`。075 建立只追加登记表并将自身登记为 `breaking`。后续迁移默认采用 `breaking`，只有证明旧程序读写不受影响的纯新增才可选择 `compatible`：

| 情况 | 等级 |
| --- | --- |
| 纯新增表、列、普通索引，旧程序不读取、不依赖且读写结果不受影响；新增列允许旧写入省略，新表自身保护约束不改变旧业务 | 可经审阅声明 `compatible` |
| 收紧约束、新增会拒绝旧写入的唯一性要求、修改既有触发器、改变冻结策略或要求停止旧角色以防行为冲突 | `breaking` |
| 删除、改名、改变类型或既有读写语义，无法证明兼容 | `breaking` |
| 放宽 CHECK 后会写入旧程序无法解析的新状态、种类、失败码、告警来源或策略版本 | `breaking`；只有旧程序对未知值已有明确容错证据才可另行评估 |

069 放宽快照闭集但旧程序不认识新竞价策略，071 冻结旧补偿池写入，均属于 `breaking`。注释须说明 owner、保护的不变量、等级依据和必要停机顺序；兼容承诺要覆盖实际允许回退的旧程序范围，不能只考虑最新程序。

`compatible` 不是只靠审阅：`mise run test-db-compat`（在 `mise run test-db` 与 CI 测试作业中运行）沿迁移链在 V-1 捕获旧程序依赖的契约、权限与旧版语句结果，执行 V 后要求不收缩；新增 NOT NULL 列、删除或改类型、改变既有约束/触发器语义、收回权限都会指出具体迁移。把迁移写成真正的纯新增是让该门禁通过的唯一正确方式，不要为通过而修改夹具的基线。

每个新文件的最后一条顶层 SQL 固定为以下单行 VALUES 形式，版本使用文件编号对应的十进制整数，等级必须显式填写：

```sql
INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (76, 'breaking');
```

不要手工 BEGIN/COMMIT/ROLLBACK，不使用 `-- no-transaction`；SQLx 将文件 SQL、登记与本版本迁移成功记录同事务提交。禁止 upsert、INSERT SELECT、多行或过程内登记；等级事实不能 UPDATE/DELETE/TRUNCATE。修正追加新迁移，不编辑已发布 SQL 或历史等级。

`bash ci/checks/check.sh migration-compatibility` 已纳入 `all` / `mise run verify`，词法及正则约束见[ci/checks/README.md#迁移兼容登记](../../ci/checks/README.md#迁移兼容登记)。门禁只验证登记格式，兼容声明仍须审阅。readiness 判定由[docs/contracts/database.md#迁移兼容登记与就绪](../../docs/contracts/database.md#迁移兼容登记与就绪)定义，程序回退步骤见[ops/deploy/RECOVERY.md#程序回退](../../ops/deploy/RECOVERY.md#程序回退)。

## 执行兼容层

少数早期迁移的原文在新版 PostgreSQL 或新的执行环境下需要微调。[crates/auction-storage/src/database/migrations](../../crates/auction-storage/src/database/migrations)为它们提供“执行视图”：保留文件原 checksum，只对固定描述、原片段与出现次数做限定替换：`000005`/`000015` 给保留字别名改名，`000044` 在修改用户时间戳前立即执行排队的延迟约束，`000047` 为保留字列名 `authorization` 加引号。仅 `000005`/`000015` 额外接受已经部署的固定别名修正版 SHA-384；`000044`/`000047` 仍只接受原文件 checksum，其他差异均失败关闭。

## 索引

当前 head 为 `000179`（`preset_rules_korean_final_phase`，`compatible`：只对从未编辑过的韩语预置规则补上“最终阶段不会恢复 Slow”并升一个版本，不改结构与权限），前一版 `000178`（`funding_entries_source_index`，`compatible`：只新增部分索引 `settlement_funding_entries_source_idx`，旧程序读写结果不变），再前一版 `000177`（`consignment_return_intake_same_mid`，`breaking`：`consignment_return_intakes` 摘除 `c6_intake_mail_distinct_ck`，以 `NOT VALID` 加入 `c6_intake_mail_same_ck`（`external_mid = sent_mid`），不改写存量行；旧程序的接管判定只放行退件 MID 与 Sent MID 不同的形状，这类写入被库拒绝；不能就地换回旧程序，回退说明见[ops/README.md#寄售市场的停用与恢复](../../ops/README.md#寄售市场的停用与恢复)），其前为 `000176`（`funding_collection_reserves`，`compatible`：只新增只追加表 `settlement_funding_collection_reserves` 及其插入守卫与触发器，不改既有对象；旧程序不读不写该表，对已登记预留的在途 COD 仍按最近一次来源拒绝入账，失败关闭）；head 与[ops/deploy/retention-policy.v2.json](../../ops/deploy/retention-policy.v2.json)的 `database_schema_version` 一致；新增迁移必须同时推进这两处。

各迁移的主题、owner 与不变量写在文件开头的中文注释里（规则 3），按编号浏览本目录即可；`000001`–`000116` 随 v0.1.8 发布，`000117` 起是寄售、审计加固与运维补充。
