# 备份与恢复手册

[docs/README.md](../../docs/README.md) · [ops/README.md](../README.md) · [apps/auction-cli/README.md](../../apps/auction-cli/README.md) · [docs/contracts/database.md](../../docs/contracts/database.md)

本手册描述 PostgreSQL 数据的备份、校验、恢复与破坏性重建。命令参数的完整说明见[apps/auction-cli/README.md#备份与恢复](../../apps/auction-cli/README.md#备份与恢复)。所有写数据库的步骤都要求先停止三个角色（停机门禁），并在维护窗口内执行。

## 原则

- **备份 = archive + manifest（+ 可选范围证据）。** `backup create` 生成 `<名称>.dump`（`pg_dump` 自定义格式）与 `<名称>.dump.manifest`（格式 `auction-postgres-backup.v1`：archive SHA-256、库名摘要、schema 版本、创建时间）。启用 `[backup.scope]` 时还生成 `<名称>.dump.scope.bundle.age` 与 `<名称>.dump.scope.json`，四者必须一起保存；范围密文只用离线私钥解密，sidecar 只含摘要与相对路径。manifest 没有数字签名，存储的访问控制与不可变性由部署方负责。
- **恢复只进入空库。** `backup restore` 不删库、不清理 schema、不终止连接，也不会覆盖非空库；需要替换现有库时先用 `db rebuild --mode empty-for-restore` 准备同名空库。
- **破坏性操作必须显式确认并留回执。** `db rebuild` 默认只读演练；只有 `--execute` + 逐字确认短语 + 新回执路径同时成立才会 `DROP DATABASE`。
- **未知结果不能当作未执行。** 回执中 `null` 表示无法确认（例如 DROP 的响应丢失），此时保持停机、人工核对数据库与备份，不要盲目重试。
- 证据文件（archive、manifest、预检、回执）只写入新文件（不覆盖）、权限 0600，父目录必须禁止 group/other 写入。建议使用专用目录：`install -d -m 0700 /var/backups/auction`。

## 例行备份

```bash
auction-cli --config-dir /etc/auction backup create --database auction \
  --output /var/backups/auction/auction-$(date +%Y%m%d-%H%M).dump
auction-cli --config-dir /etc/auction backup verify --database auction \
  --manifest /var/backups/auction/auction-<时间>.dump.manifest
```

- 备份不要求停服（`pg_dump` 读取一致性快照），但若备份期间发生迁移（schema 版本前后不一致），archive 会被丢弃并报错。
- 需要一个“确定的恢复点”（例如升级前）时，先停服再备份：`auction-cli service stop` → `backup create` → 升级 → `service start`。
- 依赖部署环境 `PATH` 中的 `pg_dump`/`pg_restore`，主版本不得低于服务器（18）。
- `backup verify` 不连接数据库，可在异地存储上离线校验。

## 定时备份

发布包含 `systemd/auction-backup.*`、`auction-wal-upload.*` 与 `auction-base-backup.*` 模板；timer 的 `ExecStart` 调用 `backup scheduled`，旧 CLI 必须先升级。以下在解压后的发布包根目录以 root 执行：

```bash
install -d -o auction -g auction -m 0700 /var/backups/auction/scheduled /var/lib/auction/backup
install -m 0644 systemd/auction-backup.service.example /etc/systemd/system/auction-backup.service
install -m 0644 systemd/auction-backup.timer.example /etc/systemd/system/auction-backup.timer
sudo -u auction /opt/auction/bin/auction-cli --config-dir /etc/auction config check --strict
systemctl daemon-reload && systemctl enable --now auction-backup.timer
```

合并部署把 `--config-dir` 改为 `/var/lib/auction/config`。两个目录须私有且不重叠；普通参数在 `common.toml [backup]`（见[定时备份策略](../config/README.md#定时备份策略)），下一次 CLI 调用生效。停用 `systemctl disable --now auction-backup.timer`，正在执行的 oneshot 不自动停止。

timer 选每日 UTC 03:15（随机延迟 ≤15 分钟、CLI 最多两小时），避开默认周五 00:00 开拍、周六 12:00 名义结束与 Final 提前 900 秒的结算高峰；软截止、自定义排期与 `Persistent=true` 补跑可能改变重叠，按实际时段调整。`Persistent=true` 只补一次错过的唤醒。

任务先取状态目录独占锁再收口上次运行，取锁失败只写 stderr 并退出 3。持锁后只加载 Worker 及其引用文件并校验备份策略；总预算默认 7200 秒，create/加密/旧项重试/日与月上传共用，到期写 failed 并退出 3（service 的 130 分钟预算另给终态同步与打卡）。磁盘在 create 前后检查并预留密文空间，暂存目录须与输出同文件系统。

本地保留默认最近 7 份（本次已校验 + 6 份合格旧备份）；清理只认同一输出目录、库名摘要、scheduled 命名与 completed 回执，并检查已校验标志、文件身份与 owner-only 权限；启用异机时还要求已校验的 daily 副本。旧 failed/interrupted 上传项重试成功后追加 `offsite/completed/<run_id>.json`，不改写原回执。异机长期失败导致累积并最终 `disk_low`，属失败关闭；修复上传或扩容，不扩大删除范围。

回执在 `<state-dir>/receipts/<run_id>.json`（`auction-backup-run.v1`，字段见[apps/auction-cli/README.md#定时备份](../../apps/auction-cli/README.md#定时备份)），0600、原子发布、终态不可变；运行中为 `<state-dir>/running.json`。强杀/断电可能来不及写终态，下一次运行对残留记录追加 interrupted；无效记录改名保留为 `running.invalid-*.json` 并写入 `recovery_warnings`。回执只有阶段与固定错误码，同一错误码下的具体原因在 journal 中同一 `run_id` 的 `backup run_id=… stage=… detail=…` 行（单行、已脱敏）。

| 回执错误码/现象 | 排查 |
| --- | --- |
| `config_error` | 以 auction 账号 `config check --strict`，检查文件与权限；不要粘贴敏感 TOML |
| 取锁失败 / `output_lock_busy_or_invalid` | 查并发 scheduled 与同一状态/输出目录；不要删锁文件代替核对 |
| `disk_low` / `disk_check_failed` | 检查文件系统与水位；保留恢复点 |
| `create_failed` / `verify_failed` | 按回执的 `run_id` 查 journal 中的 `detail=` 行（库名不一致、备份期间 schema 变化等原因都在这里）与 pg_dump/pg_restore 自身输出；查 PG18 客户端与连接条件；新运行保留旧失败记录 |
| `offsite_preflight_failed` | 检查 `age --version` 与执行权限；发生在 pg_dump 前 |
| `offsite_encryption_failed` / `offsite_local_read_failed` | 核对公钥、暂存权限与磁盘；不丢弃已封存密文 |
| `offsite_access_denied` / `offsite_transport_failed` / `offsite_daily_failed` | 检查令牌、endpoint、网络与 bucket lock；下次自动用原密文重试 |
| `offsite_retry_failed` / `offsite_state_failed` | 核对状态目录与 failed_items；状态目录不可写则停止推进 |
| `offsite.skipped_pending` 非空 | 按原因码核对原 pending、回执与密文；不符则保留告警并跳过 |
| `offsite_object_conflict` / `offsite_monthly_failed` / `offsite_remote_record_invalid` | 核对完成记录与密文；禁止覆盖、删除或换名 |
| `retention_failed` | 核对回执、权限与文件身份；工具不删不明文件 |
| `timeout` | 核对备份大小与资源后调整预算；systemd 上限应更长 |
| `recovery_warnings` / `recovery_failed` / `receipt_failed` | 检查 `running.invalid-*.json`、状态/回执目录读写与磁盘；修复后重试 |

外部打卡当前缓启用（地址为空不发请求）。启用后 CLI 先发布终态回执，再向成功/失败地址发一次 HTTPS GET（无 Cookie、不跟随重定向、不读代理、连接三秒总预算五秒、不重试）；回执只存 `heartbeat_configured`，状态只经 stderr 进 journal，失败不改备份结果。

## 数据库之外的备份范围

数据库 archive 只恢复数据；重建一台主机还需要运行配置、邮件诊断证据与部署回执。启用 `[backup.scope]` 后，`backup create` 与 `backup scheduled` 会把这三类材料打包成一个 age 密文，并与数据库恢复点配对：

| 文件 | 内容 |
| --- | --- |
| `<archive>.scope.bundle.age` | age 公钥加密的打包文件；格式 `auction-backup-scope-bundle.v1`，逐条记录绑定相对路径、字节数与内容摘要 |
| `<archive>.scope.json` | 格式 `auction-backup-scope.v1` 的公开 sidecar：密文/明文摘要、字节数、文件数、来源类型与最多 256 条文件相对路径；不含绝对来源目录、公钥或文件内容 |

规则与边界：

- 运行配置只纳入本轮实际加载到的文件（角色、`common_file`、敏感文件、可选 runtime 文件），不递归配置目录；owner 凭据、维护凭据与同目录其它文件不会被自动带走。
- 邮件诊断证据来自 Worker `[mooglemail.diagnostics].directory`，目录尚不存在时按空集合记录；诊断文件本身已是认证加密的证据格式。
- 部署回执由 `auction-cli service start/restart` 与 `deploy`/`rollback` 追加到 `<state-dir>/receipts/<receipt_id>.json`（格式 `auction-deployment-receipt.v2`，此前的 `.v1` 回执原样可读），并由 `[backup.scope].deployment_receipts_dir` 指向该目录纳入范围；目录必须存在且为绝对路径。
- 范围内容一律加密，即使异机副本关闭也一样；因此启用范围时 `age_recipient` 必填，且 PATH 中必须有 `age`。明文只存在于输出目录内的 0600 临时文件，封存后被主动删除；创建中途被杀可能留下 `.partial`，人工确认后删除，不能把它当作恢复材料。
- 超过 `max_files`、`maximum_total_bytes`、单文件 64 MiB、符号链接、特殊文件、非 UTF-8 名称或控制字符时失败关闭，不做部分范围备份；失败阶段为 `scope`、错误码为 `scope_failed`，此时 archive/manifest 已存在但缺少 sidecar，不能当作完整恢复点。
- 启用异机副本时，daily/monthly 的完成记录各自带 `scope`（密文与 sidecar 两个对象）；sidecar 最后上传，便于下载侧先核对摘要。旧待上传项没有范围对象时照常完成。
- 本地保留清理只在回执的 `archive.scope` 与本机文件身份一致时删除这两个文件；身份不符或删除失败时保留并记录 `remove_failed`。对应的空锁文件 `.<archive>.scope.lock` 在 archive 淘汰后一并清理。

恢复校验：

```bash
# 离线或隔离主机；identity 是离线托管的 age 私钥
auction-cli backup scope-extract \
  --manifest /srv/restore/scheduled-<时间>-<run_id>.dump.manifest \
  --database <原库名> \
  --identity /offline/age-identity.txt \
  --output-dir /srv/restore/scope-<时间> \
  --receipt /srv/restore/scope-<时间>.json
```

命令先执行与 `backup restore` 相同的恢复点校验（archive、manifest 与范围 sidecar），把密文解密到输出目录内的私有临时文件，核对整体明文摘要、文件数与 sidecar 逐条摘要，全部通过后才按 `runtime_config/`、`mail_diagnostics/`、`deployment_receipts/` 写入每个文件。目标目录必须不存在或为空，文件以 0600 新建、不覆盖；临时明文在校验后删除。输出的回执只含摘要、来源类型、文件数与目录，不含文件内容或绝对来源路径。

人工核对：把解出的配置与当前部署逐项比对（连接目标、监听、密钥“是否配置”、运行时开关），确认部署回执中的程序摘要、迁移版本、恢复点标识与时间同实际部署一致（用 `auction-cli service receipt list/show` 对照）；邮件诊断证据只在需要排查投递时按原加密格式读取。解出的运行配置含数据库口令、R2 令牌与邮件凭据，只能留在离线或隔离主机，不得进入日志、ticket、聊天或 Git。恢复数据库仍按[恢复流程](#恢复流程)执行，不能用范围材料替代 archive 恢复或外部历史核对。

月度恢复演练回执的归集与 `restore_drill_overdue` 检查见[演练](#演练)。

## WAL 归档与时间点恢复

目标：RPO ≤ 5 分钟（`archive_timeout = 300`）、RTO ≤ 2 小时，可恢复到过去 14 天内任一时刻；WAL 与基础备份保留 21 天，同时保有 3 份基础备份。R2 使用独立前缀 `<prefix>/wal/` 与 `<prefix>/base/`，生命周期与 bucket lock 均为 21 天，与日/月备份互不影响。当前交付 `archive_command` 调用的 `wal archive`（zstd + age + fsync 暂存）、每周 `wal base-backup`（`pg_basebackup` 物理备份）与 `wal upload`（R2 上传、长度与完整 SHA-256 校验）；WAL 校验后删本地副本，基础备份本地保留 3 份。归档、上传与暂存指标和外部打卡尚未实现，靠 `pg_stat_archiver`、systemd 状态与磁盘观察。

### 组成与数据流

1. archiver 在段写满或 `archive_timeout` 到期后执行（postgres 账号，不读敏感 TOML；公钥写在参数中）：

   ```conf
   archive_command = '/opt/auction/bin/auction-cli wal archive --staging-dir /var/lib/auction/wal-staging --recipient age1<收件人公钥> %p %f'
   ```

   命令把 zstd 流经 `age --encrypt` 写入 `<段名>.zst.age`，fsync 文件与目录后发布 `<段名>.zst.age.manifest.json`（`auction-wal-archive.v2`：段名、源字节数/mtime/SHA-256、密文长度/SHA-256、归档时刻）。失败返回非零由 PostgreSQL 重试；同段源字节数、mtime 与源 SHA-256 全部一致时才输出 `already_archived`，不重复加密。v1 manifest 仍可解析，但缺少源摘要，不能证明重复身份；已有 v1 证据遇到同名段时失败关闭，须由操作者核对后处理。

2. `auction-base-backup.timer` 每周以 postgres 账号执行 `wal base-backup`（本机 socket、peer 认证；账号须有 `REPLICATION` 或超级用户，集群不能有额外表空间）。
3. `auction-wal-upload.timer` 每 5 分钟以 auction 账号运行 `wal upload --budget-seconds 300`。单份密文无法在预算内上传时同时调大 `--budget-seconds` 与 service `TimeoutStartSec`。

归档与 manifest 格式、重复归档判定、上传顺序与持久证据、旧版 v1 证据、本地保留与报告字段见[apps/auction-cli/README.md#wal-归档每周基础备份与上传](../../apps/auction-cli/README.md#wal-归档每周基础备份与上传)；失败处置见[验证与失败处置](#验证与失败处置)。

### 启用顺序

以下路径按分体部署书写。合并部署先按[合并部署的 WAL 路径](#合并部署的-wal-路径)替换，否则第 5 步会因权限失败。

1. 安装包含 WAL 子命令的 `auction-cli`。
2. 在 postgres 账号 PATH 中安装 `zstd`、`age`、`pg_basebackup`（PG18），确认可执行且可运行 `/opt/auction/bin/auction-cli`。
3. 建暂存目录 `postgres:auction 2770`（setgid），例如 tmpfiles 的 `d /var/lib/auction/wal-staging 2770 postgres auction - -`。
4. 以 auction 账号 `config check --strict`，确认 `[backup.offsite]` 已启用且令牌可写两个前缀。
5. 手工验证归档与上传（不改 `archive_mode`）：

   ```bash
   sudo -u postgres /opt/auction/bin/auction-cli wal archive \
     --staging-dir /var/lib/auction/wal-staging --recipient age1<收件人公钥> \
     /path/to/pg_wal/000000010000000000000001 000000010000000000000001
   sudo -u auction /opt/auction/bin/auction-cli --config-dir /etc/auction wal upload \
     --staging-dir /var/lib/auction/wal-staging --budget-seconds 300
   ```

   重跑归档须输出 `already_archived` 并退出 0；重跑上传须报 `already_present` 或空集合。
6. 手工验证基础备份与上传：`sudo -u postgres … wal base-backup …` 输出 `status = created`，上传报告 `base.uploaded` 或 `base.already_present`，R2 `<prefix>/base/<ID>/` 三份对象齐全。同一天再次运行会创建新 ID，保留策略只在超过 3 份时删除最旧完整副本。
7. 安装并启用 `auction-wal-upload.*` 与 `auction-base-backup.*`；只启用基础备份 timer 而不启用上传 timer 时，基础备份只在本地暂存。
8. 以上全部通过后，才在停机门禁允许的窗口设置 `archive_mode = on`、`archive_timeout = 300` 并重启 PostgreSQL；不能用 `pg_ctl reload` 代替。

### 合并部署的 WAL 路径

合并部署的 `/var/lib/auction` 归运行账号且为 0700（`auction-server.service` 的 `StateDirectoryMode`，其中有配置与敏感文件），postgres 账号不能进入其下的任何目录。不要放宽它的权限：手工 `chmod` 会在下次服务启动时被 systemd 改回，之后 `archive_command` 持续失败、`pg_wal` 增长直到磁盘写满。暂存目录改放在它之外，一次性建立：

```bash
install -d -o postgres -g auction -m 2770 /var/lib/auction-wal
```

本章其余步骤与命令中的 `/var/lib/auction/wal-staging` 一律换成 `/var/lib/auction-wal`，`--config-dir /etc/auction` 换成 `/var/lib/auction/config`。安装 unit 示例时同步修改：

| 位置 | 修改 |
| --- | --- |
| `postgresql.conf` 的 `archive_command` | `--staging-dir /var/lib/auction-wal` |
| `auction-wal-upload.service` | `ExecStart` 的 `--config-dir` 与 `--staging-dir`；`ReadWritePaths=/var/lib/auction-wal` |
| `auction-base-backup.service` | `ExecStart` 的 `--staging-dir`；`ReadWritePaths=/var/lib/auction-wal` |
| `auction-alert-report.service` | `ExecStart` 的 `--config-dir`；启用 WAL 后追加 `--wal-staging-dir /var/lib/auction-wal` |

`ReadWritePaths` 必须替换而不是追加：其中的路径不存在时 systemd 拒绝启动 unit。启用 `archive_mode` 之前，以 `sudo -u postgres test -w /var/lib/auction-wal` 确认 postgres 可写，并完成第 5、6 步的手工验证。

### 验证与失败处置

```bash
psql -d auction -c 'SELECT archived_count, failed_count, last_archived_wal, last_failed_wal FROM pg_stat_archiver'
systemctl list-timers auction-wal-upload.timer auction-base-backup.timer
systemctl status auction-wal-upload.service auction-base-backup.service
df -h /var/lib/auction/wal-staging
```

`failed_count` 持续增长表示 `archive_command` 失败（zstd/age 缺失、权限、目录不可写），此时 `pg_wal` 会增长；暂存长期非空表示上传器失败或未启用。R2 核对对象数量、最新段名与每个 base 目录的 `completed.json`；本机基础备份应稳定 3 组、每组密文 + manifest + `.upload.json`。

| 现象 | 处置 |
| --- | --- |
| `failed_count` 增长、`zstd 压缩失败`/`age 加密失败` | 以 postgres 手工执行 `wal archive`，核对 PATH、公钥与目录权限；修复后 PostgreSQL 自动重试，不要手工删 `pg_wal` |
| manifest 存在但密文缺失（`alert report` 给出 `wal_invalid_entries`） | 保留证据人工核对；确认密文不存在且段未被确认时，删除残留 manifest 让重试重新归档；段已被确认归档且远端也没有该对象时，时间点恢复在此段断开，核对后立即重做一次基础备份 |
| 同名段不同源内容 | 失败关闭不覆盖；核对段名复用或目录复制，保留全部证据 |
| `offsite_object_conflict` | 远端同名对象长度/摘要不同：保留本地密文，按[异机异常处置](#异机异常处置)核对，不覆盖或改名 |
| `pg_basebackup 失败` | 查 journal 的 stderr：连接、`REPLICATION`、额外表空间或 WAL 已回收；修复后手工重跑 |
| 基础备份 manifest 存在但密文缺失 | 失败关闭；确认密文不存在后删除残留 manifest 或整组，重新生成，不能补写 manifest |
| 密文 SHA-256 与 manifest 不一致 | 上传前失败关闭；该暂存项损坏，保留证据后由用户决定删除该组并重建 |
| `base.failed` 长期非空 | 按备份 ID 核对 R2 前缀、bucket lock 与令牌；本地副本保留，修复后自动对账 |
| 怀疑远端基础备份被删改 | 删除对应 `.upload.json` 后下一次运行会 HEAD + 完整回读；对象缺失时重新上传。远端只由 bucket 生命周期淘汰 |
| 暂存占满磁盘 | 先恢复上传；确需腾空间时按授权处理已上传且校验通过的对象 |
| 停止归档 | 先停 upload timer，再在停机窗口把 `archive_mode` 改回 `off` 并重启；未归档段留在 `pg_wal`，重启后继续尝试 |

### 时间点恢复

完整流程需要 R2 的一份基础备份与截至目标时刻的全部 WAL。在隔离 PG18 上完整演练该流程之前，恢复点以[定时备份](#定时备份)的日/月逻辑备份为主。

1. 在 `<prefix>/base/<备份 ID>/` 选备份，下载并核对 `completed.json`（`auction-base-upload.v1`、备份 ID、两份对象名/长度/SHA-256），再下载密文、manifest 与 `<prefix>/wal/` 中目标时刻之前且晚于备份起点的全部段；只有密文而没有完成记录时不能作为恢复点。
2. 在离线工作站用 age 私钥解密到 0700 目录，用 `wc -c` 与 `sha256sum` 核对记录与 manifest，再 `zstd -d` 还原 `base.tar` 与段文件名；不得在恢复机留下私钥或明文 WAL。
3. 展开 `base.tar` 为隔离实例数据目录（含备份期间 WAL），设置指向解密 WAL 的 `restore_command`、`recovery.signal` 与 `recovery_target_time`，启动并核对停止点。`-X fetch` 只含备份期间 WAL，之后仍依赖归档段。
4. 核对 schema/迁移版本、关键表与只读事实，按[外部历史核对](#6-外部历史核对与启动)排除备份后的邮件、附件与论坛写入；记录备份 ID、段范围、目标时刻、解密结果与耗时。一次完整演练后才计入可恢复性证据。

## 异机副本前置准备

以下步骤由用户执行。CLI 不生成或保存 age 私钥，不配置 Cloudflare 控制台，也不把托管材料装进数据库备份。

### 1. 离线生成与托管密钥

1. 在受信任的离线工作站安装 age，并在 0700 私有目录中执行下列命令。把私钥导入密码管理器，再保存一份加密离线介质副本；测试两处均能独立取回后，按本地安全流程移除工作副本。服务器只接收 `recipient.txt` 中的公钥，不接收 identity 文件或私钥口令。

   ```bash
   umask 077
   age-keygen -o backup-identity.txt
   age-keygen -y backup-identity.txt > recipient.txt
   ```

2. 与 age 私钥一起托管三组数据密钥：`equipment_data_key_id/equipment_data_key`、`user_login_data_key_id/user_login_data_key`、`credential_data_key_id/credential_data_key`。保存**标识、材料、用途、适用时间和历史版本**；三组互不复用，轮换后仍保留能解开保留期内旧备份的版本。数据库只保存密文，没有这些材料就不能恢复相应列。
3. 取回时先按备份日期与信封 key_id 选择历史版本，交叉核对密码管理器和离线副本中的清单；在隔离恢复机创建 0600 敏感 TOML，填入所需三组材料。age 私钥只在离线解密工作站使用，随后仅传递解密后的 archive/manifest 到隔离 PG18 主机。日志和演练回执只记录 key_id、取回是否成功及条数，不保存材料或解密明文。
4. 服务器通过受信任的软件包渠道安装主机 `age`，确认固定服务账号在 systemd PATH 中可执行 `age --version`。该命令会在每次启用异机的 scheduled 中、pg_dump 之前预检。实际加密使用公钥参数、关闭 stdin、不读取口令，不引入 Rust age crate。

### 2. 用户在 Cloudflare 控制台配置 R2

1. 创建专用 bucket，记录 S3 API 的 HTTPS 根 endpoint。统一选择普通配置的 `<prefix>`（例如 `auction`）；下面规则使用真实前缀，不使用占位文本。
2. 按下表为对象键前缀配置按对象年龄淘汰的生命周期和 bucket lock；启用备份之前核验规则已生效。`<prefix>` 为空时键直接为 `daily/`、`monthly/` 等，非空时为 `<prefix>/daily/`。锁定期不长于淘汰期，下表两者取相同天数。`<prefix>/wal/` 与 `<prefix>/base/` 由 WAL 上传器产生（见[WAL 归档与时间点恢复](#wal-归档与时间点恢复)），`base/` 下每个备份一个目录（`<prefix>/base/<备份 ID>/`）；默认 `archive_mode = off`，启用须按该节顺序执行。

   | 前缀 | 生命周期淘汰 | bucket lock |
   | --- | --- | --- |
   | `<prefix>/daily/` | 30 天 | 30 天 |
   | `<prefix>/monthly/` | 365 天 | 365 天 |
   | `<prefix>/wal/` | 21 天 | 21 天 |
   | `<prefix>/base/` | 21 天 | 21 天 |

3. 配置未完成分片的自动回收规则，例如 7 天，防止强杀遗留的 multipart 占用长期积累。这只回收未完成会话，不改变完整对象的锁定规则。
4. 创建**仅限该 bucket 的对象读写令牌**，服务器不使用账户级管理权限。R2 令牌档位无法单独排除删除，防删除/覆盖必须依靠 bucket lock。将 access key ID、secret 只写入 Worker 引用的 0600 敏感 TOML；令牌不进命令参数、环境变量、URL、回执或 shell 历史。下载演练可在受信任工作站另用限定 bucket 的只读令牌。
5. 核验清单：四个前缀的年龄规则与锁定期正确；令牌只覆盖该 bucket；在用户授权的专用核验对象上验证锁定期内删除/覆盖被拒绝，保留非秘密的状态码证据；R2 可 HEAD/GET/LIST；服务器公钥与离线托管私钥配对。不要用生产恢复点做删除核验。
6. 填写 `common.toml [backup.offsite]` 的公钥、endpoint、bucket、prefix 后设 `enabled = true`，以服务账号执行 `config check --strict`。这是纯本地检查，不能证明 bucket lock 或网络可用。下一次 timer 自动生效；首次上线需用户观察 daily 与 monthly 完成记录及运行回执。

**bucket lock 是启用异机副本的前置条件。** 单次 PUT 使用原生 create-only；分片开始前先 HEAD，已有对象只回读核对。object_store 的公开分片完成接口本身没有条件写入，工具不拦截 SDK 请求或改写签名头。分片不可变性依靠 bucket lock + 唯一 run_id 命名 + 重用完全相同的密文 + 上传后 HEAD/完整 SHA-256 校验共同保证；不能仅用 HEAD 排除并发覆盖。

### 3. 运行、重试与轮换

日期取明文 manifest 的 UTC `created_at`，日副本路径为 `<prefix>/daily/YYYY/MM/DD/<run_id>/`，月副本为 `monthly/YYYY/MM/<run_id>/`。同一密文依次上传 archive、manifest，最后写 `completed.json`（`auction-backup-upload.v1`）；只有完整校验通过且有完成记录才算恢复点。每个 UTC 备份月第一份完成副本另存月前缀；本机月标记缺失时遍历 LIST 的全部完成记录，解析/字段无效、缺件或长度/摘要不符的记录逐条跳过，journal 只输出固定原因码 monthly_record_invalid；第一份完整有效记录恢复标记，全部无效则正常创建本次月副本。LIST/GET 传输或拒绝访问仍使该项目失败。固定一个执行账号、目的地及状态目录，避免多个独立调度器争抢月首判断。

先处理当天新备份的加密、上传、校验和 finalize，再按时间重试旧项，有限预算优先保护最新恢复点。坏任务、原回执不匹配或目的地变化的旧项跳过并告警，保留原文件和密文；单个项目失败或密文冲突只记录该项并继续，其余成功项目照常 finalize。全部处理完或预算耗尽后，任一项目失败都会使本次整体 failed，failure 取首个失败；跳过告警本身不改变 outcome。回执 failed 不表示本次 daily 一定失败，应同时核对 offsite.daily 和远端完成记录。任务位于 `<state-dir>/offsite/pending/`，封存密文位于 `<output-dir>/offsite-staging/<run_id>/`，全部为私有目录/文件；阶段检查点保存相同字节的摘要和已完成对象。409/412 或响应未知时读取原对象：先 HEAD 长度，再按最多 64 MiB 的区间顺序 get_range，累计实际长度和完整 SHA-256；两者一致为 already_present，不同为冲突，绝不覆盖、删除或另取名称。每段单独受 300 秒请求超时约束，全部区间仍共享本次总预算。daily 与所需 monthly 均完成后才删除密文暂存与待上传项，历史运行回执永不改写。

远端对象由 bucket 生命周期按年龄淘汰，工具从不删除。正常每天一份时约保留 30 份日、12 份月；漏跑、补跑及日历月份长度会影响瞬时数量，这不是精确份数上限。关闭异机功能只需 `enabled = false`，下次运行暂停上传和旧项重试，原任务与未取得副本资格的本地备份继续保留；停止全部定时任务则停用 timer。变更 prefix、endpoint、bucket 或公钥后，目的地哈希不符的旧项会保留并跳过告警，新目标正常创建新恢复点；原任务不能自动改投新目标或重新加密，需按下表人工处理。令牌可以在保持目标不变时轮换。

## 从 R2 取回并演练恢复

目标必须是隔离 PG18 实例，禁用全部外部邮件、论坛与调度，不连生产库；每类密文至少一条样本，空数据族记为未验证。

1. 在 daily/monthly 选有 `completed.json` 的恢复点，核对 `auction-backup-upload.v1`、run_id、日期、对象名/长度/SHA-256、manifest 摘要与 age 版本；对象名须在同一前缀。只有两份密文而无完成记录不能选。
2. 范围证据（启用时）核对 `scope.bundle.age` 与 `scope.json` 的长度与摘要。解密 manifest 后在离线工作站执行：

   ```bash
   auction-cli backup scope-extract --manifest <解密后的manifest> --database <原库名> \
     --identity <age 私钥> --output-dir <全新私有目录>
   ```

   解出的配置、诊断证据与部署回执用于重建主机；不在生产备份服务器保留 identity 或解出目录。
3. 下载记录指定的两个对象并保持文件名，目录 0700、文件 0600；用 `wc -c` 与 `sha256sum` 核对记录值，不能用 multipart ETag 代替整文件摘要；不符则停止该恢复点。
4. 用离线私钥解密 archive 与 manifest，`umask 077`、不覆盖已有证据；manifest 摘要必须与完成记录的 `plaintext_manifest_sha256` 一致，两次认证成功后再传递。
5. 以原库名执行 `backup verify`，准备空库，执行 `db preflight`、`restore --dry-run` 与正式 `restore --receipt <新的0600回执>`；不在恢复前 migrate。
6. 从托管清单取回对应历史版本的三组数据密钥，在隔离环境只读读取样本信封，用 `EquipmentKeyOpener::open`、`AdminLoginKeyOpener::open`、`AdminCredentialOpener::open` 核验 ID/kind/scope/key_id/AAD；只输出数据族、样本 ID、key_id、成功条数与失败分类。不能改信封、重新封装或重新注册来证明旧材料可恢复。
7. 核对 schema/迁移版本、关键表与只读事实，记录完成记录摘要、对象名、下载校验、restore 回执、解密条数与耗时。恢复到生产前仍须做[外部历史核对](#6-外部历史核对与启动)。

## 异机异常处置

| 情况 | 处置 |
| --- | --- |
| age 私钥遗失 | 从另一托管副本取回；两处均遗失则既有密文不能解开，公钥和 R2 令牌不能替代私钥。保护仍可用的本地明文并由用户决定新的密钥和备份策略 |
| 某组数据密钥遗失或版本不符 | 即使 age 解密/数据库恢复成功，相关列仍不可用；从历史托管版本取回，不覆盖或重置恢复库中的旧信封 |
| 密文长度或摘要冲突 | 只使该项目失败，后续项目继续；按 offsite.failed_items 中的 run_id、stage、固定错误码核对原暂存、任务与远端对象，确认目的地、公钥和 bucket lock。保留全部原证据，不重新加密、覆盖、删除或换名规避冲突 |
| 跳过的待上传项 | 根据 skipped_pending 的原因码核对原 JSON、原回执、文件身份及权限；无法确认 run_id 时人工列举私有 pending 目录，不把内容粘进日志。不得编辑任务身份或摘要骗过校验；证据可修复时恢复原文件条件，无法修复时由用户将原任务与密文整体隔离保留 |
| pending_destination_changed | 新目标已继续备份；由用户决定是否在原目标/公钥配置下另行处理保留任务，或整体隔离原任务与密文。不能把旧任务哈希改成新目标、换名重传或重新加密；原数据密钥和 age 私钥版本仍须托管 |
| 完成记录缺失或缺件 | 不视为成功恢复点；优先选择另一个完整点。原暂存和任务尚在时修复条件后由 scheduled 继续，不能手工捏造完成记录 |
| 上传结果未知、409 或 412 | 让工具 HEAD + 完整回读对账；一致视为 already_present，不一致失败。不得把无响应当作未上传并改名重传 |
| 月标记丢失 | 保留其他状态，下一次遍历 monthly 完成记录；坏记录跳过，首份完整有效记录恢复标记，全部无效则创建新月副本。按 monthly_record_invalid 告警人工查看原坏证据，不删除或伪造完成记录；存储访问错误仍需修复后重试 |
| 状态或暂存损坏、长期积压 | 保留所有原证据，查看固定错误码、pending 与原运行回执；不要凭新公钥重新生成同名密文。修复存储/网络或增加容量，必要时由用户隔离完整旧任务，关闭异机不会自动删积压 |

## 程序回退

`deploy` 在安装前把当前四个程序保留到 `<state-dir>/rollback/<deploy_receipt_id>/`（`record.json` 为 `auction-deploy-rollback.v2`：安装目录、四个 SHA-256、停机前观测到的数据库版本、本次制品的内嵌 schema，以及按摘要从回执绑定的旧角色与旧 CLI 身份；`.v1` 记录原样可读）。`auction-cli rollback --receipt-id <deploy_receipt_id>`（省略取最新）只把 Worker、Admin、Public 三个角色换回该记录的程序，**保留安装目录中的 `auction-cli`**。停机前门禁、停止与安装顺序、中途失败换回与回执见[apps/auction-cli/README.md#回退](../../apps/auction-cli/README.md#回退)；安装目录过不了属主与权限门禁时按[重建安装目录信任](#重建安装目录信任)处理，安装中途失败且自动换回也失败时按[安装中途失败的手工换回](#安装中途失败的手工换回)处理。跨 schema 回退按下面的 `(E,D]` 区间规则判定。

就绪判定是最后一道门，但不证明旧程序没有执行业务：CLI 先启动 Worker 再等待就绪，Worker 标记 serving 后立即开始投递轮次，PM 任务也独立启动，旧 Worker 在就绪失败、被停止之前可能已经领取或处理了任务。因此目标 schema 未知（输出 `gates.versions.target_role_schema_source` 为 `assumed_observed_database_version`）时只允许 `D = E`，跨迁移的回退一律恢复升级前备份；schema 已记录的跨迁移回退依赖兼容登记与 compatible 判定的正确性，仍有同样的残余风险，没有把握时同样恢复备份。

手工换回旧程序同样只换三个角色：显式设置 `[readiness] migration_compatibility_mode = "compatible"` 并保留能识别当前数据库的新版 CLI；默认 shadow 不放宽。

兼容登记只描述表结构，不覆盖新程序写入的、旧程序闭集之外的取值：`deliveries` 里模板键旧程序不认识的行，会让旧程序的资产冲突门无法证明它与目标装备无关，对所有装备一律判冲突（`Unproven`），成交后的内部履约与装备损失处置全部停住，直到换回认识它的程序；`rollback` 的门禁查不出这种情况。0.1.16 及更早的程序不认识 `unknown_assets_rejected`（未知主题带资产来信的退回说明，见[docs/guide/mail-flows.md](../../docs/guide/mail-flows.md)），换回这些版本前先在只读事务里确认下面的计数为 0，非零时不要换回，改为修复后前进：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';
SET LOCAL lock_timeout = '1s';
SELECT count(*) FROM public.deliveries WHERE payload_template = 'unknown_assets_rejected';
ROLLBACK;
```

迁移只向前，不执行 down。令 `E` 为目标旧程序内嵌最高版本、`D` 为当前库最高版本，只核对跨越的 `(E,D]`：

| 区间事实 | 可用路径 |
| --- | --- |
| `D = E`，完整历史严格匹配 | 换回同 schema 的旧程序 |
| `D > E`，`E+1…D` 连续成功且逐版本登记 `compatible` | 目标程序含兼容登记并显式启用 compatible 后可换回 |
| 含 breaking、缺登记、未知、迁移失败或无法确认 | 拒绝；恢复升级前备份并做外部历史核对 |
| `D < E` | 目标程序要求未完成的迁移，不能放行 |

001–074 不回填且缺行即 breaking，075 自身也登记 breaking；兼容能力须先随版本 A 部署，之后 B 才能换回 A。登记表与判定由[docs/contracts/database.md#迁移兼容登记与就绪](../../docs/contracts/database.md#迁移兼容登记与就绪)定义。

保留数据库的回退步骤：确认目标制品、`E`、配置兼容性与可用备份，按[停机时段门禁](../../apps/auction-cli/README.md#停机时段门禁)停止全部角色；保留已迁移到 `D` 的新版 CLI 只换角色程序，用 `db status`/`db preflight` 确认 `schema_current=true` 且无待执行迁移；以只读事务逐版核对 `(E,D]` 的 success 与兼容等级（结果须恰好覆盖区间，不能只筛 compatible 或只看最高版本）：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';
SET LOCAL lock_timeout = '1s';
SELECT migration.version, migration.success, compatibility.level
FROM public._sqlx_migrations AS migration
LEFT JOIN public.schema_migration_compatibility AS compatibility ON compatibility.version = migration.version
WHERE migration.version > 75
ORDER BY migration.version;
ROLLBACK;
```

换回前把三角色共用 common 的 `[readiness] migration_compatibility_mode` 设为 `"compatible"`（启动快照，不由 runtime 覆盖，修改需重启）；默认 shadow 在数据库超前时不会就绪。替换角色程序并保留新版 CLI 与数据库，分体用新版 CLI `service start`（已确认无待执行迁移），合并正常启动旧 supervisor。记录版本、E/D、区间、模式与启动结果；只有部署回同版程序后才恢复 shadow，旧程序面对超前数据库时恢复 strict/shadow 会按设计撤销就绪。

跨过迁移 `000176`（compatible）换回不认识收款预留表的旧程序前，先在只读事务里清点“已预留未入账”的付款：

```sql
SELECT r.*
FROM public.settlement_funding_collection_reserves r
WHERE NOT EXISTS (SELECT 1 FROM public.settlement_funding_receipts x
                  WHERE x.payment_obligation_id = r.payment_obligation_id);
```

有行时，这些在途 COD 在旧程序上被实收的寄出边界拒绝入账（`funding_receipt_send_before_boundary`，失败关闭，不会重复计入），卖方货款或异世界交付随之停住；升回新程序后照常入账。能等则先等它们入账或收口再回退，不能等则把清单交给维护者跟进，不要手工改写来源或预留行。

迁移 `000175`（breaking）不在可换回的区间内：上面的区间判定对它一律拒绝，回到不认识资金占用释放的旧程序只能恢复升级前备份（[恢复流程](#恢复流程)）。释放事实表 `settlement_unsent_releases` 由该迁移新建，升级前的备份里没有它的任何行（释放的规则见[docs/guide/settlement.md#未寄出货款与退款的资金占用释放](../../docs/guide/settlement.md#未寄出货款与退款的资金占用释放)）。恢复之后，每条释放事实连同它写下的 `release` 分录、它授权的补寄派发与新投递一并消失，被释放的旧投递、原资金分配与履约都回到备份时的状态（备份时已经失败的投递仍是 `failed`、占用未知、履约停在原派发编号）；而释放之后已经寄出的补寄邮件仍在游戏内。恢复备份之前，先在只读事务里清点全部释放事实与各自补寄的进度，并把结果保存到数据库之外：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';
SELECT u.command_id, u.created_at, u.delivery_id AS released_delivery, u.obligation_id,
       o.obligation_kind, u.uid, u.amount, u.released_dispatch_no,
       f.dispatch_no AS current_dispatch_no, f.execution_state,
       n.delivery_id AS resend_delivery, d.status AS resend_status,
       d.sending_at IS NOT NULL AS resend_send_started, d.external_reference AS resend_reference,
       old.created_at AS released_delivery_created_at,
       old.activated_at AS released_delivery_activated_at
FROM public.settlement_unsent_releases AS u
JOIN public.deliveries AS old ON old.id = u.delivery_id
JOIN public.settlement_obligations AS o ON o.id = u.obligation_id
JOIN public.settlement_obligation_fulfillments AS f ON f.obligation_id = u.obligation_id
LEFT JOIN public.settlement_fulfillment_dispatches AS n ON n.authorized_by_release = u.command_id
LEFT JOIN public.deliveries AS d ON d.id = n.delivery_id
ORDER BY u.created_at;
ROLLBACK;
```

没有行时，这项迁移不给恢复增加额外事项。有行时能修复后继续向前就不要恢复备份；必须恢复时按补寄的进度分开处理：

- `resend_delivery` 为空，或 `resend_send_started` 为假且 `resend_status` 是 `prepared` / `pending` / `claimed`：补寄尚未进入发送，游戏内没有对应邮件。备份时已经失败的旧投递恢复后仍是“系统已记录未开始外写”的失败投递，旧程序上没有释放入口，占用保持未知；重新升级后再按 `settlement release-unsent` 的预览处理。
- `resend_send_started` 为真，或 `resend_status` 是 `succeeded` / `manual_reconcile`，或 `resend_reference` 非空：补寄已经寄出或可能已经寄出，这笔货款或退款（`amount`）已离开 Bot，恢复后的数据库却仍把义务记为未寄出。备份时已经失败的旧投递恢复后是 `failed`，不在 `recovery external-reconcile` 的扫描范围内（它只核对 `pending` / `claimed` 的投递），工具不会发现这封补寄；备份时处于 `pending` / `claimed` 的由该工具核对。两种情况都按保存的清单在[外部历史核对](#6-外部历史核对与启动)步骤 4 逐笔对照游戏内 Sent（收件人、金额与 `created_at` 之后的寄出时间）。核实已寄出的，不要在“投递队列”对旧投递做任何重试，重新升级后也**不要再对它执行 `release-unsent`**（否则同一笔款会寄出第二次），登记给维护者决定收口办法，不要直接改数据库。
- 上一类中，`released_delivery_created_at` 晚于备份时刻（备份里还没有这条旧投递，义务是尚无投递的待履约状态），或 `released_delivery_activated_at` 为空或晚于备份时刻（备份里旧投递仍是 `prepared`）的行：恢复后的库里没有可供核对的已排队投递，`recovery external-reconcile` 看不到它，而义务仍待履约，解除暂停后履约 Worker 会照常新建或激活投递，把已由补寄付出的款再寄一次。恢复后先按保存的 `released_delivery` 在恢复库里确认旧投递不存在或仍是 `prepared`；核实补寄已寄出的，**保持外部访问暂停**并登记给维护者，处理之后再解除，不要只靠不重试旧投递来避免重复寄款。
- `current_dispatch_no` 大于 `released_dispatch_no` 的行说明该义务之后又被释放或补寄过，同一 `obligation_id` 的各行一并核对，以编号最大的派发为准。

平时保持迁移 shadow。日志 target `auction::storage::migration_readiness` 只输出 class、E/D 与两个判定布尔值；`auction_readiness_migration_shadow_mismatch_total{class}` 只允许 `compatible_ahead` 预期差异，分支覆盖见 `auction_readiness_migration_checks_total{branch}`。无样本不能证明超前分支已验证；切换由用户审阅，不自动开启 compatible。兼容放宽不授权旧 CLI 迁移、备份、恢复或盘点未来 schema；需要恢复数据库时继续走完整恢复流程。

### 寄售开启时的回退

已开启一口价挂单（Public、Admin、Worker 任一角色的有效配置 `[consignment] enabled = true`；某份角色配置读不出时同样处理）时，`auction-cli rollback` 在取得部署锁、读出回滚记录之后、任何停机动作之前拒绝：不停止服务、不替换文件、不写回执，`--dry-run` 同样拒绝，`--receipt-id` 指向 deploy 记录（换成旧程序）与指向反向记录（回退之后重新前进）都被拒。原因是页面栈回执 `RECEIPT.v1` 只登记一个 build 与一套程序摘要，而 `rollback` 保留当前 `auction-cli`、把三个角色换成回滚记录中的程序：回执登记当前版本时换上的角色核对失败、拒绝启动，登记回滚目标时当前 CLI 的预检自己就被拒，没有任何一份回执能同时满足两者。`deploy` 失败、服务已停止时同样适用；手工只换三个角色的做法遇到的是同一矛盾，同样不可行。

开启寄售的主机因此没有就地回退，出路只有三条：

- **继续向前**：修复原因后用安装目录的 CLI 执行 `service start`，或用（修复后的）发布包重新 `deploy`（CLI 与角色同一构建，回执一致）。被挡住的“重新前进”也走这一条。
- **先停用寄售再回退**：代价见[ops/README.md#寄售市场的停用与恢复](../README.md#寄售市场的停用与恢复)——停用会增加一次持久代次，当前在售的旧代挂单立即失效，重新开启后卖家须重新登记；已托管与在途的存量照常收口。步骤见下。
- **恢复停机备份**：按[恢复流程](#恢复流程)执行，并做[外部历史核对](#6-外部历史核对与启动)。

停用后回退的步骤（与《寄售市场的停用与恢复》第 1–2 步一致）：

1. 停止三个角色（`auction-cli service stop`；部署失败后服务已停止则略过），在三角色共用的 `common.toml` 设 `[consignment] enabled = false`。
2. 当前版本还能启动时，先 `auction-cli service start`（先起 Worker 并确认就绪，再起 Admin、Public），让**当前版本的 Worker** 完成停用同步（代次递增、旧代挂单关闭），确认登记就绪状态为关闭后再做第 3、4 步。当前版本无法启动时保持服务停止，直接做第 3、4 步：`rollback` 按 Worker → Admin → Public 启动回滚记录中的角色，由换上的 Worker 在领单和宣布就绪以前完成同一停用同步；同步结果未确认时按[ops/README.md#寄售市场的停用与恢复](../README.md#寄售市场的停用与恢复)的“保留停用配置，待原数据库恢复后完成同步”处理。
3. 执行 `rollback` 之前把页面入口指针切回回滚目标版本：`auction-cli web switch --web-root <mount_root> --surface all --to new --build-id <回滚目标版本的 Solid build>`。开启过寄售的主机都配置了 `[web].mount_root`，升级前的 `web install` / `web switch` 已把两端 `ENTRY.v1` 指向新版本；关闭寄售只是不再核对 `RECEIPT.v1`，Public 与 Admin 仍按挂载加载页面，而且只要求指针所指 build 自身完整、不要求它等于本程序的构建号。漏掉这一步，换上的旧角色会正常启动并继续提供新版本页面（新页面配旧服务端，读取可能返回 404 或 400 `invalid_query`，刷新也不会恢复）。构建号取回滚目标版本发布包 `docs/WEB-STACK.v1` 的 `build_id`；先用 `auction-cli web status --web-root <mount_root>` 确认两端都有该 build 且 `verified` 为 true，缺少时用该版本的发布包重新 `web install` 后再切换。切换后不要单独重启当前版本的 Public / Admin，紧接着执行第 4 步，由 `rollback` 启动角色时加载。
4. 执行 `rollback`。完成后用 `web status` 复核两端指针的 `build_id` 等于回滚目标版本。
5. 回退完成后**不要重新开启寄售**：此时安装目录的 CLI 与三个角色不是同一构建，没有任何回执能同时通过两者的核对（CLI 的 `service start/restart`、`config check`、`keys` 与三个角色的启动各自拿自身程序核对同一份回执）。须先重新部署到 CLI 与角色同一构建的版本：向前 `deploy` 之前按[ops/README.md#升级](../README.md#升级)用要部署的发布包重新 `web install` 并 `web switch --surface all --to new` 到它的 build（第 3 步已把指针与回执改成回滚目标版本的 build，须让两者重新登记要部署的版本），紧接着 `deploy`；再按[ops/README.md#寄售市场的停用与恢复](../README.md#寄售市场的停用与恢复)第 3 步重新开启寄售，卖家重新登记挂单。

升级前安装新版本页面（`web install` / `web switch`）之后不要重启旧角色，见[ops/README.md#升级](../README.md#升级)。

### 安装中途失败的手工换回

`deploy` 第 9 步安装制品或 `rollback` 安装旧角色程序中途失败时，命令先自动把本次已替换的程序从停机后刚保留的回滚记录换回并复核该记录覆盖的程序（deploy 四个，rollback 三个角色）的摘要。错误写明“已复核为部署前的旧程序”（`deploy`）时安装目录就是部署前的旧程序，不需要本节，直接执行第 4 步启动；写明“已复核为回退前的程序”（`rollback`）时安装目录仍是回退前的程序，按错误给出的指引处置，同样不需要本节。

本节适用于两种情形，下文 `<记录 ID>` 是换回来源的回滚记录：

- 自动换回也失败：错误列出各程序的当前摘要，安装目录可能新旧混合。失败回执的 `artifacts` 记录的正是这些实际摘要（读不出的程序为 `null`），`deploy` 段只是尝试安装的目标；省略 `--receipt-id` 的 `rollback` 只在有程序读不出、或之后安装目录又被改动时因安装目录核对不通过而拒绝，否则会从换回来源记录重装三个角色并启动（新的反向记录保留混合程序，身份为 `null`）。要确定结果时按本节手工换回。
- `deploy` 已装好新程序但在迁移完成前失败（启动阶段的端口检查或迁移失败），`rollback` 因“保留的 auction-cli 期望 schema 高于数据库”在停机前拒绝：数据库仍是部署前的版本，不想修复后继续升级时，按下文 `deploy` 一条用本次回滚记录把四个程序（含旧 CLI）整体换回。

- `deploy`：错误写明“安装制品程序失败且自动换回未完成：三角色已停止，迁移尚未执行”，或属于上面的迁移前失败；换回来源是失败回执 `deploy.rollback_record_id` 指向的本次回滚记录，`db status` 的版本仍等于记录的 `observed_database_version`（v1 记录为 `previous_expected_version`）。数据库没有迁移过，旧程序（含旧 CLI）可以原样换回，也不需要切换 compatible 模式。迁移已经执行（`db status` 版本高于该值）或无法确认时不要手工换回，按[程序回退](#程序回退)判定区间或恢复停机备份。
- `rollback`：错误写明“安装旧角色程序失败且自动换回未完成：三角色已停止，数据库未改变”，并点名反向回滚记录目录与原回滚记录 ID；换回来源是该反向记录（即失败回执的 `deploy.rollback_record_id`），它只保留回退前的三个角色程序，`auction-cli` 从未被替换。回退不执行迁移，数据库与回退前相同，换回本身不涉及 compatible 模式。

先排除自动换回失败的原因（错误中点名的程序与原因，常见为磁盘满或保留程序缺失）再操作。

1. 保持三角色停止（`service status` 全部为 inactive/failed）。从 `<state-dir>/rollback/<记录 ID>/record.json` 读出 `install_directory` 与记录中每个程序（deploy 四个，rollback 三个角色）的 `sha256`/`bytes`，确认 `install_directory` 就是 unit `ExecStart` 所在目录。
2. 逐个记录中的程序（`auction-worker`、`auction-admin-api`、`auction-public-api`，deploy 的记录还有 `auction-cli`）在**安装目录内**以临时名复制保留程序，设为 root:root 与 `0755`（不要设为服务账号：root 与 postgres 都会执行这里的 `auction-cli`），核对临时文件摘要后用 `mv` 覆盖原名（同目录改名是原子的）：

   ```bash
   install -o root -g root -m 0755 \
     <state-dir>/rollback/<记录 ID>/bin/auction-worker <install-dir>/.auction-worker.restore
   sha256sum <install-dir>/.auction-worker.restore   # 必须等于 record.json 中的 sha256
   mv -f <install-dir>/.auction-worker.restore <install-dir>/auction-worker
   ```

3. 记录中的程序都换回后，再对 `<install-dir>/` 下这些程序逐个 `sha256sum`，必须全部等于 `record.json`；任一不符就停在停止状态排查，不要启动。
4. 按换回来源处置：
   - `deploy`：用**安装目录中的** CLI 启动：`<install-dir>/auction-cli --config-dir … service start --owner-secrets …`，沿用本次部署的 `--state-dir` 与 unit 参数。不要用制品 CLI，它会先把 schema 迁到新版本。启动后按[升级](../README.md#升级)的部署后核对确认 `/proc/<MainPID>/exe` 摘要等于旧程序。
   - `rollback`：安装目录已恢复为回退前的程序，处置与回退在停机后、安装前中止相同（见[apps/auction-cli/README.md#回退](../../apps/auction-cli/README.md#回退)）。`auction-cli` 从未被替换，且回退前已核对它与数据库同版本，因此可用安装目录中的 CLI 执行 `service start --owner-secrets …`（沿用 `--config-dir`、`--state-dir` 与 unit 参数，迁移为空操作）恢复原状，或修复原因后用 `rollback --receipt-id <原记录 ID> --install-dir <安装目录>` 重试回退。省略 `--receipt-id` 的 `rollback` 会选中带失败回执的反向记录并在停机前拒绝：手工换回后的安装目录已不是失败回执记录的混合程序，而且正是该记录保留的程序。
5. 自动或手工换回本身都不另写回执；`service start` 会追加一条 `action=start` 回执，重试成功的 `rollback` 追加 `action=rollback` 回执，安装中途失败的那条 `failed` 回执（`action=deploy` 或 `action=rollback`）保留为历史证据。

### 重建安装目录信任

`deploy`/`rollback` 在停机前拒绝不可信的安装目录：安装目录、它的任一级祖先或其中程序不归 root（非 root 隔离环境为当前账号）所有、允许 group/other 写入或是符号链接。旧版 `deploy` 会把程序改归服务账号，按旧版部署过的主机都会在这里被拒绝。命令不自动修补：服务账号曾能改写这些程序，只改属主无法证明内容没被替换，须从已验证的 Release 重建。

属主与写权限都可信、只是三角色的运行账号无法进入安装目录或某一级父目录、或无法执行自己的程序（例如目录被收紧为 root 0700、程序缺执行位）时，同样在停机前拒绝并点名角色、UID 与路径，但不需要重建：内容没有被他人改写的途径，按标准布局补回 0755 后重试即可，命令同样不自动 `chmod`。执行部署的账号无法执行安装目录中的 `auction-cli`（例如它被改为 0644；`deploy` 停机后要用它校验停机备份）时同样在停机前拒绝，错误点名 UID 与系统错误，处置相同。

1. 确认当前线上版本：`/proc/<MainPID>/exe` 的摘要与最近一条成功部署回执；从 GitHub Release 下载该版本的资产，在仓库中用 `bash ci/release/verify-deployment-package.sh <归档> --tag v<版本>` 核对来源，解包到 root 拥有、禁止他人写入的目录（不要 `chown` 给服务账号），包内 `sha256sum -c SHA256SUMS` 通过。
2. 修正安装目录与各级祖先：`chown root:root` 并 `chmod 0755`（例如 `/opt/auction` 与 `/opt/auction/bin`），删除其中不属于发布包的文件与符号链接。
3. 按[停机时段门禁](../../apps/auction-cli/README.md#停机时段门禁)停止三角色，四个程序逐个用 `install -o root -g root -m 0755` 从已验证的包复制到安装目录内的临时名，核对 `sha256sum` 等于包内 `SHA256SUMS` 后 `mv -f` 覆盖原名；用该包的 CLI 执行 `service start --owner-secrets …`（与数据库同版本时迁移为空操作）。
4. 核对 `/proc/<MainPID>/exe` 摘要等于包内摘要后，才能继续 `deploy`。重建之前创建的回滚记录保留的是当时可能已被改写的程序：逐条核对 `record.json` 中的摘要是否等于对应 Release 包的摘要，对不上的整目录删除，不再作为回退目标。

## 寄售 000134 回退前的只读核对

跨过迁移 `000134`（breaking）回退，只能恢复升级前备份（见[程序回退](#程序回退)），并按[外部历史核对与启动](#6-外部历史核对与启动)核对外部世界。恢复前先在停机的一致快照上核对 000134 可能留下的存量：旧程序表达不了这些事实，没有承接者的存量不得丢弃或改写。寄售正式启用后（或已产生代管/收件存量的部署），回退前务必逐项运行下方只读 SQL 核对真实存量；只要存在非零存量，只能恢复升级前备份或同版本程序，不能仅换回旧程序。

以下只含 SELECT，列名取自迁移 `000134`（[docs/contracts/database.md](../../docs/contracts/database.md#寄售市场)为表族说明）。一律放在只读事务中，用 owner 之外的运行账号或迁移账号均可：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';
SET LOCAL lock_timeout = '1s';
-- 1. active 预约
SELECT state, count(*) AS reservations, min(expires_at) AS earliest_expiry
FROM public.consignment_deposit_reservations
WHERE state = 'active'
GROUP BY state;
-- 2. 隔离中的原信，及其 queued/leased 重检
SELECT quarantine.state AS quarantine_state, recheck.state AS recheck_state,
       count(*) AS quarantines, min(quarantine.updated_at) AS oldest_update
FROM public.mail_quarantines AS quarantine
LEFT JOIN public.mail_quarantine_rechecks AS recheck
  ON recheck.quarantine_id = quarantine.id AND recheck.state IN ('queued', 'leased')
WHERE quarantine.state = 'active'
GROUP BY quarantine.state, recheck.state;
-- 3. 已起写、尚无结论性证明的处置工作
SELECT work.id AS work_id, work.action, start.started_at, delivery.status AS delivery_status
FROM public.mail_disposition_write_starts AS start
JOIN public.mail_disposition_work AS work ON work.id = start.work_id
JOIN public.deliveries AS delivery ON delivery.id = start.delivery_id
WHERE NOT EXISTS (
  SELECT 1 FROM public.mail_disposition_proofs AS proof
  WHERE proof.work_id = start.work_id AND proof.conclusion IN ('take_proven', 'return_proven')
)
ORDER BY start.started_at;
-- 4. 未收口的季通知（季通知走通用投递，按投递状态判断；manual_reconcile 表示结果未知）
SELECT notice.kind, delivery.status AS delivery_status, count(*) AS notices
FROM public.mail_disposition_work AS work
JOIN public.consignment_season_notices AS notice ON notice.id = work.notice_id
JOIN public.deliveries AS delivery ON delivery.id = work.delivery_id
WHERE work.action = 'send'
  AND delivery.status NOT IN ('succeeded', 'failed')
GROUP BY notice.kind, delivery.status;
-- 5. 已冻结的季窗
SELECT season_id, world_id, start_utc, end_utc, admission_cutoff_utc, preclose_days
FROM public.consignment_season_windows
ORDER BY start_utc;
-- 6. 非终态 position
SELECT world_id, state, count(*) AS positions
FROM public.consignment_custody_positions
WHERE state NOT IN ('handed_over', 'season_ended', 'lost')
GROUP BY world_id, state
ORDER BY world_id, state;
ROLLBACK;
```

| 存量 | 查询 | 唯一承接者 | 处置 |
| --- | --- | --- | --- |
| active 预约 | 1 | 换发、撤回、下架、自动关闭与强制清退 | 没有按预约到期单独退休的 Worker：到期预约在收件决定时被拒绝；占用在同版本程序撤回、下架、自动关闭或强制清退时释放，换发则转给新预约。换季关闭不释放：随关季关闭的待寄挂单目前仍保留 active 预约与占用，查到时保存查询输出交维护者决定。预约不含已寄出的实物。不得手工改 `state` |
| 隔离中的原信与 queued/leased 重检 | 2 | Worker 隔离重检循环；解除与交还原 owner 只经 Admin 隔离详情页 | 原信仍在 Bot 收件箱，未被领取或退回。回退前不要解除，恢复后由同版本程序继续重检；不要在游戏内手工领取或退回 |
| 已起写未证明的处置工作 | 3 | 000134 Worker 的处置维护，只经 `apply_mail_proof` 取得证明 | 起写之后外部结果未知：保持 `manual_reconcile`，按[外部历史核对与启动](#6-外部历史核对与启动)用原 Sent/Read Mail 详情核对，绝不自动重发、重领或重退 |
| 未收口的季通知 | 4 | 通用投递 Worker（季任务在同一事务建 `mail_disposition_work.action='send'` 与 `deliveries`） | `pending`/`claimed` 由同版本程序按原投递发出；`sending`/`manual_reconcile` 是结果未知，按[外部历史核对与启动](#6-外部历史核对与启动)核对，绝不重发；不要在旧程序重建通知 |
| 冻结季窗 | 5 | 无写入者：不变量 10 禁止改写 | 只读保留；恢复备份后季窗随备份一并回到当时状态，日历变化只从下一季生效 |
| 非终态 position | 6 | 000134 Worker 与 Admin 的代管流程 | 非空意味着已有已接受的实物，旧程序不认识：必须恢复到同版本程序，不能回退。预期为零行，非零按事故处理并先停止外部访问 |

任一表出现与上表预期不符的行（例如 `enabled=false` 的部署出现起写工作或 position），先暂停外部访问并保存查询输出，再回到[恢复流程](#恢复流程)；本节不提供自动差额或迁移工具，业务核销由维护者逐项决定。

## 寄售 000135 回退前的只读核对

跨过迁移 `000135`（breaking）回退，只能恢复升级前备份（见[程序回退](#程序回退)），并按[外部历史核对与启动](#6-外部历史核对与启动)核对外部世界。该迁移把拍卖义务表的来源四列放宽为可空并新增合同来源列，旧程序读到寄售义务行会解码失败，所以升级后一旦出现寄售合同或义务，就不能只换回旧程序。恢复前在停机的一致快照上按下方只读 SQL 核对三张合同表、寄售义务与季末存量；存在任一非零行时必须恢复升级前备份。

以下只含 SELECT，列名取自迁移 `000135`；一律放在只读事务中：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';
SET LOCAL lock_timeout = '1s';
-- 1. 三张合同表（只追加，事实不改写）
SELECT contract.kind, contract.world_id, count(*) AS contracts,
       count(sale.contract_id) AS sales, count(withdrawal.contract_id) AS withdrawals,
       min(contract.created_at) AS earliest_created
FROM public.consignment_contracts AS contract
LEFT JOIN public.consignment_sales AS sale ON sale.contract_id = contract.contract_id
LEFT JOIN public.consignment_withdrawals AS withdrawal ON withdrawal.contract_id = contract.contract_id
GROUP BY contract.kind, contract.world_id
ORDER BY contract.kind, contract.world_id;
-- 2. 义务来源列：寄售来源的义务及其履约进度
SELECT obligation.contract_kind, obligation.obligation_kind, obligation.business_state,
       fulfillment.execution_state, count(*) AS obligations
FROM public.settlement_obligations AS obligation
JOIN public.settlement_obligation_fulfillments AS fulfillment
  ON fulfillment.obligation_id = obligation.id
WHERE obligation.contract_id IS NOT NULL
GROUP BY obligation.contract_kind, obligation.obligation_kind, obligation.business_state,
         fulfillment.execution_state
ORDER BY obligation.contract_kind, obligation.obligation_kind, obligation.business_state,
         fulfillment.execution_state;
-- 3. 季末终态 position 及其代管事件（事件无邮件证明，proof_id 必为空）
SELECT position.world_id, event.event_kind, event.from_state, count(*) AS positions,
       min(event.occurred_at) AS earliest_event
FROM public.consignment_custody_positions AS position
JOIN public.consignment_custody_events AS event
  ON event.position_id = position.id AND event.version = position.version
WHERE position.state = 'season_ended'
GROUP BY position.world_id, event.event_kind, event.from_state
ORDER BY position.world_id, event.from_state;
-- 4. 占用释放：终态 position 不应再持有实物占用，非零行是不一致
SELECT claim.world_id, claim.canonical_eid, position.state
FROM public.consignment_equipment_claims AS claim
JOIN public.consignment_custody_positions AS position ON position.id = claim.position_id
WHERE position.state IN ('handed_over', 'season_ended', 'lost');
-- 5. 季末后仍未终结的 position（awaiting_take 的未起写 Take 工作由 000136 处理）
SELECT position.world_id, position.state, count(*) AS positions
FROM public.consignment_custody_positions AS position
JOIN public.consignment_season_windows AS window_row ON window_row.id = position.season_window_id
WHERE window_row.end_utc <= transaction_timestamp()
  AND position.state NOT IN ('handed_over', 'season_ended', 'lost')
GROUP BY position.world_id, position.state
ORDER BY position.world_id, position.state;
ROLLBACK;
```

| 存量 | 查询 | 唯一承接者 | 处置 |
| --- | --- | --- | --- |
| 合同与 Sale / Withdrawal 子项 | 1 | 无写入者：三张表由触发器禁止 UPDATE、DELETE 与 TRUNCATE，运行账号只有 `SELECT, INSERT` | 只读保留；非零意味着已有寄售成交或撤回，旧程序不认识：必须恢复到同版本程序，不能回退。预期为零行，非零按事故处理并先停止外部访问 |
| 寄售来源的义务与履约 | 2 | 000135 的寄售专用领取与寄售发送（通用领取不会领取寄售行） | `contract_id` 非空的行不得交给旧程序；`enqueued`/`manual_reconcile` 是外部结果未知，按[外部历史核对与启动](#6-外部历史核对与启动)用原 Sent/Read Mail 详情核对，绝不自动重发。不得手工改来源列（触发器 `c5_obligation_origin_immutable` 会拒绝） |
| 季末终态 position | 3 | 季任务的关季命令（`close_season`，与 position 终态同事务） | 终态是事实：`season_ended` 之后不再回到非终态，恢复备份时随备份一并回到当时状态；备份之后才终结的 position 在恢复后由 000135 程序的关季任务重新终结 |
| 终态 position 的占用释放 | 4 | 同一关季事务（占用释放守卫只认本事务的季末事件与已结束季窗） | 预期为零行；非零说明占用与终态不一致，先暂停外部访问并保存输出，不要手工改 `consignment_equipment_claims` |
| 季末后未终结的 position | 5 | `in_custody`/`reconcile` 由关季任务终结；`awaiting_take` 留给 000136 的 Take 收口 | 关季任务落后时会有行，补跑关季命令即可，不要手工改 `state`；`awaiting_take` 的实物仍在 Bot 收件箱，回退前不要领取或退回 |

任一表出现与上表预期不符的行，先暂停外部访问并保存查询输出，再回到[恢复流程](#恢复流程)；本节不提供自动差额或迁移工具，业务核销由维护者逐项决定。

## 寄售 000136 回退前的只读核对

跨过迁移 `000136`（breaking）回退，只能恢复升级前备份（见[程序回退](#程序回退)），并按[外部历史核对与启动](#6-外部历史核对与启动)核对外部世界。该迁移放开购买、在途、确领与季末关闭的状态迁移，改写资金分配唯一键并新增 23 张表，旧程序不认识 `sale_pending`、`committed`、`in_transit`、`handed_over`、含合同键的资金分配与现金退件阻断，所以升级后一旦出现购买就不能只换回旧程序。恢复前按下方只读 SQL 核对全部购买、派发、退件接管与拒收存量，存在非零行时必须恢复升级前备份。

以下只含 SELECT，列名取自迁移 `000136`；一律放在只读事务中：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';
SET LOCAL lock_timeout = '1s';
-- 1. 已购未交付的 position 与挂单（旧程序不认识 committed / in_transit / sale_pending）
SELECT position.world_id, position.state, listing.state AS listing_state, count(*) AS positions
FROM public.consignment_custody_positions AS position
JOIN public.consignment_listings AS listing ON listing.id = position.listing_id
WHERE position.state IN ('committed', 'in_transit', 'reconcile', 'handed_over')
   OR listing.state = 'sale_pending'
GROUP BY position.world_id, position.state, listing.state
ORDER BY position.world_id, position.state, listing.state;
-- 2. 派发轮次与尝试：已冻结身份、已起写（有 attempt）而未证明的首派
SELECT round.world_id, obligation.obligation_kind, round.round,
       count(*) AS rounds, count(attempt.attempt_id) AS attempts,
       count(evidence.id) AS evidence_rows
FROM public.consignment_dispatch_rounds AS round
JOIN public.settlement_obligations AS obligation ON obligation.id = round.obligation_id
LEFT JOIN public.consignment_dispatch_attempts AS attempt
  ON attempt.delivery_id = round.delivery_id
LEFT JOIN public.consignment_dispatch_evidence AS evidence ON evidence.attempt_id = attempt.attempt_id
GROUP BY round.world_id, obligation.obligation_kind, round.round
ORDER BY round.world_id, obligation.obligation_kind, round.round;
-- 3. 退件接管：未消费的 intake（远端可能已 Take）与其起写事实
SELECT intake.world_id, intake.leg,
       (start.work_id IS NOT NULL) AS write_started,
       (consumption.id IS NOT NULL) AS consumed, count(*) AS intakes
FROM public.consignment_return_intakes AS intake
LEFT JOIN public.mail_disposition_write_starts AS start ON start.work_id = intake.take_work_id
LEFT JOIN public.consignment_return_consumptions AS consumption ON consumption.intake_id = intake.id
GROUP BY intake.world_id, intake.leg, (start.work_id IS NOT NULL), (consumption.id IS NOT NULL)
ORDER BY intake.world_id, intake.leg;
-- 4. 现金退件阻断：open 的阻断持续禁止该 UID 的现金 opening
SELECT block.uid, block.leg, block.original_mode, block.state, count(*) AS blocks,
       sum(block.amount) AS amount, min(block.opened_at) AS earliest_opened
FROM public.consignment_cash_return_blocks AS block
GROUP BY block.uid, block.leg, block.original_mode, block.state
ORDER BY block.uid, block.leg, block.state;
-- 5. COD 实收、手续费与未核销的 opening 份额
SELECT receipt.uid, count(*) AS receipts, sum(receipt.gross) AS gross,
       sum(receipt.opening_included) AS opening_included, sum(receipt.new_issue) AS new_issue,
       (SELECT count(*) FROM public.consignment_funded_sales AS funded
        WHERE funded.uid = receipt.uid) AS funded_sales,
       (SELECT count(*) FROM public.consignment_opening_slices AS slice
        WHERE slice.uid = receipt.uid
          AND NOT EXISTS (SELECT 1 FROM public.consignment_opening_slice_uses AS use
                          WHERE use.slice_id = slice.id)) AS unused_slices
FROM public.consignment_cod_receipts AS receipt
GROUP BY receipt.uid
ORDER BY receipt.uid;
-- 6. 待执行处罚与账号工作（新购阻断贯穿交接）
SELECT sanction.rule, sanction.state, work.state AS work_state, count(*) AS sanctions
FROM public.consignment_sanctions AS sanction
LEFT JOIN public.consignment_account_work AS work ON work.sanction_id = sanction.id
GROUP BY sanction.rule, sanction.state, work.state
ORDER BY sanction.rule, sanction.state;
ROLLBACK;
```

| 存量 | 查询 | 唯一承接者 | 处置 |
| --- | --- | --- | --- |
| 已购未交付的 position / 挂单 | 1 | 000136 Worker 的首派与退件接管、买家确领证明（`consignment_handoff_proofs`） | 非零意味着 `201 purchased` 已授排他交割权，旧程序不认识：必须恢复到同版本程序；尚未 Send 的单仍保全排他权、价格、首寄与原回执 |
| 已起写未证明的派发与退件 | 2、3 | 同上；Take 起写由 `mail_disposition_write_starts` 唯一，结果未知只读核对 | 已 POST 的项不得重发；已起写的 Take 未消费时保持 `reconcile`，按[外部历史核对与启动](#6-外部历史核对与启动)用原 Sent/Read Mail 详情核对，绝不自动重发、重领或重退 |
| 现金退件阻断与 COD 实收 | 4、5 | 000136 资金写端；阻断只随原资金消费同事务解除 | 非零阻断继续禁止该 UID 的现金 opening，不得凭无消费行放行，也不得在旧程序建立 opening；未用份额与收据保持只读 |
| 待执行处罚与账号工作 | 6 | 000137 账号执行器按原处罚键执行 | `pending` 处罚同时是新购阻断，交接期间保持；不按接管日重算窗口 |

任一表出现与上表预期不符的行（例如 `purchasable=false` 的部署出现 Sale 或派发轮次），先暂停外部访问并保存查询输出，再回到[恢复流程](#恢复流程)；本节不提供自动差额或迁移工具，业务核销由维护者逐项决定。

## 寄售 000137 回退前的只读核对

跨过迁移 `000137`（breaking）回退，只能恢复升级前备份（见[程序回退](#程序回退)），并按[外部历史核对与启动](#6-外部历史核对与启动)核对外部世界。该迁移新增损失证据与案件、受限权利与会话、权利通知 outbox、付款提醒与重列决定、权利请求预算、处罚效果与账号工作结果共 18 张表，并为既有合同回填权利；旧程序不认识这些表与新的命令操作，升级后一旦出现损失案件、权利会话或通知结果就不能只换回旧程序。表的契约见[寄售损失、受限权利与通知](../../docs/contracts/database.md#寄售损失受限权利与通知迁移-000137)。回填的权利动作范围为空，不授予任何操作；沿用[上一节](#寄售-000136-回退前的只读核对)的前提：未开放购买的部署除回填权利外，下列存量预期为零行。

以下只含 SELECT，列名取自迁移 `000137`；一律放在只读事务中，不输出密文、定位符摘要或令牌摘要列：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';
SET LOCAL lock_timeout = '1s';
-- 1. 损失事实与案件的最新结果（旧程序不认识 lost 与人工案件）
SELECT fact.world_id, outcome.outcome, count(*) AS cases
FROM public.consignment_loss_facts AS fact
JOIN public.consignment_loss_cases AS loss_case ON loss_case.loss_fact_id = fact.loss_fact_id
JOIN LATERAL (
  SELECT latest.outcome FROM public.consignment_loss_case_outcomes AS latest
  WHERE latest.case_id = loss_case.case_id
  ORDER BY latest.case_version DESC LIMIT 1
) AS outcome ON true
GROUP BY fact.world_id, outcome.outcome
ORDER BY fact.world_id, outcome.outcome;
-- 2. 权利的最新状态（回填权利为 active 且动作范围为空）
SELECT right_row.world_id, right_row.kind, state.state,
       (cardinality(state.allowed_actions) > 0) AS has_actions, count(*) AS rights
FROM public.consignment_rights AS right_row
JOIN LATERAL (
  SELECT latest.state, latest.allowed_actions FROM public.consignment_right_states AS latest
  WHERE latest.right_id = right_row.right_id
  ORDER BY latest.version DESC LIMIT 1
) AS state ON true
GROUP BY right_row.world_id, right_row.kind, state.state, (cardinality(state.allowed_actions) > 0)
ORDER BY right_row.world_id, right_row.kind, state.state;
-- 3. 未过期挑战与会话（旧程序不认识，不可沿用）
SELECT (SELECT count(*) FROM public.consignment_right_challenges WHERE expires_at > now()) AS live_challenges,
       (SELECT count(*) FROM public.consignment_right_sessions WHERE expires_at > now()) AS live_sessions;
-- 4. 权利通知 outbox：无结果的工作与持有租约的工作（结果 unknown 不得重发）
SELECT outbox.notice_kind, result.result,
       (outbox.claim_token IS NOT NULL) AS leased, count(*) AS works,
       min(outbox.created_at) AS earliest_created
FROM public.consignment_right_notice_outbox AS outbox
LEFT JOIN public.consignment_right_notice_results AS result ON result.work_id = outbox.work_id
GROUP BY outbox.notice_kind, result.result, (outbox.claim_token IS NOT NULL)
ORDER BY outbox.notice_kind, result.result;
-- 5. 付款提醒与重列决定
SELECT 'reminder' AS kind, decision AS value, count(*) AS rows FROM public.consignment_payment_reminders GROUP BY decision
UNION ALL
SELECT 'relist', mode || ':' || outcome, count(*) FROM public.consignment_relist_decisions GROUP BY mode, outcome
ORDER BY 1, 2;
ROLLBACK;
```

| 存量 | 查询 | 唯一承接者 | 处置 |
| --- | --- | --- | --- |
| 损失事实与人工案件 | 1 | 000137 损失案件用例与 Admin 案件流 | 非零意味着已有 position 终局为损失：必须恢复到同版本程序；案件没有金额或付款列，不得在库外补记 |
| 权利 | 2 | 000137 权利用例 | 回填行全部为 `active` 且无动作，可只读保留；出现有动作的权利或非 `active` 状态，说明已有领取或续办发生，必须恢复到同版本程序 |
| 挑战与会话 | 3 | 权利会话用例 | 非零时先停服务，会话与令牌只存摘要且随截止失效，不要凭回退重签 |
| 通知 outbox | 4 | 000137 Worker 的权利通知发送 | 无结果的工作尚未发送，结果为 `unknown` 的绝不自动重发，按[外部历史核对与启动](#6-外部历史核对与启动)用原邮件记录核对；持有租约的工作按围栏自然过期。`notice_kind` 为 `loss_receipt` 的行是历史遗留：这类行没有投递方、永不发送（灭失确认已不再写入），无结果属预期，不需要处置，也不要补发 |
| 提醒与重列决定 | 5 | 000137 Worker | 每合同提醒与每处置重列只作一次，非零时保持原决定，不重算 |

任一表出现与上表预期不符的行，先暂停外部访问并保存查询输出，再回到[恢复流程](#恢复流程)；本节不提供自动差额或迁移工具，业务核销由维护者逐项决定。

## 寄售跨 breaking 迁移回退汇总核对

迁移 `000134`–`000137` 都是 breaking：任一迁移之后写入的寄售事实，旧程序都不认识，回退只能恢复升级前备份（见[程序回退](#程序回退)），并按[外部历史核对与启动](#6-外部历史核对与启动)核对外部世界。以上四节只给出各迁移要核对的存量查询与承接者；[000134](#寄售-000134-回退前的只读核对)、[000135](#寄售-000135-回退前的只读核对)、[000136](#寄售-000136-回退前的只读核对)、[000137](#寄售-000137-回退前的只读核对)未单列查询的表，由本节的逐表行数汇总覆盖，保证四个迁移新增的每个 `consignment_*` 表都被核对到。

以下只含 SELECT，只数行、不取列，因此不会输出预约码、密文、定位符摘要或令牌摘要；表清单由 `information_schema` 动态枚举当前库内全部 `public.consignment_*` 基表，不依赖手写清单。一律放在只读事务中：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '30s';
SET LOCAL lock_timeout = '1s';
SELECT table_name,
       (xpath('/row/c/text()',
              query_to_xml(format('SELECT count(*) AS c FROM public.%I', table_name), false, true, '')))[1]::text::bigint AS row_count
FROM information_schema.tables
WHERE table_schema = 'public' AND table_type = 'BASE TABLE' AND table_name LIKE 'consignment\_%'
ORDER BY 1;
ROLLBACK;
```

读法：

- 全部为零行（迁移 `000137` 为既有合同回填的 `consignment_rights` 与 `consignment_right_states` 除外，其动作范围为空）时，未发生过任何寄售写入，可按[程序回退](#程序回退)只恢复备份。
- 任一表非零，先对照所属迁移的回退前核对节取得该表的承接者与处置；本节不提供自动差额或迁移工具，业务核销由维护者逐项决定。
- 出现非零行而对应迁移的核对节没有列出该表时，按事故处理：先暂停外部访问并保存查询输出，必须恢复到不早于该迁移的同版本程序，不得在库外补记或改写。

## 恢复流程

### 1. 停止服务

```bash
systemctl stop auction-stack.service          # 分体部署
systemctl stop auction-server.service         # 合并部署
```

确认没有其他客户端（报表、手工 psql）连接目标库并阻止重连。合并部署的写库命令须以与 `auction-server` 相同的服务账号执行，`--config-dir` 改为实际目录（示例 unit 为 `/var/lib/auction/config`）；本页其余示例使用分体部署目录。

### 2. 准备同名空库

目标库仍存在时先只读演练，再执行：

```bash
auction-cli --config-dir /etc/auction db rebuild --database auction \
  --maintenance-secrets /etc/auction/maintenance/postgres.toml \
  --owner-secrets /etc/auction/owner/postgres.toml \
  --mode empty-for-restore --backup-manifest /var/backups/auction/auction-<时间>.dump.manifest

# 确认计划后加 --execute --confirm 'REBUILD auction' --receipt /var/backups/auction/rebuild-<时间>.json
```

演练先校验 manifest、archive 摘要并要求备份 schema 不高于当前 CLI，再持锁检查维护库、PG18 可写主节点、目标无自定义 ACL/设置、UTF8、零活动会话、无预备事务与逻辑复制槽。执行时用 `DROP DATABASE … WITH (FORCE)` + `CREATE DATABASE … TEMPLATE template0` 以原 owner、编码、locale、tablespace 与连接上限重建，并写 `auction-postgres-rebuild.v1` 回执。

目标库不存在（例如新集群）时用 `db create --database auction --maintenance-secrets … --owner-secrets …`；新库 owner 是迁移 owner，服务账号不是 owner。**不要在恢复前 `db migrate`**：恢复目标必须没有任何 schema。

### 3. 预检与演练

```bash
auction-cli --config-dir /etc/auction db preflight --database auction \
  --output /var/backups/auction/preflight-<时间>.json
auction-cli --config-dir /etc/auction backup restore --database auction \
  --owner-secrets /etc/auction/owner/postgres.toml \
  --manifest /var/backups/auction/auction-<时间>.dump.manifest --dry-run
```

`restore_preflight_passed = true` 只表示目标空库、无连接、可写主节点，不代表备份可用；dry-run 同时校验 archive。预检与 dry-run 都是时点检查，不能阻止外部客户端之后重连。CLI 不临时撤销数据库 `CONNECT`：当前没有持久化门禁状态及启动恢复路径，进程被强制终止可能使正常客户端访问一直被拒绝。操作者必须从实际恢复前最后一次预检开始，持续阻止所有普通目标客户端连接，直至 `pg_restore` 完成。

### 4. 恢复

```bash
auction-cli --config-dir /etc/auction backup restore --database auction \
  --owner-secrets /etc/auction/owner/postgres.toml \
  --manifest /var/backups/auction/auction-<时间>.dump.manifest \
  --receipt /var/backups/auction/restore-<时间>.json
```

恢复前再次校验 archive，用 `pg_restore --single-transaction --exit-on-error --no-owner --no-privileges` 执行，完成后核对 schema 身份与迁移版本等于备份版本，写 `auction-postgres-restore.v1` 回执。单事务只保证提交前失败可回滚；客户端报错、连接中断或回执缺失都不能证明目标仍为空——保持停机用 `db preflight` 核对，若已提交则不能直接重跑恢复。

备份 schema 不得高于当前 CLI；恢复后对象归迁移 owner（`ownership_restored=false`）。恢复后命令以授权函数 `apply_auction_runtime_privileges()` 是否存在为准（不依赖迁移号）：存在即由迁移 owner 重放（`runtime_privileges_applied=true`），否则服务账号没有对象权限；函数不存在（备份早于最小权限迁移）时回执记 `runtime_privileges_applied=false`、命令仍成功，须先 `db migrate`（或手工 `db grants`）再启动。重放的是备份里那一版授权函数：备份早于迁移 `000163` 时，十几个守卫触发器函数与 `signal_delivery_ready()` 等仍为 PUBLIC 可执行（功能不受影响），随后 `db migrate` 到 `000163` 即收口。`pg_restore` 提交后的重连、preflight、schema 身份与授权重放任一步失败，命令以非零退出，并在 `--receipt` 路径写入失败回执（`outcome=failed`、`stage` 为 `reconnect`/`preflight`/`schema_identity`/`runtime_privileges`、`error`，无 `restored_at`）；此时目标库已被覆盖，保持停机并人工核对。

### 5. 迁移与权限

```bash
auction-cli --config-dir /etc/auction db status
auction-cli --config-dir /etc/auction db grants --owner-secrets /etc/auction/owner/postgres.toml
auction-cli --config-dir /etc/auction db migrate --owner-secrets /etc/auction/owner/postgres.toml
```

复核：`has_schema_privilege('auction_runtime','public','CREATE')=f`、`has_table_privilege('auction_runtime','bids','UPDATE')=f`、`has_table_privilege('auction_runtime','bids','INSERT')=t`。合并部署以服务账号执行 `db migrate`，完成外部历史核对后再启动。

### 6. 外部历史核对与启动

数据库回到备份时刻，但外部世界没有：Bot 可能已寄信、收附件或发帖。再次启动 Worker 前必须先暂停全部外部访问，再用 `recovery external-reconcile` 做有界只读核对；工具只找证据，不自动重发、领取或判定业务完成。

1. 发布带到期时间的暂停（到期自动恢复并留审计）：

   ```bash
   auction-cli --config-dir /etc/auction switch set external_access_paused true \
     --expires-at <RFC3339> --command-id <稳定UUID> --expected-revision <switch list 中的版本> \
     --actor <操作者说明> --reason <非敏感原因>
   ```

   暂停时 `recovery external-reconcile` 才是唯一允许的远端读取；未暂停时 Worker control 返回 `409 not_paused`。结果未知时用同一命令 ID 与参数重试；不要用 `--no-expiry` 代替到期时间。

2. 只读演练并保存回执：

   ```bash
   auction-cli --config-dir /etc/auction recovery external-reconcile \
     --cutoff <恢复点 manifest 的创建时间> --receipt /secure/recovery-<时间>.json
   ```

   工具经 Worker control 读 Sent 与 Read Mail 摘要，只为列表投影匹配的候选 MID 读详情，并读取最多 20 个已发布论坛主题的新楼层。回执的 `sent_complete`/`read_mail_complete`/`errors` 表示扫描覆盖到恢复点；`status=partial` 或截断时不能把“未观察到”当作“未发送”。`--cutoff` 只用于 Sent 与恢复点时钟；Read Mail 始终扫描到末页并按恢复库身份核对。`local.frozen_expectations` 是仍有 fence 的投递数，其余计入 `restored_payload_expectations`（结论记为 `restored_payload`，不是精确证明）。

3. 核对 `deliveries.planned`、`deliveries.unresolved`、`read_mail.missing_locally` 与 `forum.missing_posts`，确认后隔离：

   ```bash
   auction-cli --config-dir /etc/auction recovery external-reconcile \
     --cutoff <同一恢复点> --receipt /secure/recovery-<时间>-applied.json \
     --apply --confirm 'APPLY EXTERNAL RECONCILIATION' --actor ops --scan-id <第一次回执的 scan_id>
   ```

   `--apply` 在单事务内重新锁定投递并核对 fence：唯一匹配与无法唯一归属的投递都改为 `manual_reconcile`，分别追加 `delivery_external_quarantines` 与审计；不重发、不领取、不改写资金/结算。同 `scan_id` 重放幂等。

4. 工具不能自动完成的部分人工核对：备份后已收取的附件与 COD 收款（读恢复库、诊断证据与游戏内领取记录）；缺失的已读入站邮件（按 MID、发件人、标题与时间核对投稿/回执/换绑）；缺失论坛楼层（按 `thread_id`/`post_id` 与 `forum recovery`、`pm list` 核对竞价、notify 与私信）。任何未知 Send 保持 `manual_reconcile`，绝不自动重发。已进入发送阶段、结果未知的结算 Send（备份点已处于 `sending` 或写入未知，不会被步骤 3 隔离）仍只由原 Sent 详情精确证明或 `settlement confirm-sent` 收口。被步骤 3 凭 Sent 匹配隔离的投递（失败码 `external_recovery_sent_match`、`external_recovery_payload_match`）除外，它们目前没有系统出口：`settlement confirm-sent` 不接受这类行（它们没有发送围栏与写入未知事实），Admin“投递队列”也拒绝对它们重试或判失败（Sent 里已有匹配的邮件，重试会重复寄出）；保持人工核对状态，按回执与下面的查询列入清单，在游戏内核对后等待后续版本提供的确认出口，不要直接改数据库。无法唯一归属的投递（`external_recovery_unresolved_send`）在游戏内确认确实未寄出后，仍可在“投递队列”对账重试。

   ```sql
   SELECT d.id, d.failure_code, d.payload_world
   FROM public.deliveries d
   WHERE d.status = 'manual_reconcile'
     AND d.failure_code IN ('external_recovery_sent_match', 'external_recovery_payload_match');
   ```

   寄售派发轮的边界：核对范围只含 `pending`/`claimed` 的投递，恢复库里仍是 `prepared`（已备好、尚未授权）的寄售轮不在扫描之内，工具发现不了它们在恢复点之后是否寄出过；解除暂停前对照游戏内 Sent 人工核对这类轮，发现已寄出时保持暂停并登记给维护者。寄售轮被步骤 3 隔离后（恢复身份由载荷里的装备清单重建，已寄出的原件轮按这份身份匹配到 Sent，失败码通常为 `external_recovery_payload_match`、`match_evidence` 为 `restored_payload`，不是精确证明）与其他隔离投递一样没有系统出口：投递保持 `manual_reconcile`、订单停在待人工核对，须逐单在游戏内核对后登记给维护者，不会自动重发。

5. 确定恢复后先解除暂停（或等待到期），再启动对应 unit；通过 Admin“投递队列”“结算报表”复核，核对完成后才恢复之前停用的外部功能。

## runtime 配置命令需要人工核对

适用现象：Admin 启动失败并报“恢复 runtime 配置失败（未完成命令：<command_id>）”，或保存配置返回 503 `reconciliation_required`。账本里有一条旧的更新命令结果未定，处理前任何新的保存都不会执行。

参数通不过现行校验、且确定没有写进 runtime 文件的命令（`state = pending`，文件仍是旧内容）不属于这种情况：Admin 启动或下一次保存时会把它记为 `unknown`/`candidate_rejected`（日志操作名 `reject_candidate`），之后不再挡住新的保存。若仍要让旧命令里的参数生效，在页面上重新提交即可。

程序在开始替换文件前先把命令记为 `unknown`/`replace_unknown`，应用后转为 `applied`，确定没写成时退回 `pending`。迁移 `000182` 之前的版本没有这一步，它留下的 `pending` 命令也可能写过文件。升级前清点到这类行时，先在旧版本上重启 Admin 收口；收不了口、又怀疑文件换过后被人改回的，先核对清楚再升级：升级后只要文件是旧内容、参数又通不过校验，就会按未生效处理。

1. 在只读事务里确认结果未定的命令：

   ```sql
   BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
   SELECT command_id, state, unknown_category, actor_id, occurred_at, old_fingerprint, new_fingerprint
   FROM public.runtime_config_admin_commands
   WHERE state IN ('pending', 'unknown') AND unknown_category <> 'candidate_rejected';
   ROLLBACK;
   ```

2. 重启 Admin 会尝试收口：文件已是新内容时补记为已应用；文件仍是旧内容、候选又能通过校验时，会照原命令重新写文件。不希望这条旧命令生效的，先不要重启，也不要保存新配置，按第 4 步处理。
3. `state = pending` 重启后仍然失败时，多半是部署配置（`admin.toml`、`worker.toml` 或敏感 TOML）读不到、被改过，按启动日志修好后重启。
4. `state = unknown` 重启后仍报需要人工核对时，说明文件内容既不是旧的也不是新的，或者候选通不过校验、又无法排除当时写过文件；报“runtime 配置持久化命令损坏”时，说明账本行本身读不通。目前没有对应的 CLI 命令：保留现场，把命令 ID、查询结果与日志交给维护者处理，不要直接改库。

## 演练

恢复演练每月一次。每次演练成功后，把 `backup restore` 写出的 `auction-postgres-restore.v1` 回执（或 `conclusion.result` 为 `passed` 的迁移演练回执）复制到主机的演练回执目录（模板为 `/var/lib/auction/restore-drills`，0700，归运行账号）；`auction-cli alert report --restore-drill-dir` 据此判断，超过 35 天没有成功演练时产生摘要级 `restore_drill_overdue`。回执只能复制原件，不要手写或修改。目录内的 `.json` 须是 owner-only 单链接普通文件（`install -m 0600` 即可），否则 `alert report` 报来源不可读，而不是静默跳过。

定期在**隔离的 PostgreSQL 实例**上演练完整恢复。使用同名数据库（manifest 绑定库名摘要，不能恢复到其他库名）。一次性演练库可用 `db rebuild --ephemeral` 替代备份前提做 `fresh-schema` 重建，实际执行仍须提供 `--execute --confirm 'EPHEMERAL <库名>' --receipt <新回执>`；它不会生成恢复所需的空库，`empty-for-restore` 模式必须提供 `--backup-manifest` 且不接受 `--ephemeral`。

一次完整月度演练的最小命令序列（隔离实例，示例路径）：

```bash
# 1) 选取并校验恢复点（隔离配置指向 55432，不连生产）
auction-cli backup verify --database auction --manifest /srv/drill/source.dump.manifest
# 2) 准备空库 → 预检 → dry-run → 恢复
auction-cli db rebuild --database auction --maintenance-secrets … --owner-secrets … \
  --mode empty-for-restore --backup-manifest /srv/drill/source.dump.manifest \
  --execute --confirm 'REBUILD auction' --receipt /srv/drill/rebuild.json --no-systemd
auction-cli db preflight --database auction --output /srv/drill/empty-preflight.json
auction-cli backup restore --database auction --owner-secrets … \
  --manifest /srv/drill/source.dump.manifest --receipt /srv/drill/restore.json --no-systemd
# 3) 只读核对后把回执原件复制到演练目录（含 migrate/db status 结果）
install -d -o auction -g auction -m 0700 /var/lib/auction/restore-drills
install -o auction -g auction -m 0600 /srv/drill/restore.json \
  /var/lib/auction/restore-drills/restore-$(date -u +%Y%m%dT%H%M%SZ).json
auction-cli --config-dir /etc/auction alert report --backup-output-dir /var/backups/auction/scheduled \
  --backup-state-dir /var/lib/auction/backup --restore-drill-dir /var/lib/auction/restore-drills
```

演练不通过（恢复回执为 `outcome=failed`、`schema_version` 不符、`runtime_privileges_applied=false`、只读核对发现差异）时不要复制回执；保留失败证据并按[回执状态判读](#回执状态判读)处理。

含迁移版本部署前，还须按[ops/deploy/MIGRATION-DRILL.md](MIGRATION-DRILL.md)用最新备份和候选程序完成升级、readiness 并留存[ops/deploy/migration-drill-receipt.template.json](migration-drill-receipt.template.json)。恢复演练与新空库安装不能替代旧备份到候选 schema 的升级演练；该回执中的完整停机耗时用于设置 CLI 时段保护窗口。

## 全新空库

需要一个带当前 schema 的全新库（例如测试环境）时：

```bash
auction-cli db rebuild --database auction --maintenance-secrets … --owner-secrets … \
  --mode fresh-schema --backup-manifest <现有库的备份 manifest> \
  --execute --confirm 'REBUILD auction' --receipt <回执>
```

或对新建的空库直接执行 `auction-cli db migrate --owner-secrets …`（空库执行全部迁移时 000081 会自动授予运行账号权限）。

## 回执状态判读

本页拥有恢复/重建/演练的操作步骤与回执判读；子命令参数与退出码由[apps/auction-cli/README.md](../../apps/auction-cli/README.md)拥有。

`auction-postgres-restore.v1`（`pg_restore` 提交后校验失败时同格式写 `outcome=failed`、`failed_at`、`stage`、`error`，不含 `restored_at`，不是演练证据）：`restored_at`（UTC，演练目录只认此格式）、`database`（须等于 manifest 原库名）、`archive_file_name`/`archive_sha256`/`manifest_sha256`、`schema_version`（须等于 manifest 版本）、`single_transaction`（恒 true）、`ownership_restored`/`privileges_restored`/`runtime_privileges_applied`（`ownership_restored` 恒 `false`；后两者取值相同，`true` 表示已重放授权，`false` 表示备份中没有授权函数，服务账号缺少对象权限，须先 `db migrate`/`db grants`）、`scope_evidence_present`（只表示带 sidecar，不表示已核对）。

`auction-postgres-rebuild.v1`：`outcome`（`completed`/`failed`）；`rebuild`（DROP/CREATE 成功时的原/新 OID、owner 与建库参数）；`failure.stage`（`drop_database`、`create_database`、`verify_recreated_database` 或 `migrate`）；`failure.database_dropped`/`database_recreated`（`null` 表示无法确认）。

失败关闭：回执缺失、`outcome != completed`、`schema_version` 与 manifest 不符、`runtime_privileges_applied=false`、恢复回执为 `outcome=failed`、或响应丢失为 `null` 时，保持三角色停止并人工核对 catalog 与备份；不得启动 Worker、重跑破坏性命令或把“未观察到”当未执行。用 `db preflight` 与 `psql` 核对库是否存在、是否为空、OID 是否变化；进程在 DROP 后被强杀可能来不及写回执，此时以 catalog 与备份为准。

## 数据保留

`auction-cli db inventory` 按[ops/deploy/retention-policy.v2.json](retention-policy.v2.json)统计各数据族的规模，只读、不授权任何归档或删除。`auction-cli db retention-dry-run` 按政策期限统计运行态族的候选行与加密诊断文件候选数，只执行 SELECT 并输出带 `run_id` 的私有回执；`mutation_executed`/`deletion_authorized` 恒为 false。审计、资金与业务事实永久保留。

实际清理只经 `auction-cli db retention-purge`：它绑定 15 分钟内、当前政策身份的演练回执与逐数据族 `approval_token`，要求 `--execute`、`PURGE <库名>` 逐字确认和不可覆盖回执；只删除政策 v2 的运行态行与普通过期诊断文件，有效/永久会话、未解决失败、写入未知诊断与审计/资金/业务事实永不删除。每批独立事务，批准计数是硬上限，漂移候选留待重新演练；数据库执行开始后无论成功或失败都会追加 `auction.retention.purge` 审计。例外：加密诊断文件先于数据库行删除，文件已删而数据库执行在开始前就返回错误（如演练回执过期、目标不符）时没有该审计，只有 CLI 写出的本地失败回执（`outcome=failed`、`execution=null`、实际文件删除结果）；须人工核对后重新演练并批准，见[apps/auction-cli/README.md#恢复预检与保留盘点](../../apps/auction-cli/README.md#恢复预检与保留盘点)。执行前仍须由用户批准候选计数，且建议先在隔离克隆实例演练。
