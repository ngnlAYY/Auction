# auction-cli

[docs/README.md](../../docs/README.md) · [ops/README.md](../../ops/README.md) · [ops/config/README.md](../../ops/config/README.md) · [ops/deploy/RECOVERY.md](../../ops/deploy/RECOVERY.md)

Auction 的运维命令行：配置与部署预检、分体 systemd 部署的顺序启停、数据库迁移/建库/备份恢复/重建，以及凭据、论坛、装备 PM、邮件证据、Bot 资金和结算异常等显式运维入口。

CLI 写入审计的 `source=cli`，并按主机追加 `entrypoint=cli`、`os_uid` 与可选 `sudo_user`；`--actor` 仍是必填的人工说明，不替代主机身份。Admin 写入保持 `source=admin`，不附加 CLI 身份。例外是四类维护/报告审计：`db retention-purge`（`auction.retention.purge`）与 `keys reencrypt`（`system.data_key_reencrypt`）保持 `actor_type=system`、`source=system` 并在 metadata 中追加同样的主机身份；`db inspect-consistency`（`auction.consistency.inspect`）保持 `actor_type=system`、`source=system`，只追加巡检报告而不附加主机身份；`db report-solvency`（`auction.solvency.report`）保持 `actor_type=worker`、`actor_id=auction-reconciliation`、`source=worker`，向 `audit_records` 追加偿付能力报告，不附加主机身份，也不改账或授权资金动作。

它只装配既有的配置 loader、应用端口与存储实现，不绕过领域规则、幂等账本或追加式审计；普通服务启动不会隐式迁移、备份或删库。显式维护使用本工具；合并部署另允许在首次设置网页确认后初始化专用空库。参数的权威说明是 `auction-cli <命令> --help`。

## 构建

```bash
cargo build --locked --release -p auction-cli
```

发布包中的 `bin/auction-cli` 由同一命令构建（见[ci/README.md](../../ci/README.md)），仅支持 Linux x86_64。feature `consignment-dev-preview` 只用于本地调试构建免 `RECEIPT.v1` 回执开启寄售，发布构建即使误带也拒绝开启，见[docs/development.md#本地寄售市场预览](../../docs/development.md#本地寄售市场预览)；未启用时 `config check` 与 `keys` 校验 `[consignment]` 须通过 `[web].mount_root` 下的 `RECEIPT.v1` 校验。

## 通用约定

- **配置目录**：全局参数 `--config-dir <DIR>`（默认 `/etc/auction`）指向含 `public.toml`、`admin.toml`、`worker.toml` 的目录，分体部署与合并部署（`auction-server` 的 `--config-dir`）使用同一布局。相对路径按当前目录解析。
- **数据库来源**：数据库、凭据、邮件、资金与结算命令统一读取 `worker.toml` 及其敏感文件中的 `[database]`；三角色指向同一数据库由 `config check` 保证。连接串、口令、Cookie 与数据密钥不会出现在参数、输出或日志中。
- **输出**：成功的结构化结果以单个 JSON 文档写入 stdout；进度与诊断写入 stderr，进度前缀 `[auction-cli]`，顶层错误前缀 `auction-cli:`。失败可能没有 JSON，或已先输出状态 JSON；脚本应结合退出码判断结果，不要解析错误文本。
- **文件权限**：进程以 `umask 077` 运行；证据、回执、备份与 manifest 以 `create_new` + `0600` 写入，父目录须为非符号链接、禁止 group/other 写入，已存在的目标一律拒绝覆盖，并在报告成功前同步文件与父目录。

### 退出码

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功（`--help`、`--version` 同样为 0） |
| `2` | 参数错误（包括窗口越界、force/reason 缺少配对、原因空白或格式非法），或 `config` 命令失败 |
| `3` | `db`、`backup` 命令失败；定时备份的配置、水位、锁、超时、创建、校验、异机副本或清理失败也使用此码，打卡失败不改变退出码 |
| `4` | `service` 命令失败、时段门禁拒绝/查询失败未强制，或部署未完全就绪 |
| `5` | 业务运维命令失败、被拒绝，或已提交但需要人工处理（如资金账户冻结） |

## 命令一览

| 命令组 | 子命令 | 是否写入 |
| --- | --- | --- |
| `config` | `show <role>`、`check [--strict]` | 只读文件 |
| `switch` | `list`、`set`、`clear` | set/clear 追加运行时开关事实与审计，三角色约 5 秒内生效 |
| `service` | `status`、`start`、`stop`、`restart`、`receipt list/show` | 启停 systemd unit；start/restart 执行迁移并追加部署回执；receipt 只读状态目录 |
| `deploy` | `<制品目录> [--dry-run]` | 停机、备份、逐个原子替换为 CI 制品程序（中途失败时换回已替换的程序）并迁移；`--dry-run` 只核对并输出计划，见[制品部署与回退](#制品部署与回退) |
| `rollback` | `--receipt-id <deploy_receipt_id> [--dry-run]` | 换回 `deploy` 保留的旧程序、不执行迁移；中间迁移须全部登记为 `compatible`；已开启一口价挂单时在停机前拒绝，见[回退](#回退) |
| `db` | `status`、`migrate`、`grants`、`create`、`preflight`、`inventory`、`retention-dry-run`、`retention-purge`、`inspect-consistency`、`asset-reports`、`report-solvency`、`rebuild` | `migrate`/`grants`/`create`/`rebuild`/`retention-purge` 写入；`inspect-consistency`、`report-solvency` 只向 `audit_records` 追加巡检或偿付能力报告；`status`、`preflight`、`inventory`、`retention-dry-run`、`asset-reports` 只读 |
| `backup` | `create`、`verify`、`restore`、`scheduled`、`scope-extract` | restore 写数据库；scheduled 写本地备份/回执并按资格清理，可选 age 加密/R2 副本与外部打卡；scope-extract 只写新的解出目录 |
| `wal` | `archive`、`base-backup`、`upload` | archive/base-backup 写本地暂存（`archive_command` 与每周 timer 入口）；upload 读暂存、写 R2 `wal/` 与 `base/` 前缀，按规则清理本地副本 |
| `alert` | `report` | 只读主机证据；写入 `backup`/`wal` 两个运维告警来源 |
| `credential` | `list`、`import` | import 写入 |
| `keys` | `status`、`reencrypt` | reencrypt 默认演练；`--apply` 写入信封并追加审计 |
| `forum` | `recovery`、`authorize-retry` | authorize-retry 写入 |
| `user` | `rename-preview`、`rename` | rename 写入；见[论坛撞名后释放旧名](#论坛撞名后释放旧名) |
| `pm` | `list`、`reconcile` | reconcile 写入 |
| `mail` | `export-evidence`、`inspect-sent`、`poll-status`、`skip-message` | 导出只读本地归档；Sent 核查还读取数据库与远端邮件，结果写入本地文件；`poll-status` 只读数据库；`skip-message` 默认演练，`--apply` 追加人工跳过记录 |
| `funds` | `preview`、`open-record-only`、`reconcile` | 后两者写入 |
| `settlement` | `equipment-loss <LOT_UUID>`、`confirm-sent <DELIVERY_UUID> --evidence <JSON>`、`release-unsent <DELIVERY_UUID>` | 默认只读；`--execute` 记录相应人工处置、Sent 证明或资金占用释放 |
| `recovery` | `external-reconcile` | 默认只读扫描；`--apply` 把精确 Sent 匹配隔离为人工对账，见[恢复后外部核对](#恢复后外部核对) |
| `web` | `verify`、`materialize-legacy`、`install`、`switch`、`status`、`drill-verify` | install/switch/materialize-legacy 写静态挂载根；verify、status、drill-verify 只读；都不连接数据库、不停服务，见[页面静态挂载](#页面静态挂载) |
| `consignment` | `refresh-rights`、`refresh-order-heads`、`stuck-exits` | 追加寄售权利状态版本，见[寄售权利补刷](#寄售权利补刷)；补齐或重算订单持久行，见[寄售订单持久行重算](#寄售订单持久行重算)；只读列出状态出口上的滞留存量，见[寄售滞留清单](#寄售滞留清单) |

## 配置检查

```bash
auction-cli --config-dir /etc/auction config show worker
auction-cli --config-dir /etc/auction config check --strict
```

`config show` 加载单个角色并输出有效配置的安全投影：文件路径、监听、数据库后端、可观测性开关、HTTP 安全、会话、拍卖模板摘要、Worker 子系统开关与密钥“是否配置”，不输出任何秘密值。

`config check` 联合加载三角色，核对：三个角色文件、`common_file`、`secrets_file`、`runtime_config_file` 均为非符号链接普通文件，且三角色引用同一 `common_file` 与同一（或全部省略的）`runtime_config_file`；三角色数据库为同一 PostgreSQL 目标且 `equipment` 密钥环一致，Public 配置了 `credential_data_key` 时其 `credential` 密钥环也须与 Admin、Worker 一致；Admin/Worker 的拍卖模板与排期、control socket、四个域的密钥与旧密钥数组一致，Admin 若配置 `worker_config_file` 必须指向本目录的 `worker.toml`；装备规则与 `bot_players` 名单一致；Worker 备份策略范围与可选打卡地址合法，报告只给“是否配置”；Public/Admin 监听合法且不与 Worker control socket 冲突；配置目录与普通文件禁止 group/other 写入、敏感文件仅 owner 可访问，runtime 文件必须是 `0640` 且父目录禁止他人写入；`common_file` 与 `secrets_file` 的父目录也须为非符号链接目录且禁止他人写入。非严格模式把权限类问题放进 JSON `warnings`，`--strict` 直接失败；生产部署门禁必须使用 `--strict`。字段语义与各区块约束由[ops/config/README.md](../../ops/config/README.md)拥有。

三角色从共同的配置文件加载 `[consignment]`。`config check` 与 `keys`（`status`/`reencrypt`）使用与服务进程相同的 `process_consignment_activation`（`WebStackBinary::Cli`）核对制品能力：开启寄售时必须核对 `[web].mount_root` 下的页面栈回执 `RECEIPT.v1`（仅同时启用 `consignment-dev-preview` 与调试断言的本地构建免回执），各服务进程启动时各自核对自身二进制摘要，见[docs/development.md#本地寄售市场预览](../../docs/development.md#本地寄售市场预览)。

## 分体部署编排

`service` 只用于分体 systemd 部署（三个角色各自一个 unit）。合并部署（`auction-server`）由 supervisor 自行编排；`service start/restart` 发现该配置目录对应的 `owner.lock` 时拒绝执行。`status/stop` 仍查询或停止所指定的分体 unit，不能用于管理 supervisor。

```bash
auction-cli --config-dir /etc/auction service status
auction-cli --config-dir /etc/auction service start \
  --owner-secrets /etc/auction/owner/postgres.toml --startup-timeout-seconds 30
auction-cli --config-dir /etc/auction service restart --owner-secrets /etc/auction/owner/postgres.toml
auction-cli --config-dir /etc/auction service stop
# 按演练回执设置本次窗口；默认 60 分钟
auction-cli --config-dir /etc/auction service restart \
  --owner-secrets /etc/auction/owner/postgres.toml --protection-window-minutes 90
# 人工例外，原因会进入输出/journal，不能填写秘密或玩家信息
auction-cli --config-dir /etc/auction service stop --force --reason '紧急修复主机磁盘故障'
```

`start/restart` 必须带 `--owner-secrets`：迁移以迁移 owner 执行，即使没有待执行的迁移也要提供（缺少即参数错误，退出码 2）。该文件只供 CLI 读取（root 0600），三个运行角色不得引用；`status/stop` 不需要它。

其余参数与默认值以 `service <子命令> --help` 为准，下列取值约束须知：

- `--state-dir`（默认 `/var/lib/auction/deployment`）是部署状态目录，见[部署状态目录](#部署状态目录)。
- `start/restart --startup-timeout-seconds` 是每角色 readiness 的完整预算（状态查询、探测、进程身份复核及轮询等待），范围 1–300，默认 30；`systemctl start` 本身另有 90 秒上限。
- `stop/restart --protection-window-minutes` 范围 1–10080，默认 60；运维须依据[ops/deploy/MIGRATION-DRILL.md#停机时长与窗口](../../ops/deploy/MIGRATION-DRILL.md#停机时长与窗口)设为至少实测停机时长的 3 倍。
- `--force --reason <文本>` 必须配对，原因为 1–1024 字节、首尾无空白且不含控制字符的单行文本；`--backup-id` 为 1–256 字节的同类文本，仅写入回执；`--actor` 为 1–128 字节，缺省依次取 `SUDO_USER`、`USER`、`LOGNAME`，都不可用时记为 `uid:<euid>`。

- **start**：取得部署锁（`<state-dir>/deployment-control.lock`，状态目录与祖先的核对见[部署状态目录](#部署状态目录)）→ `config check --strict` → 核对三个 unit 均已装载、`Environment=AUCTION_CONFIG_FILE` 是绝对路径且与 `--config-dir` 中的角色文件是同一文件、Admin runtime 文件与父目录归 Admin unit 的固定 `User` 所有（不接受 `DynamicUser`）→ 三角色全部运行时只按顺序复核 readiness 并返回 `already_running`；部分运行或处于转换状态则拒绝 → 检查 TCP 监听端口可绑定 → 执行迁移 → 按 Worker → Admin → Public 逐个 `systemctl start`，等待 unit 为 active 且应用 readiness 返回 HTTP 200，探测前后 `MainPID` 与 `InvocationID` 不变。任一角色失败时反序停止本次启动的全部 unit；已提交的迁移不会回退。成功、`already_running` 与失败都会追加部署回执。
- **readiness**：Public/Admin 探测 `GET /health/ready`（TCP 或 Unix socket），Worker 探测 control socket 的 `GET /v1/health/ready`。Worker control 只接受 `allowed_peer_uids/gids` 中的调用者，**以 root 运行 `service` 时须把 `0` 加入 `allowed_peer_uids`**，否则 Worker 永远无法判定就绪；因此 `service start` 也要求启用 `[worker.control]`。
- **restart**：先完成与 start 相同的预检（新配置不可用时不停止现有服务），再读取只读时段证据；允许或已声明人工例外后，按 Public → Admin → Worker 停止，随后迁移并顺序启动，并追加与 start 相同的部署回执。从停止第一个 unit 之前到回执写出为止屏蔽 SIGHUP/SIGINT/SIGTERM：SSH 断线不会把服务留在停止状态而没有回执；口径与局限见[制品部署与回退](#制品部署与回退)的“停机窗口内的信号”。停止或启动失败时退出码非零、失败回执已追加，按错误提示用 `service status` 核对后执行 `service start`（仍有角色在运行时先 `service stop`）。
- **stop**：取得部署锁，读取只读时段证据；允许或已声明人工例外后，按 Public → Admin → Worker 逐个停止，并确认每个 unit 已停止后才处理下一个。

[ops/deploy/systemd/auction-stack.service.example](../../ops/deploy/systemd/auction-stack.service.example) 把 `service start/stop` 包装为 oneshot unit，用于开机按顺序拉起；它的 `ExecStart` 同样带 `--owner-secrets /etc/auction/owner/postgres.toml`。

### 部署状态目录

`--state-dir`（标准布局 `/var/lib/auction/deployment`）存放部署控制锁、回执 `receipts/` 与回滚记录 `rollback/`。能改写它任一级父目录的账号就能把整个目录改名并换上另一棵树：已持有的锁留在旧目录，第二个部署进程会在新目录取得另一把锁，按路径读取的回执、回滚记录与保留程序也会落到另一棵树。因此 `service start/stop/restart`、`deploy`、`rollback` 与停机维护命令（见[停机门禁](#停机门禁)）取锁前只读核对：

- 从根开始的每一级父目录：非符号链接的真实目录，归 root 或当前账号所有（以 root 运行即只能是 root；root 拥有的 sticky 目录除外），禁止 group/other 写入；
- 状态目录本身：归当前账号、禁止 group/other 访问（0700）；不存在时只以 0700 创建这一级，父目录必须已存在，不替调用方建立祖先；
- 锁文件、回执与 `record.json`：当前账号所有、单链接、owner-only 的普通文件；回滚记录目录与 `bin/` 同为 owner-only，保留程序禁止 group/other 写入。

核对通过后以 `O_DIRECTORY | O_NOFOLLOW` 打开并固定状态目录，之后的锁、回执、回滚记录与保留程序都相对这个描述符打开，不再按路径解析；`rollback` 先取锁，再经它读取回滚记录、部署回执与保留程序，安装时也从固定的记录目录读取程序。`service` 的迁移或停机、`deploy`/`rollback` 的停机之前，再核对路径仍指向持锁时固定的目录、父目录仍然可信，被改名或替换时失败关闭。任一项不满足都在锁、停机与写入之前拒绝并点名路径，不自动 `chown`/`chmod`：按[ops/README.md#目录与账号](../../ops/README.md#目录与账号)把 `/var/lib/auction` 设为 root:root 0755、状态目录设为 root 0700，运行账号的数据放在其下各自的子目录。`service receipt list/show` 只读打开状态目录，按同一口径核对，不创建目录。

### 部署回执

`service start/restart` 通过部署锁与预检后，在迁移和启停完成时把本次结果追加到 `<state-dir>/receipts/<receipt_id>.json`；`already_running`、启动失败、readiness 超时与回滚不完整也留下回执。`deploy`/`rollback` 在停机后追加同一格式的回执，见[部署回执扩展](#部署回执扩展)。回执取代在服务器上手工维护的部署 README，是部署历史的查询入口：

```bash
# --state-dir 是 service 的参数，须写在 receipt 子命令之前
auction-cli service --state-dir /var/lib/auction/deployment receipt list --limit 20
auction-cli service --state-dir /var/lib/auction/deployment receipt show <receipt_id>
```

查询只读状态目录：不取部署锁、不连接数据库、不要求 systemctl，状态目录与祖先按[部署状态目录](#部署状态目录)的口径核对。目录不存在表示还没有回执；损坏、未知格式、重复 `receipt_id`、符号链接、属主或权限不符（回执须为 owner-only 普通文件）或文件名与内容不符时失败关闭，不返回部分记录。

新回执的格式为 `auction-deployment-receipt.v2`；此前写出的 `auction-deployment-receipt.v1` 回执原样兼容读取、不改写，两者的公共字段相同，区别只在 `deploy`/`rollback` 的 `deploy` 段（见[部署回执扩展](#部署回执扩展)）。闭集字段：

| 字段 | 内容 |
| --- | --- |
| `action` | `start` / `restart`（另有 `deploy` / `rollback`） |
| `outcome` | `succeeded` / `already_running` / `failed` |
| `backup_id` | `--backup-id` 原值；未提供为 `null`，不触发备份或恢复 |
| `migration` | `before_version`/`after_version`/`expected_version`/`applied`；未执行迁移（含 `already_running` 与 `rollback`）为 `null`；发布 v2 成功 `deploy` 回执须记录迁移结果，即使 `applied = 0` |
| `artifacts` | 实际运行角色的 `/proc/<pid>/exe` 路径与 SHA-256/字节数；发布成功 `deploy` 或 `rollback` 回执须包含 Worker、Admin、Public 的完整观测。服务启停及失败回执可用 `null` 表示无法核验的身份，历史回执按旧格式读取 |
| `failure` | 失败摘要（≤1024 字符的单行文本）；成功时为 `null` |

回执只追加：目录以 0700 创建，内容先写入 0600 临时文件并 fsync，再以 `RENAME_NOREPLACE` 发布；同一 `receipt_id` 不覆盖，更正只能形成新回执。写入与定时备份状态共用同一私有目录实现，回执目录经持锁时固定的状态目录描述符打开，不重新解析路径。目录默认 `<state-dir>/receipts`；把 `common.toml [backup.scope].deployment_receipts_dir` 指向该目录即可随备份范围加密归档。回执不参与启停决策，也没有独立状态机；`service stop` 不写回执。

### 停机时段门禁

在首个 `systemctl stop` 前，从 Worker 数据库读取同一可重复读只读快照，不加行锁/advisory lock、不写入。仅以下业务条件阻挡：

1. `public.auctions.status = 'final'` 的任一场次，不根据排期推测 Final，也不因其截止已过而放行。
2. `public.lots.status = 'live'` 且 `effective_end_at <= protected_until`（数据库检查时刻加保护窗口），包括已过截止但生命周期尚未关闭的 lot，等于窗口末端也阻挡。软截止与提前结算均以持久化的 lot 有效截止为准，不使用场次名义结束时间。

慢速代理的调度来源是 `lots.slow_due_at`，它本身不触发门禁；只有其 lot 满足上述截止条件才计入。Live 的其余时段允许重启，持久化代理任务在恢复后顺延执行。查询、连接、配置加载或行解码失败（含 live lot 缺截止）默认失败关闭，退出码 4，尚未发出任何停止请求。`start` 不查此门禁。

`--force --reason` 只绕过时段阻挡或证据不可用，仍读取并记录能取得的证据，不绕过 restart 的配置/unit 预检、部署锁、停止确认、迁移或 readiness。已过截止却长期仍为 live 的 lot，须先人工排查生命周期与收尾故障，再以 `--force --reason` 声明例外。窗口用 CLI 参数而非角色 TOML：这是本次运维停机的预算，调用时可按演练结果设置，无需重启角色；CLI 只校验数值范围，不自动读取演练回执或保证三倍关系。systemd 包装调用默认用 60 分钟；需要更大窗口时由运维在包装命令中显式传参。

停止前向 stderr 输出一行 `stop/restart 停机时段门禁：<JSON>`，正常保存到 journal；内容为 `outcome=allowed/blocked/forced`、`protection_window_minutes`、`force`、`reason`、`snapshot`、`query_error`。snapshot 只含数据库 `checked_at/protected_until`、`final_auctions`（场次 ID 与有效截止）和 `ending_lots`（场次/lot ID 与有效截止），无玩家信息；证据不可用时 snapshot 为 null，query_error 为安全分类。未强制的拒绝还输出单个 stdout JSON（`action=stop/restart`、`outcome=blocked`、`shutdown_gate`），然后以 4 退出。成功 stop 的 JSON 增加 `shutdown_gate`；成功 restart 沿用既有 `action=start`、`outcome/migration/roles` 并增加 `shutdown_gate`。后续停止/迁移/启动失败可能没有 stdout 结果，停止前的 stderr 声明仍保留；这里不新增持久回执文件。

门禁是检查时刻的快照，不阻止并发竞价或生命周期推进，也不能拦截直接 systemctl、合并部署、主机重启与系统自动更新；这些绕过 CLI 的停机边界由主机加固基线约束，见[ops/README.md#停机时段保护](../../ops/README.md#停机时段保护)。

## 制品部署与回退

`deploy` 把一份解压后的 CI 发布包换成线上运行程序，只支持分体部署；合并部署的支持另行决定。命令必须由制品内的 `auction-cli` 执行。`--package-sha256` 对新格式包（带 `docs/WEB-STACK.v1`，0.1.9 起）一律必填，旧格式包含迁移时必填：这是由 `ci/release/verify-deployment-package.sh` 校验来源后、对该次 Release 外层 tar.gz 计算的 64 位小写 SHA-256，解压目录本身不能代替此摘要。新格式包还必须传 `--verification-receipt`（与 `web materialize` 同名同文件）：`verify-deployment-package.sh` 必须带 `--receipt` 运行，回执随包带到服务器；回执须由待部署版本 tag 检出中的脚本生成（`auction-package-verification/2`，缺包内清单摘要的旧版本回执被拒），回执摘要须等于 `--package-sha256`，解压目录的 `SHA256SUMS` 摘要须等于回执的 `package_checksums_sha256`（目录不是从已验证压缩包解出时在此拒绝），并核对包名、提交、tag、`provenance=verified`、`web_stack_id` 与 24 小时有效期（演练与正式执行各自都要在期内，超期重新验证）。缺回执、缺摘要或任一不符，在 `--backup-dir` 检查与任何锁、systemctl、数据库访问之前拒绝，`--dry-run` 同样执行，不停机、不安装、不写部署回执。旧格式包（`< 0.1.9`）回执可缺，给了则必须同时给摘要并全部对上。`rollback` 不接收发布包，不适用。`artifact.previous_version` 必须等于当前安装的三个角色 SHA-256 匹配到的最新成功 deploy/rollback 身份回执中的 `deploy.roles.package`；它表示停机测量时的旧角色制品包，不是 schema 版本或 CLI package。找不到匹配的旧角色身份时含迁移部署失败关闭。迁移集合与期望 schema 版本仍来自正在运行的二进制，因此运行程序 SHA-256 必须等于制品 `bin/auction-cli`，否则在任何停机前拒绝。

**停机窗口内的信号。** 从停机之前到成功或失败回执写出为止，`deploy`、`rollback` 与 `service restart` 屏蔽 SIGHUP、SIGINT、SIGTERM 的默认终止行为（经 `auction_process::TerminationShield`；`database rebuild --execute` 从开始 DROP 前到命令结束同样屏蔽），收到信号只打印“部署已进入停机窗口，将继续执行到写出回执”一类提示，流程照常走完或经现有失败路径写出失败回执；窗口之前的门禁与 `--dry-run` 保持默认行为。局限：SIGKILL 不可捕获，被 SIGKILL 杀死后须按[ops/deploy/RECOVERY.md](../../ops/deploy/RECOVERY.md)手工换回；终端 Ctrl-C 仍会送达同一前台进程组中的子进程（`pg_dump`、`systemctl`、旧 CLI），子进程失败会形成失败回执，这是可接受的结果；订阅信号失败时在停机前拒绝。终端断开（SIGHUP 的主要来源）后 stderr 不可写，进度提示与最终错误行会被静默丢弃（尽力而为输出，不 panic、不影响流程），结果以持久回执为准。建议在 tmux 或 `systemd-run` 下执行部署，避免终端断开。

`backup restore` 从发出 `pg_restore` 到回执写出为止同样屏蔽这三种信号（终端 Ctrl-C 仍送达 `pg_restore` 子进程，单事务恢复随之回滚）。

把通过来源校验的同一外层 tar.gz 的 `sha256sum` 第一列放入 `VERIFIED_RELEASE_TARBALL_SHA256`；迁移演练回执也须绑定这一摘要。

```bash
# 先演练：制品、--backup-dir、配置、unit 绑定、时段门禁、迁移版本与演练回执、磁盘空间、在途发送全部核对，输出计划
/opt/auction-run/auction-rust-<版本>-<提交>/bin/auction-cli --config-dir /etc/auction deploy \
  /opt/auction-run/auction-rust-<版本>-<提交> \
  --owner-secrets /etc/auction/owner/postgres.toml \
  --package-sha256 "$VERIFIED_RELEASE_TARBALL_SHA256" \
  --verification-receipt "$VERIFICATION_RECEIPT" --backup-dir /var/backups/auction --dry-run

# 正式执行（含迁移时必须提供本次制品对应的迁移演练回执）
/opt/auction-run/auction-rust-<版本>-<提交>/bin/auction-cli --config-dir /etc/auction deploy \
  /opt/auction-run/auction-rust-<版本>-<提交> \
  --owner-secrets /etc/auction/owner/postgres.toml \
  --package-sha256 "$VERIFIED_RELEASE_TARBALL_SHA256" \
  --verification-receipt "$VERIFICATION_RECEIPT" \
  --migration-drill-receipt /srv/auction-drill/receipts/<drill>.json
```

`--backup-dir` 必须是已存在、非符号链接、禁止 group/other 写入且归当前账号或 root 所有（以 root 部署时只能归 root）的绝对目录，与停机后写停机备份时的检查同一口径；它在第 1 步之后、任何锁、systemctl 与数据库访问之前只读检查，不创建目录，`--dry-run` 同样执行。`--actor <NAME>` 可选，写入回执的操作者，缺省规则与 `service start/restart` 相同；`--backup-id` 只属于 `service start/restart`，`deploy`/`rollback` 传入即参数错误（退出码 2）。

执行顺序：

1. **制品静态校验**（离线）：`RELEASE-MANIFEST.v1`（schema、包名、来源提交/指纹、`files=` 白名单与权限）、`SHA256SUMS`（除自身外的全部成员摘要）、`docs/DEPENDENCIES.md`（来源提交与 `Source worktree: clean`）、`docs/WEB-{PUBLIC,ADMIN}-SHA256` 与 `docs/WEB-*-MANIFEST.v1`（`payload_sha256` 必须等于摘要清单文件的 SHA-256，双端不得相同；`< 0.1.9` 的旧格式包（Dioxus 页面）无 `docs/WEB-STACK.v1`、`profile` 必须为 `wasm-release` 且不得携带 `web-assets/`；`>= 0.1.9` 的包必须带 `docs/WEB-STACK.v1`，要求 `public_stack` 与 `admin_stack` 均为 `solid`、`WEB-*-MANIFEST.v1` 的 `profile` 为 `solid-release`，并核对 `web-assets/{public,admin}/` 的路径集合、0644 权限与逐文件摘要），以及四个程序的 0755/非空/摘要。符号链接、特殊文件、白名单外的文件、`-dirty`/`-single`/`-candidate` 包名一律拒绝；来源 tag 与 GitHub attestation 由部署前的 `ci/release/verify-deployment-package.sh` 校验，CLI 不替代该步骤。
   **来源验证回执核对**紧随其后（新格式包必备，见上）。
2. **严格预检与安装目录信任**：与 `service restart` 相同（配置、unit 装载与 `AUCTION_CONFIG_FILE` 绑定、Admin runtime 属主、`[database_roles] owner` 声明）；合并部署 `owner.lock` 存在时拒绝。安装目录缺省由三个运行进程的 `/proc/<pid>/exe` 推导，三者必须同目录；都已停止时必须显式传 `--install-dir`。随后只读核对[安装目录信任](#安装目录信任)，不满足即拒绝。
3. **停机时段门禁**：与 `service stop/restart` 同一只读证据与 `--force --reason` 语义，`action=deploy`。
4. **版本与迁移演练回执**：读取数据库版本。制品期望版本低于数据库时拒绝（回退请用 `rollback`）；高于数据库时必须提供 `--migration-drill-receipt`，并按[ops/deploy/MIGRATION-DRILL.md#回执结论与后续门禁](../../ops/deploy/MIGRATION-DRILL.md#回执结论与后续门禁)的准入条件逐项核对（含本次 `--protection-window-minutes` 不低于回执记录的窗口下限），任一不符即拒绝。
5. **磁盘空间门禁**（`deploy` 的余量策略；`rollback` 见[回退](#回退)）：估算停机后才写入的四类数据——停机备份按 `pg_database_size`（custom 格式经压缩且不含索引数据，是偏保守的上界）、校验快照按同一大小再计一份（第 7 步新旧 CLI 先后校验时各复制一份 archive，不同时存在）、保留旧程序按安装目录当前四个程序的字节合计、安装临时文件按最大的单个新或旧程序（安装中途失败时自动换回的临时副本是旧程序）加各程序新旧大小的正增量合计——前两类落在 `--backup-dir`，后两类分别落在 `--state-dir` 与安装目录所在的文件系统；同一文件系统（设备号相同）的需求相加后，扣除需求的非特权可用空间仍须同时满足 Worker 配置 `[backup]` 的 `min_free_bytes` 与 `min_free_percent`（与定时备份共用，见[ops/config/README.md#定时备份策略](../../ops/config/README.md#定时备份策略)），任一文件系统不足即在停机前拒绝，错误列出所需与可用字节。估算依据与各文件系统的 `required_bytes/available_bytes/total_bytes/passed` 写入输出的 `gates.disk_space`。门禁是检查时刻的快照，不预留空间。按设备号判定同一文件系统：btrfs 子卷（以及 ZFS 数据集等共享存储池的布局）各有设备号，会被当作独立文件系统而低估合计需求；此类主机应把三个目录放在同一子卷，或相应调大 `[backup]` 余量。
6. **在途发送门禁**：只读查询 `deliveries` 与 `lot_watch_pm_deliveries` 中状态为 `sending` 且租约未过期的记录，最多等待 `--send-gate-timeout-seconds`（默认 30，0 表示只查一次）；超时拒绝并列出内部标识。不能用停机打断已越过 sending 围栏的外部写入。
7. **停机与恢复点**：按 Public → Admin → Worker 停止并逐个确认；然后用 Worker 配置创建停机备份（`<backup-dir>/auction-deploy-<UTC>.dump` 与配对 manifest），并分别用**安装目录中的旧 CLI**和**制品中的新 CLI**执行离线 `backup verify`，任一失败即停止流程。两个校验子进程的 `TMPDIR` 固定为 `--backup-dir`，archive 快照写在第 5 步已核对空间的文件系统上，不占用系统临时目录。
8. **保留旧程序**：把当前四个程序连同 SHA-256/字节数写入 `<state-dir>/rollback/<deploy_receipt_id>/`（记录格式 `auction-deploy-rollback.v2`），分开记录停机前观测到的数据库版本、本次制品的内嵌 schema，以及按保留副本的摘要从回执绑定的旧角色身份与旧 CLI 身份（找不到摘要一致的成功回执时为 `null`，不从数据库版本或新包推测）；记录只追加，不覆盖。
9. **安装与迁移**：按 Worker → Admin → Public → CLI 逐个以同目录临时文件 + `rename` 替换 `--install-dir` 中的程序（每个程序的替换是原子的，四个程序整体不是）。临时文件经同一个以 `O_NOFOLLOW` 固定的目录描述符创建，属主 root:root、权限 0755（非 root 运行时为当前账号），替换前后都复核属主、权限与摘要。任一程序替换失败时，立即把本次已替换的程序从第 8 步的回滚记录换回，再按记录复核全部四个程序的摘要；换回发生在迁移之前，不启动服务，换回本身失败时不重试。全部替换成功后执行与 `service start` 相同的迁移与 Worker → Admin → Public 顺序启动/readiness。
10. **运行时核对**：三角色 `/proc/<pid>/exe` 的 SHA-256 必须等于制品对应程序，这也是内嵌 Web payload 已生效的证明。
11. **回执**：停机后每次调用最多追加一条回执，成功为 `action=deploy`、`outcome=succeeded`。第 8 步成功之后的失败（安装、启动、运行核对或成功回执写入）以回滚记录同一标识发布 `failed` 回执，带 `deploy` 段与 `rollback_record_id`；停机后、第 8 步完成前的失败追加一条不带 `deploy` 段的 `failed` 回执。保留后失败回执写入失败时，错误保留原始原因并核对同一标识的现有回执；状态仍无法确认时先人工检查该 `receipt_id`，不要重试或回退。除第 9 步安装中途失败时换回本次已替换的程序外，命令不自动回滚、不重启；含迁移的版本回退必须经过下节（回退）的区间判定。

`--dry-run` 只执行第 1–6 步（含只读数据库门禁与磁盘空间估算），输出 `outcome=planned`、`planned_steps` 与 `gates.disk_space`，不创建备份、不停机、不安装、不写回执、不调用 `systemctl start/stop`。

停机后失败时，错误文本说明当时的系统状态，处置按失败所在步骤区分：

- **停机完成后、第 9 步之前失败**（停机备份、双 CLI 校验、保留旧程序）：三角色已停止，安装目录仍是旧程序，迁移尚未执行。恢复旧版用安装目录中的 CLI 执行 `<install-dir>/auction-cli service start`（沿用本次的 `--config-dir`、`--owner-secrets`、`--state-dir` 与 unit 参数；漏传 `--state-dir` 会让部署锁与回执落到默认目录）；**不要用制品 CLI**，它会先把 schema 迁到新版本，而安装目录仍是旧程序。
- **第 9 步安装中途失败**：三角色已停止，迁移尚未执行，命令已尝试把本次替换的程序从回滚记录换回；失败回执的 `artifacts` 对可读取文件记录安装目录中的实际摘要与字节数，不可读取的目标只记录绝对路径，`sha256` 和 `bytes` 为 `null`，不能据此认定程序身份；`deploy` 段仍是尝试安装的制品，不能作为已安装程序的身份（见[部署回执扩展](#部署回执扩展)）。
  - 错误含“已复核为部署前的旧程序”：四个程序已复核为部署前的旧程序，处置与上一条相同，用安装目录中的 CLI 执行 `service start`，不要用制品 CLI。安装目录核对会通过（失败回执记录的就是这些旧程序），但本次回滚记录保留的也正是它们，`rollback` 会因目标与当前程序相同而在停机前拒绝。
  - 错误含“自动换回未完成”：换回本身失败，错误点名失败的程序并列出各程序的当前摘要，安装目录可能新旧混合。旧程序完整保留在 `<state-dir>/rollback/<deploy_receipt_id>/bin/`，摘要见同一记录目录下的 `record.json`；按[ops/deploy/RECOVERY.md#安装中途失败的手工换回](../../ops/deploy/RECOVERY.md#安装中途失败的手工换回)逐个换回并核对摘要后，用安装目录中的 CLI 启动，同样不要用制品 CLI 启动。安装目录恢复为一致的旧程序之前不要重跑 `deploy`：新的回滚记录会把混合程序当作旧版本保留。
- **启动或运行核对失败**：新程序已安装、迁移可能已提交；按错误文本给出的 `rollback --receipt-id`（已开启一口价挂单时它会在停机前拒绝，见[回退](#回退)）或[ops/README.md#升级](../../ops/README.md#升级)处理。失败发生在迁移完成之前（启动阶段的端口检查或迁移失败）时，安装目录的新 CLI 比数据库新，`rollback` 会在停机前拒绝：修复原因后用安装目录的 CLI 执行 `service start --owner-secrets …` 完成升级，或按[ops/deploy/RECOVERY.md#安装中途失败的手工换回](../../ops/deploy/RECOVERY.md#安装中途失败的手工换回)用本次回滚记录把四个程序整体换回。

### 安装目录信任

root 与 postgres 都会执行安装目录中的 `auction-cli`（`auction-stack` 编排与 `archive_command`），能改写它的账号就能借 root 或 postgres 执行任意代码。`deploy` 与 `rollback` 在停机前（含 `--dry-run`）只读核对：

- 安装目录本身：非符号链接目录，归运行 CLI 的账号所有（以 root 运行即 root），禁止 group/other 写入；
- 它的每一级祖先：非符号链接目录，归 root 或当前账号所有，禁止 group/other 写入（root 拥有的 sticky 目录除外）；
- 其中四个程序：非符号链接普通文件，归 root 所有（非 root 运行时也可归当前账号），禁止 group/other 写入；
- 三角色 unit 的运行账号（`User=`，空为 root，`DynamicUser=yes` 时 UID 不固定）：必须能穿越安装目录与它的每一级祖先，并能执行各自的角色程序。属主 UID 使用属主执行位；其他 UID 必须同时满足 group 与 other 执行位，门禁不解析组成员关系，避免误放行。安装目录祖先通过逐级 `openat(O_DIRECTORY | O_NOFOLLOW)` 固定描述符后核验；路径组件不能在检查后把打开的目录重定向到另一棵树。访问 ACL 与目录默认 ACL 一律失败关闭；程序文件的挂载 `noexec` 也拒绝，因此 ACL 或 `noexec` 布局不能在替换后才令服务无法启动。标准 `root:root 0755` 通过。
- 执行本命令的账号（部署执行账号）：同样按其有效 UID 以保守的 owner/group/other 执行位规则核对安装目录中的 `auction-cli`，并拒绝 ACL 与 `noexec` 布局。三角色停止之后才会用它：`deploy` 校验停机备份，停机后失败的恢复指引也用它执行 `service start`；只缺执行位的 0644 在这里拒绝。

任一不满足即拒绝并点名路径（运行账号不满足时还点名角色与 UID，部署执行账号不满足时点名 UID）；POSIX ACL、NFSv4 ACL、RichACL 或 `noexec` 文件系统都失败关闭。探测 ACL 属性时，只有文件系统类型明确为 ext2/3/4、XFS、Btrfs、tmpfs、overlayfs、ramfs 或 F2FS，且对应 xattr 返回 `EOPNOTSUPP`，才视为该 ACL 命名空间不适用；未知类型与网络文件系统（包括 NFS）无法证明服务端 ACL 不存在时拒绝。命令**不会**自动 `chown`/`chmod` 修补：旧版 `deploy` 曾把程序改归服务账号，这样的程序无法证明没被改写，须按[ops/deploy/RECOVERY.md#重建安装目录信任](../../ops/deploy/RECOVERY.md#重建安装目录信任)用已验证的 Release 重装为 root:root 0755 后重试；属主与写权限可信、只缺执行位时补回标准 0755 即可。安装与换回写出的程序一律 root:root 0755，每个程序替换前后都在同一个固定的目录描述符上复核属主、权限与摘要。非 root 运行只用于不跨账号的隔离环境：可信属主放宽为当前账号，新程序归当前账号 0755，不对服务账号做任何属主变更。

### 回滚记录与停机备份的容量

每次 `deploy` 在 `<state-dir>/rollback/<id>/` 保留一份四个程序的副本、每次 `rollback` 保留三个角色程序的副本（约等于安装目录对应程序之和，发布包为百 MB 量级），每次 `deploy` 还在 `--backup-dir` 留下一对 `auction-deploy-<UTC>.dump` 与 manifest（大小随数据库增长）。CLI 不自动删除两者，也没有清理命令；`deploy` 的磁盘空间门禁只保证本次写入有空间，长期占用须按部署频率与库大小规划，并纳入主机磁盘监控。

需要人工腾出空间时，只删除确定不再需要的旧记录与旧备份，并在删除前确认：

1. 用 `service receipt list` 找到最新一条 `outcome=succeeded` 的 `deploy`/`rollback` 回执，它的 `deploy.rollback_record_id` 指向当前版本的回退目标，必须保留；另外按 `record.json` 的 `created_at` 保留最近 N 条（N 按运维的回退窗口决定）。
2. 回滚记录整目录删除，不要只删 `bin/` 或 `record.json`：只删 `bin/` 的记录被选为回退目标时失败关闭；只删 `record.json` 的目录会被省略 `--receipt-id` 的 `rollback` 当作保留中途失败的残留跳过，有效记录因此被跳过后，默认选择会落到更旧的记录上，只有安装目录核对（安装目录必须是该记录对应的部署版本）兜底。保留中途失败留下的无 `record.json` 残留目录（`rollback` 会在 stderr 点名）同样整目录删除。
3. 停机备份只删除已有更新的已校验恢复点覆盖的旧 dump，archive 与 manifest 成对删除；删除前确认它不是含 `breaking` 迁移版本的升级前备份（那类回退只能恢复该备份），见[ops/deploy/RECOVERY.md#程序回退](../../ops/deploy/RECOVERY.md#程序回退)。

### 回退

```bash
# 必须用安装目录中的 CLI 执行：rollback 保留它，回退后由它继续管理数据库
/opt/auction/bin/auction-cli --config-dir /etc/auction rollback --receipt-id <deploy_receipt_id> --dry-run
/opt/auction/bin/auction-cli --config-dir /etc/auction rollback --receipt-id <deploy_receipt_id>
```

`rollback` 同样在停机窗口内屏蔽 SIGHUP/SIGINT/SIGTERM，口径与局限见[制品部署与回退](#制品部署与回退)，也建议在 tmux 或 `systemd-run` 下执行。

`rollback` 只把 Worker、Admin、Public 三个运行角色换回 `deploy` 保留的旧程序，**安装目录中的 `auction-cli` 保持不变**，也**不执行迁移**：回退后由当前 CLI 继续执行备份、预检、`service start/restart` 与再次前进，旧 CLI 无法管理已超前的数据库。

- **已开启一口价挂单时一律拒绝**。取得部署锁、读出回滚记录之后，先逐个加载 Public、Admin、Worker 的角色配置：任一份的有效配置 `[consignment] enabled = true`，或任一份读不出（无法确认，失败关闭），就在配置预检、任何 `systemctl` 调用与停机之前拒绝，不停止服务、不替换文件、不写回执；`--dry-run` 同样拒绝，`--receipt-id` 指向 deploy 记录与指向反向记录（重新前进）都不放行。原因：页面栈回执 `RECEIPT.v1` 只登记一个 build 与一套程序摘要，而 `rollback` 保留当前 `auction-cli`、把三个角色换成回滚记录中的程序，两者无法同时与回执相符，换上的角色会拒绝启动；这道门不读回执，也不放宽 CLI 或角色各自的回执核对。唯一例外是本地调试预览构建（同时带 `consignment-dev-preview` 与调试断言，该构型不核对回执），发布制品不可能满足。错误文本给出三条出路：修复后继续向前（`service start`，或用发布包重新 `deploy`）；先停用寄售再重跑（当前在售挂单立即失效；重跑前须用 `web switch` 把页面入口指针切回回滚目标版本，否则换上的角色继续提供当前版本的页面）；恢复停机备份。步骤见[ops/deploy/RECOVERY.md#寄售开启时的回退](../../ops/deploy/RECOVERY.md#寄售开启时的回退)。`deploy` 与 `rollback` 给出回退指引的失败文本都带一句同样的提示。
- 必须由安装目录中的 `auction-cli` 执行（运行程序摘要必须等于 `<install-dir>/auction-cli`），它的内嵌 schema 必须等于数据库版本：较高（部署在迁移完成前失败）时回退后的任何 `service start/restart`（含开机的 auction-stack）都会先执行回退要避开的迁移，较低时它无法管理数据库，两种情况都在停机前拒绝，前者按错误提示修复后完成升级或按[ops/deploy/RECOVERY.md#安装中途失败的手工换回](../../ops/deploy/RECOVERY.md#安装中途失败的手工换回)整体换回。
- 先取得部署锁并固定状态目录，再经它读取回滚记录、部署回执与保留程序（见[部署状态目录](#部署状态目录)）。回滚记录必须存在且保留程序摘要仍与记录一致；安装目录中的三个角色程序必须仍是该记录对应部署回执里的版本，否则拒绝（先核对安装目录与 unit `ExecStart`）。回滚记录保留的三个角色程序就是安装目录当前的程序时同样拒绝：回退不会改变任何程序，常见于安装中途失败并已换回后省略 `--receipt-id` 选中了带失败回执的记录，恢复运行用 `service start`，重试原来的回退须显式指定原记录。安装目录同样先过[安装目录信任](#安装目录信任)。
- 省略 `--receipt-id` 时，先只读取每条记录的 `record.json` 并按 `created_at` 选出最新一条，再只散列它的保留程序；较旧记录缺少保留程序不影响默认选择。`record.json` 是保留旧程序的最后一步，缺少它的目录是保留中途失败的残留、从未成为回退目标，跳过并在 stderr 点名；`record.json` 存在但读不出、损坏或无效时点名该目录失败关闭（不静默跳过），创建时间并列时同样拒绝，此时用 `--receipt-id` 指定目标。
- 时段门禁与在途发送门禁与 `deploy` 相同，通过后按 Public → Admin → Worker 停止；换回角色程序后、启动服务前核对 `auction-cli` 摘要与停机前相同（不一致则不启动，写失败回执），启动后核对三个角色程序的摘要。磁盘空间门禁没有停机备份需求，只估算反向回滚记录（安装目录当前三个角色程序）与安装临时文件（口径同第 5 步，只计三个角色），余量**不使用** `[backup]` 的 `min_free_bytes`/`min_free_percent`：扣除实际写入/替换字节后每个文件系统至少还留 64 MiB 即可（应急回退不被定时备份的 1 GiB/10% 拦住），不足即在停机前拒绝，估算与 `policy=rollback_fixed_margin` 写入输出的 `gates.disk_space`。
- 回退目标角色的内嵌 schema（`E`）取自回滚记录；记录不知道时（v1 记录，或部署时找不到摘要一致的成功回执）按创建记录时观测到的数据库版本假设，`gates.versions.target_role_schema_source` 标明 `recorded` 或 `assumed_observed_database_version`。来源为 `assumed_observed_database_version` 时只允许 `D = E`，数据库版本不同即在停机前拒绝并提示恢复升级前备份：假设可能与旧程序的真实 schema 不同，而 readiness 是最后一道门、不证明没有副作用——CLI 先启动 Worker 再等待就绪，Worker 标记 serving 后立即开始投递轮次、PM 任务也独立启动，旧 Worker 在就绪判定失败、被 CLI 停止之前可能已领取或处理任务。`E` 已记录且数据库版本 `D` 高于 `E` 时，按[ops/deploy/RECOVERY.md#程序回退](../../ops/deploy/RECOVERY.md#程序回退)的区间规则核对 `(E, D]`，不满足即拒绝并提示恢复升级前备份；区间成立时还要求三个角色的有效配置 `[readiness] migration_compatibility_mode` 都显式为 `compatible`、且目标程序不早于迁移 075（才有兼容判定），否则在停机前拒绝并点名不满足的角色——默认 `shadow` 下旧程序面对超前数据库必然无法就绪。这些门禁成立时同样存在上述残余风险：跨迁移回退依赖兼容登记与 compatible 判定的正确性，旧 Worker 在就绪前已开始工作。rollback 不修改配置；`D = E` 时不要求任何模式。判定写入输出的 `gates.readiness`。
- 安装前会把当前三个角色程序保留为**新的**回滚记录（不含 CLI），因此回退本身可以再前进；新记录的身份与 `deploy` 保留旧程序同一口径，按保留副本的摘要从成功回执重新绑定，部署回执失败时不取它的 `deploy` 段，无法证明时为 `null`。回退成功后追加 `action=rollback` 回执，`deploy` 段的角色身份取自目标回滚记录（未知项为 `null`），CLI 身份是被保留的实际程序，`database_version` 是当前数据库版本，不继承被回退版本的制品证据。回执口径与 `deploy` 相同：停机后每次调用最多一条（写不进去时错误注明），保留当前程序之后的失败以新回滚记录的标识发布。保留当前程序失败时三角色已停止、安装目录仍是回退前的程序、数据库未变；保留的 CLI 已在停机前核对为与数据库同版本，因此可用安装目录中的 CLI 执行 `service start --owner-secrets …`（沿用 `--config-dir`、`--state-dir` 与 unit 参数，迁移为空操作）恢复原状，或修复原因后用 `rollback --receipt-id <原记录 ID> --install-dir <install-dir>` 重试。本次未写完的反向回滚记录目录（错误中点名）没有对应的部署回执，不能作为回退目标：缺少 `record.json` 时省略 `--receipt-id` 的 `rollback` 会跳过它；`record.json` 已写出时会选中它并因读不到部署回执而拒绝。重试时显式指定 `--receipt-id`，并在人工核对后按[回滚记录与停机备份的容量](#回滚记录与停机备份的容量)整目录删除它。
- 安装旧角色程序与 `deploy` 第 9 步相同，逐个以同目录临时文件 + `rename` 替换三个角色（整体不是原子的）。任一程序替换失败时，立即把本次已替换的程序从刚保留的反向回滚记录逆序换回，再按反向记录复核三个角色的摘要；回退不执行迁移，换回发生在启动服务之前，换回本身失败时不重试。失败回执以反向记录的标识发布，`artifacts` 对可读程序记录安装目录中的实际摘要与字节数；不可读取的角色只记录绝对路径，摘要与字节数为 `null`。
  - 错误含“已复核为回退前的程序”：安装目录仍是回退前的程序、数据库未变，按上一条处置（错误同样给出对应的命令）。反向记录已带失败回执，它的 `artifacts` 就是当前程序（安装目录核对会通过），保留的也正是当前程序：省略 `--receipt-id` 的 `rollback` 会选中它并因目标与当前程序相同而在停机前拒绝，重试时显式指定原记录 ID。
  - 错误含“自动换回未完成”：换回本身失败，错误点名失败的程序并列出各角色程序的当前摘要，安装目录可能新旧混合。回退前的角色程序完整保留在 `<state-dir>/rollback/<反向记录 ID>/bin/`，摘要见同一记录目录下的 `record.json`；按[ops/deploy/RECOVERY.md#安装中途失败的手工换回](../../ops/deploy/RECOVERY.md#安装中途失败的手工换回)换回并核对摘要后再处置，换回前不要启动服务。
- `--actor` 与 `deploy` 相同；不接受 `--backup-id`，回退回执的 `backup_id` 为 `null`。
- `--dry-run` 只做记录、寄售开关、安装目录、保留 CLI、兼容区间与就绪模式、时段、磁盘空间与在途发送核对，输出 `planned_steps`、`gates.versions`、`gates.readiness` 与 `gates.disk_space`。

### 部署回执扩展

`action` 增加 `deploy` / `rollback`。停机前失败不写回执；停机后每次调用最多追加一条回执：保留旧程序之后的失败回执与回滚记录同一标识、带 `deploy` 段，`rollback --receipt-id` 能读回它；停机后、保留之前的失败回执随机标识、没有 `deploy` 段。回执本身写不进去时（含同一标识已经发布），错误以“部署回执也未写入”作为上下文标注并保留原错误链，不会改用其他标识补写第二条。`backup_id` 在 `deploy` 回执中是本次停机备份的 archive 文件名（停机备份经新旧 CLI 校验通过前失败为 `null`），在 `rollback` 回执中为 `null`。

成功或 `already_running` 的这两个动作必须有 `deploy` 段。v2 把三个运行角色的身份、安装目录中 CLI 的身份与观测到的数据库版本分开记录（rollback 只换角色、保留 CLI，两者可以来自不同版本）：

| 字段 | 内容 |
| --- | --- |
| `install_directory` | 程序安装目录的绝对路径 |
| `roles` | 本次操作要安装的三个运行角色程序的身份：`artifact_directory`、`package`、`source_commit`、`source_fingerprint`、`public_payload_sha256`、`admin_payload_sha256` 与内嵌 schema `schema_version`。`deploy` 全部来自本次制品；`rollback` 取自目标回滚记录，未知项为 `null` |
| `cli` | 安装目录中 `auction-cli` 的身份：`sha256`（实际文件）、`package`、`source_commit`、`schema_version`。`rollback` 保留当前 CLI，来源只在成功部署回执的 CLI 摘要相同时沿用，否则为 `null` |
| `database_version` | 本次操作开始前观测到的数据库迁移版本（`deploy` 为迁移之前） |
| `migration_drill_id` | 本次核对过的演练回执编号；无迁移或回退时为 `null` |
| `backup_archive` / `backup_manifest` | 停机恢复点的绝对路径；回退与部分失败回执为 `null` |
| `rollback_record_id` | 本次保留的旧程序记录；回退回执为“再次前进”的记录 |
| `source_verification` | 仅成功类 `deploy` 回执在核对过来源验证回执时出现：`receipt_sha256`（`--verification-receipt` 文件原始字节的 SHA-256，与核对时解析的是同一份字节）、`archive_sha256`（即 `--package-sha256`）、`tag`、`verified_at`（后两者取自验证回执）。不含回执全文与本机路径；旧格式包未提供回执、`rollback`、失败回执与全部历史回执没有这个键（JSON 中整键省略，字节与此前相同） |

`source_verification` 的兼容代价：v0.1.6–v0.1.8 的 CLI 对回执使用 `deny_unknown_fields`，读不了带该键的回执（0.1.9 起成功 `deploy` 的回执）；受影响的只有手工把旧 CLI 装回安装目录之后的 `service receipt list/show` 与 `rollback`（`list` 遇到任一无法解析的回执即整体失败）。失败回执是 `rollback --receipt-id` 的输入，且安装中途失败的自动换回会把旧 CLI 装回，所以失败回执一律不带该字段。失败的 `deploy` 只输出错误、不输出部署报告，需要追溯时以操作员保存的验证回执文件、当次传入的 `--package-sha256` 与此前 `deploy --dry-run` 的 stdout 为准：`--dry-run` 与成功的 `deploy` 都在 stdout 输出 `source_verification`，演练不写回执、不落盘。

`deploy` 段描述本次操作要安装的目标，回执的 `artifacts` 记录实际运行或安装程序的观测：成功回执经运行摘要核对；失败回执按安装目录实际可读文件记录摘要与字节数，无法读取时只记录路径、摘要与字节数为 `null`，不能据此认定身份。失败回执的 `deploy` 段仍是尝试安装的目标，不能证明任何组件的身份。

v1 回执的 `deploy` 段是平铺字段（`artifact_directory`、`package`、`source_commit`、`source_fingerprint`、`cli_sha256`、`install_directory`、两个 payload 摘要与同名证据字段），原样兼容读取；其中 v1 `rollback` 回执的平铺段混有被回退版本的制品证据，不被当作已安装程序的身份。`deploy` 保留旧程序、`rollback` 保留反向记录时，都按保留副本的程序摘要在全部“成功且含部署身份”的回执中（先过滤再取最新，大量 `service start/restart` 回执不会把它挤出窗口）查找身份，失败回执从不作为来源，跳过这类 v1 回执继续向前，找不到时为 `null`。`service start/restart` 回执不得出现 `deploy` 字段。

### 页面静态挂载

`auction-cli web` 维护 `[web].mount_root` 下的页面静态挂载，不读配置、不连接数据库、不停服务；写命令（`materialize-legacy`、`install`、`switch`）对挂载根目录取非阻塞独占锁，另一个写命令进行中时直接拒绝；字段与服务启动时的核对见[ops/config/README.md#寄售服务](../../ops/config/README.md#寄售服务)。磁盘布局：每个 surface 的 build 是只读目录 `<web_root>/<surface>/<build_id>/`（`files/` 与 `MANIFEST.v1`；文件 0444、目录 0555，先写同级暂存目录并 `fsync`，再整体 `rename` 到位），每个 surface 一个入口指针 `ENTRY.v1`，页面栈回执为 `<web_root>/RECEIPT.v1`（`auction-web-stack-receipt/1`）。

- `verify`：核对新版正式包、外层 tarball 摘要与验证回执的绑定；`status` 只读输出各 surface 的入口指针与各 build 的逐文件核对结果。
- `install`：核对通过后把正式包的页面导出树装成只读 build，首次安装时建立入口指针；回执按 `--install-dir` 登记各程序的服务路径与摘要，并写入 `installed_at`。
- `materialize-legacy`：从旧正式二进制的回环源站按旧包清单逐文件取回旧 Dioxus 壳，全部核对通过才安装，不改指针。
- `switch --surface public|admin|all --to old|new --build-id <id>`：两边 build 逐文件复核后原子替换入口指针并重写回执；Solid 跨版本升级（`B1 -> B2`）须使用 `--surface all` 校验双端目标 `independent_build_id` 一致后再同切双端指针与 `RECEIPT.v1`；回切旧壳只改默认入口，独立入口始终是 Solid。服务只在启动时读取挂载与回执，切换后须重启 Public 与 Admin；升级前用新版本发布包安装或切换时不要重启旧角色，紧接着执行 `deploy`，见[ops/README.md#升级](../../ops/README.md#升级)。
- `drill-verify`：按 `RECEIPT.v1` 核对冷回切演练回执，浏览器步骤与签收见[页面栈冷回切演练](../../ops/deploy/WEB-SWITCH-DRILL.md)。

## 停机门禁

`db migrate`、`db grants`、`db create`、`db rebuild` 与 `backup restore` 在写数据库前取得停机证明：

1. 若 `<config-dir>` 的同级运行目录 `.<目录名>.server/owner.lock` 存在（合并部署），以非阻塞方式取得其独占锁；`auction-server` 或其子进程仍在运行时失败。合并部署必须用与 `auction-server` 相同的服务账号执行，锁文件须为该账号所有的单链接 owner-only 文件。
2. 否则先取得部署控制锁（`--state-dir` 与祖先的核对见[部署状态目录](#部署状态目录)，不存在时只以 0700 创建最后一级），再查询三个 systemd unit，全部为 `inactive`、`failed` 或 `not-found` 才继续；目录首次创建期间也与 `service` 命令互斥，目录、祖先或锁不可信时拒绝维护。
3. `--no-systemd` 显式声明本机不用 systemd 管理三角色（容器或开发环境），跳过第 2 步；合并部署锁检查仍然生效。

这些参数与 `service` 相同（`--systemctl`、`--state-dir`、`--*-unit`）。门禁只能证明进程已停止，不能阻止外部客户端连接数据库；恢复与重建另有“零其他会话”检查。

## 数据库

### 状态与迁移

```bash
auction-cli db status
auction-cli db migrate --owner-secrets /etc/auction/owner/postgres.toml
```

`db status` 只读输出目标库身份、服务器版本、是否只读/recovery、其他会话数、库大小、schema 身份与迁移历史；schema 不是当前二进制的期望版本时以 3 退出。

`db migrate` 在门禁后以**迁移 owner**（`--owner-secrets`）执行二进制内嵌的全部追加式迁移（SQLx 迁移锁内），输出迁移前后版本。空库会建立完整 schema；存在未知用户对象的非空库被拒绝；历史 checksum 不匹配、失败记录或缺失版本同样失败。迁移只向前，不提供回滚。服务运行账号（`auction_runtime`）没有 DDL 权限，不能用于本命令；`--owner-secrets` 必须指向 Worker 配置中的同一数据库，账号必须与 `[database_roles] owner` 一致且不同于服务账号，否则命令在连接前失败。

迁移 `000081` 把运行账号的最小权限固化为 `public.apply_auction_runtime_privileges()`（授权定义只此一份），`db grants` 用同一函数在恢复后或授权变更时重放。

### 重放运行账号权限

```bash
auction-cli db grants --owner-secrets /etc/auction/owner/postgres.toml
```

以迁移 owner 重放 `public.apply_auction_runtime_privileges()`，按[docs/contracts/database.md#数据库账号与权限](../../docs/contracts/database.md#数据库账号与权限)的矩阵重建运行账号权限、函数级执行权（迁移 `000163` 起）并恢复默认权限。备份恢复使用 `--no-owner --no-privileges`，ACL 与默认权限都不在 dump 中，因此 `backup restore` 会在核对 schema 后自动调用该函数；手工换库、手工授权变更或需要重新收口权限时使用本命令。数据库尚未执行迁移 081 时命令明确失败并提示先 `db migrate`。

### 建库

```bash
auction-cli db create --database auction \
  --maintenance-secrets /etc/auction/maintenance/postgres.toml \
  --owner-secrets /etc/auction/owner/postgres.toml
```

首次部署时用独立维护凭据创建应用数据库：`--database` 须与 Worker 配置的库名一致，库 owner 是 `--owner-secrets` 中的迁移 owner（不是服务账号）。维护凭据文件（模板见 `ops/config/examples/secrets/postgres-rebuild.toml`）使用 `[database]` 五字段，也兼容与之互斥的 `database_url`；维护库名固定为 `postgres`，主机与端口须与应用库相同。目标提取复用实际 SQLx 连接选项：`hostaddr` 按查询顺序覆盖 TCP host，已指定的 Unix socket 优先于后续 TCP host；socket 路径区分大小写，IP 地址按规范化地址比较。文件必须是规范化绝对路径、非符号链接、单硬链接、归当前账号所有且仅 owner 可读，父目录禁止 group/other 写入。

命令取得集群级 advisory lock，要求连接可写主节点；目标不存在时校验维护角色具备 `CREATEDB`（或 superuser）、owner 角色存在且可被指派为 owner，然后 `CREATE DATABASE` 并用 owner 账号回连验证。目标已存在时只校验 owner 与 owner 连接，返回 `already_exists`。本命令不迁移、不修改已有库，随后需执行 `db migrate --owner-secrets`。

### 恢复预检与保留盘点

```bash
auction-cli db preflight --database auction --output /var/backups/auction/preflight-2026-10-30.json
auction-cli db inventory --database auction --output /var/backups/auction/inventory-2026-10-30.json
auction-cli db retention-dry-run --database auction --output /var/backups/auction/retention-dry-run-2026-11-05.json
```

两者都在只读、可重复读事务中执行，`--database` 必须与连接实际的 `current_database()` 一致，完整证据写入 `--output`，stdout 只给摘要。

- `preflight`：报告是否可写主节点、其他会话数、用户对象数、schema 身份与迁移历史；`restore_preflight_passed=true` 只表示“空库、无其他连接、可写主节点”，不代表任何备份可用。
- `inventory`：读取迁移/schema 身份、public 关系规模与外键、realtime 水位，并对照编译期内嵌的[ops/deploy/retention-policy.v2.json](../../ops/deploy/retention-policy.v2.json)输出各数据族统计与政策 SHA-256。`eligibility_assessed`/`eligibility_authorized` 恒为 false，结果不授权任何归档或删除。政策的 `database_schema_version` 必须等于当前最高迁移版本，新增迁移时须同步审阅该政策。
- `retention-dry-run`：按政策 v2 的期限只读统计运行态数据族的候选行（进程心跳、realtime 事件/已解决失败、会话）与加密邮件诊断文件的候选/保全数量，回执含 `run_id`、政策身份、阈值边界、`blocked_rows` 与被排除的有效/永久会话数。全程 `REPEATABLE READ` 只读、30 秒语句上限，只执行 SELECT；迁移历史不是当前完整前缀时拒绝运行。`mutation_executed`/`deletion_authorized` 恒为 false，候选数不授权删除。目录不存在时文件族按空快照记录 `directory_present=false`；读取权限或格式异常失败关闭。
- `retention-purge`：唯一执行保留删除的入口。它读取上面写出的 owner-only 回执，要求回执不超过 15 分钟、数据库名/run id/政策版本与 SHA-256 全部一致，且数据库迁移前缀等于当前最高版本；不满足时在删除任何行或文件前拒绝。省略 `--execute` 时只打印每个数据族的候选计数与 `approval_token`，不改动任何数据。实际执行必须逐族 `--approve <family>=<token>`（令牌绑定数据库、演练 run id、政策摘要、族与表级计数）、逐字 `--confirm 'PURGE <database>'` 并给出 `--receipt`。批准了加密诊断文件族时，文件先于数据库行删除，而数据库执行会再校验一次回执新鲜度；因此删除文件前要求回执距 15 分钟到期还剩至少 60 秒，不足即在删除任何文件前拒绝并提示重新演练。

```bash
auction-cli db retention-purge --database auction \
  --dry-run-receipt /var/backups/auction/retention-dry-run-2026-11-05.json
auction-cli db retention-purge --database auction \
  --dry-run-receipt /var/backups/auction/retention-dry-run-2026-11-05.json \
  --approve service_heartbeat=<token> --approve realtime_events=<token> \
  --execute --confirm 'PURGE auction' \
  --receipt /var/backups/auction/retention-purge-2026-11-05.json --batch-size 500
```

删除只覆盖政策 v2 的代码内闭集表与加密诊断文件；审计、资金、结算、拍卖历史、身份与配置表没有删除路径。有效/永久会话、未解决失败、realtime 写入位置与写入未知（含超过 90 天保全窗）诊断文件永不删除；被失败记录或重放关系引用的事件先由已解决失败的清理解除引用。每批一个独立事务（默认 500 行，1–5000），使用 30 秒语句与 2 秒锁上限；批准计数是硬上限，漂移候选留待重新演练并以 `partial_limit_reached` 报告。批次失败保留已提交批次。回执（`auction-retention-purge-receipt.v1`）记录每表批准/删除行数、`pg_column_size` 行载荷字节、批次数、剩余/阻断候选与文件实际删除数与字节，并追加审计 `auction.retention.purge`（metadata 带主机身份 `entrypoint=cli`、`os_uid` 与可选 `sudo_user`，回执不带；身份采集失败时在连接数据库与任何删除之前拒绝）；执行失败时仍写回执并以 `db` 命令失败码 3 结束。文件已删除而数据库执行在开始前就返回错误（如回执过期、目标不符）时，没有数据库执行报告与审计，命令改写一份同格式的本地失败回执（`outcome=failed`、固定 `failure_code`、`execution=null`、`filesystem` 为实际删除结果）再以失败码 3 结束；须人工核对后重新演练并批准。

### 一致性巡检与资产报告

```bash
auction-cli --config-dir /etc/auction db inspect-consistency \
  --database auction --output /var/backups/auction/consistency-2026-11-05.json
auction-cli --config-dir /etc/auction db asset-reports \
  --database auction --output /var/backups/auction/asset-reports-2026-11-05.json
auction-cli --config-dir /etc/auction db report-solvency \
  --database auction --output /var/backups/auction/solvency-2026-11-05.json
```

三者均使用 Worker 配置连接 `--database` 并写入不可覆盖的私有 `--output`（`asset_actions_authorized=false`）：

- `inspect-consistency`：在有界只读快照检查内部不变量，并将巡检报告以 `actor_type=system`、`source=system` 追加到 `audit_records`（`auction.consistency.inspect`）；巡检未完成或发现内部差异时以退出码 3 结束。审计追加失败或提交结果未知时仍写出 `--output` 本地证据并以非零退出码结束。
- `asset-reports`：纯只读输出最近追加的装备持有（custody）与偿付能力（solvency）报告，不连接 Armory、不改变余额或装备。
- `report-solvency`：仅从数据库投影计算各世界所需 Credits 与缓存余额并向 `audit_records` 追加一份 `auction.solvency.report` 审计报告（`actor_type=worker`、`actor_id=auction-reconciliation`、`source=worker`），不读取 Armory、不改账、不授权资金动作；报告未完成或偿付能力不足/余额未知时仍保存报告并以退出码 3 结束。

### 破坏性重建

```bash
# 只读演练（默认）：持锁预检并输出预检证据
auction-cli db rebuild --database auction \
  --maintenance-secrets /etc/auction/maintenance/postgres.toml \
  --owner-secrets /etc/auction/owner/postgres.toml \
  --mode empty-for-restore --backup-manifest /var/backups/auction/auction-20261030.dump.manifest

# 实际执行
auction-cli db rebuild --database auction \
  --maintenance-secrets /etc/auction/maintenance/postgres.toml \
  --owner-secrets /etc/auction/owner/postgres.toml \
  --mode empty-for-restore --backup-manifest /var/backups/auction/auction-20261030.dump.manifest \
  --execute --confirm 'REBUILD auction' --receipt /var/backups/auction/rebuild-20261030.json
```

- 必须提供已通过校验的 `--backup-manifest`，或用 `--ephemeral` 明确声明目标是可丢弃的一次性库（此时确认短语为 `EPHEMERAL <库名>`）。`--mode empty-for-restore` 强制要求备份，并在 DROP 前复用 `backup restore` 的版本门禁，拒绝高于当前二进制支持版本的备份；通过后只建立空库等待恢复。`--mode fresh-schema`（默认）建库后立即执行全部迁移。
- 维护连接取得与建库相同的 advisory lock，并要求：维护库为 `postgres`、PostgreSQL 主版本 18、可写主节点、目标允许连接且非模板、无自定义 ACL 或库级设置、UTF8 编码、维护角色为 superuser 或“目标 owner + CREATEDB”、目标零活动会话、无预备事务、无活动逻辑复制槽与订阅。
- 执行时在 DROP 前复核恢复点与目标身份，以原 owner、编码、locale provider、tablespace 与连接上限 `DROP DATABASE … WITH (FORCE)` 后 `CREATE DATABASE … TEMPLATE template0`。预检会话的语句超时为 30 秒，进入禁用连接、`DROP`、`CREATE` 这一段前放宽到 10 分钟（锁等待仍为 5 秒），命令本身不另设截止时间。
- 一旦进入 DROP，无论成败都写入 `--receipt`，记录 `database_dropped`/`database_recreated`（`null` 表示远端结果未知）。未知结果不能推断为未执行，禁止盲目重试 DROP；保持全部角色停止并人工核对。

## 备份与恢复

```bash
auction-cli backup create --database auction --output /var/backups/auction/auction-20261030.dump
auction-cli backup verify --manifest /var/backups/auction/auction-20261030.dump.manifest --database auction
auction-cli backup restore --manifest /var/backups/auction/auction-20261030.dump.manifest --database auction \
  --owner-secrets /etc/auction/owner/postgres.toml --dry-run
auction-cli backup restore --manifest /var/backups/auction/auction-20261030.dump.manifest --database auction \
  --owner-secrets /etc/auction/owner/postgres.toml --receipt /var/backups/auction/restore-20261030.json
auction-cli backup scope-extract --manifest /var/backups/auction/auction-20261030.dump.manifest --database auction \
  --identity /offline/age-identity.txt --output-dir /srv/restore/scope-20261030
```

- 依赖部署环境 `PATH` 中的 `pg_dump`/`pg_restore`，主版本不得低于服务器（PostgreSQL 18）。连接参数投影复用实际 SQLx 连接选项的有效 host/socket、port、database 与 user；仅传最终 `PGHOST`，不独立保留 `PGHOSTADDR`，避免预检与外部工具因查询覆盖规则不同而连接不同实例。继承的连接相关 `PG*` 环境全部清除，显式口令只写入 0600 临时 passfile 并在命令结束后删除，从不进入进程参数；TLS 与显式口令仍从敏感配置提取，不承诺与 SQLx 的全部环境默认值或隐式凭据来源一致。连接串只能含 `host`、`hostaddr`、`port`、`dbname`、`user`、`password`、`sslmode`、`sslrootcert`、`sslcert`、`sslkey`、`application_name`（另兼容 SQLx 的 TLS 别名与 `statement-cache-capacity`），`options` 与未知参数被拒绝。
- `create`：`--output` 必须以 `.dump` 结尾，文件名不得含反斜杠、控制字符或首尾空白，archive 与同目录 `<archive>.manifest` 均不得已存在。备份源须有 Auction schema 身份与完整迁移历史；`pg_dump --format=custom --no-owner --no-privileges` 写入临时文件，经 `pg_restore --list` 解析并同步 archive 文件后以硬链接无覆盖发布，随后同步父目录并写入 manifest；备份前后 schema 版本不一致则丢弃 archive。
- `create` 在 `[backup.scope]` 启用时还会收集运行配置、邮件诊断证据与部署回执，打包为 `<archive>.scope.bundle.age` 并写下 `<archive>.scope.json`；这一步失败时 archive/manifest 保留但不带范围 sidecar。
- `verify`：不连接数据库，先把整份 archive 复制成系统临时目录（`TMPDIR`，默认 `/tmp`）中的匿名快照再校验，该目录须有不小于 archive 的可用空间（`restore` 与定时备份的校验相同；`deploy` 见[制品部署与回退](#制品部署与回退)）；校验 manifest 字段闭集、库名摘要、archive SHA-256 与 archive 目录；存在备份范围 sidecar 时同时校验配对名称、密文字节数与 SHA-256，并在 `scope` 字段输出不含路径的投影。
- `scope-extract`：`[backup.scope]` 启用时生成的数据库之外材料（运行配置、加密邮件诊断证据、部署回执）。先用 `--identity` 指定的离线 age 私钥解密 `<archive>.scope.bundle.age` 到输出目录内的私有临时文件，核对 sidecar 的整体摘要、文件数与逐条摘要，确认无误后才把每个文件以 0600 写入全新目录；目标目录必须不存在或为空，拒绝覆盖与符号链接，临时明文在校验后删除；中途失败可能留下已写文件，不要把它们混入生产目录。与 `verify` 一样需要 PATH 中有 `pg_restore`。回执格式 `auction-backup-scope-extract.v1` 只含摘要、来源类型、文件数与目录。
- `restore`：通过停机门禁；备份 schema 版本不得高于当前二进制；目标必须是同名空库（零其他会话、可写主节点、无用户对象、无 schema 身份与迁移历史，可先用 `db rebuild --mode empty-for-restore` 准备）。零连接检查只是时点预检，操作者须从最后一次预检开始阻止普通目标客户端重连，直至 `pg_restore` 完成；完整操作要求见[灾备流程](../../ops/deploy/RECOVERY.md#3-预检与演练)。恢复前再次校验恢复点，以 `pg_restore --single-transaction --exit-on-error --no-owner --no-privileges` 执行，完成后核对 schema 身份与迁移版本等于备份版本，再写入 `auction-postgres-restore.v1` 回执。恢复前的 archive 快照在复制前即解除目录项、只保留匿名 inode，进程被强杀也不遗留明文副本。`pg_restore` 提交后的任一校验失败（重连、预检、schema 身份、授权重放）都会写 `outcome=failed` 的失败回执（含 `stage` 与 `error`）再以错误退出，目标库保持停机状态待人工核对。恢复较旧备份后按提示执行 `db migrate --owner-secrets`。
- 恢复以 `--no-owner --no-privileges` 执行，对象 owner 与 ACL 都不在 dump 中：恢复后对象归迁移 owner，回执的 `ownership_restored=false`。恢复后命令按运行账号授权函数是否存在决定是否重放：函数存在（备份已含最小权限迁移）即重放授权并记录 `runtime_privileges_applied=true`；不存在时不重放、记为 `false`，以旧版本恢复后按提示先 `db migrate`。

完整的灾备流程见[ops/deploy/RECOVERY.md](../../ops/deploy/RECOVERY.md)。
含迁移版本上线前另须完成[ops/deploy/MIGRATION-DRILL.md](../../ops/deploy/MIGRATION-DRILL.md)，保存[ops/deploy/migration-drill-receipt.template.json](../../ops/deploy/migration-drill-receipt.template.json)；`deploy` 在[制品部署与回退](#制品部署与回退)第 4 步自动核对回执，`service start/restart` 不读取回执。

### 定时备份

```bash
auction-cli --config-dir /etc/auction backup scheduled --database auction \
  --output-dir /var/backups/auction/scheduled --state-dir /var/lib/auction/backup
```

三个参数均必填。输出与状态目录必须为不含 `..`、无符号链接的绝对路径，彼此不重叠，归执行账号所有且为 0700；缺失时创建。用固定的执行账号、输出目录与状态目录，避免把一套备份的清理证据拆散。运行账号须能读取 Worker 角色文件及其引用的 common、敏感与可选 runtime 文件，并在 PATH 中提供 PG18 客户端工具；启用异机副本时还须提供主机 `age`，服务器只放收件人公钥。

命令先取得状态目录独占锁，再收口残留运行记录；取锁失败只写 stderr 并退出 3，不创建运行记录或回执。持锁后初始化本次运行记录，调用与手动 create 相同的 Worker loader，再执行 `validate_backup()`；不联合加载 Public/Admin。随后在总预算内取得输出目录锁，检查磁盘 →（启用异机时 age 版本预检）→ create →（启用备份范围时打包并加密范围证据、写下 sidecar）→ 再检查磁盘 → verify（同时校验范围 sidecar）→（本次加密及日/月副本、逐项重试旧项）→ 本地保留清理 → 发布终态回执 → 可选打卡。create 消费同一次加载得到的 Worker 快照。备份只读取数据库，不停服、不迁移、不执行恢复。本地策略和可选 `[backup.offsite]` 见[ops/config/README.md#定时备份策略](../../ops/config/README.md#定时备份策略)。手动 create/verify/restore 的参数与 stdout 保持原契约。

archive 命名为 `scheduled-<UTC秒时间>-<run_id>.dump`。本次新备份通过 verify 及已启用的副本阶段后，保留它和最近 N−1 份符合资格的旧备份：旧备份须在同一输出目录、有匹配库名摘要的 `completed` 回执、命名与运行 ID 一致、曾通过校验，且设备号/inode/大小与回执一致。文件必须是当前账号所有的 owner-only 普通单链接文件。删除前只复核这些证据和文件元数据，不重新读取旧 archive 或执行 verify；先删 manifest，再删 archive。本地校验前失败的运行回执（无 archive 或 verified 为 false）静默忽略，不记副本异常；已通过本地校验但副本资格不足时才记 `replica_not_verified`，副本证据不可读或无效时记 `replica_evidence_invalid`。实际目录项异常或无完成证明时仍记入 `cleanup.skipped` 并保留；列表最多记录 256 项，另有完整计数。手动备份和不完整备份不会自动删除。该次启用了异机副本时还要求 daily 完成证据；旧 v1 回执缺省为未启用，保持原清理资格。旧 failed/interrupted 项重试成功时追加 `offsite/completed/<run_id>.json`（`auction-backup-offsite.v1`），绑定原库名、输出目录和明文 manifest 摘要；清理可以使用这个事实，但不改写原运行终态。`offsite-staging/` 子目录不进入清理枚举或跳过噪音。清理末尾还会删除 archive 已不存在且无人持有的定时备份范围锁 `.<archive>.scope.lock`；删除失败只记 `scope_lock_remove_failed`，手动备份的锁文件随手动备份由操作者删除。

异机副本启用前必须完成[ops/deploy/RECOVERY.md#异机副本前置准备](../../ops/deploy/RECOVERY.md#异机副本前置准备)。`age --version` 预检失败发生在 pg_dump 之前。verify 后先在 `<state-dir>/offsite/pending/<run_id>.json` 保存任务身份，再分别用 `age --encrypt --recipient … --output <私有临时文件> <输入>` 加密 archive 和 manifest，stdin 关闭，stderr 有界捕获且不进入日志或回执，子进程取消时终止。密文位于同文件系统的 `<output-dir>/offsite-staging/<run_id>/<archive>.age`、`<archive>.manifest.age`；0600 临时文件 fsync 后无覆盖封存。同一任务永远复用原密文；封存后、checkpoint 前中断也会认领原字节，不重新加密。加密前预留明文大小、每 64 KiB 的 16 字节标签及每文件 16 KiB 头部余量，已暂存数据直接计入文件系统占用。

本次新副本优先处理，然后按开始时间由新到旧重试旧待上传项；有限预算优先取得最新恢复点，不被积压饿死。重试共用总预算，检查目的地、公钥绑定、文件身份和摘要。无效、不可读、原回执不匹配或目的地已变更的旧任务跳过并保留原文件和密文，在 `offsite.skipped_pending` 记录固定原因码告警；这些跳过告警本身不使本次失败。单个项目上传、冲突或收口失败记录到 `offsite.failed_items`，继续其他项目；全部处理完或总预算耗尽时，只要有失败，本次 outcome 为 failed、退出 3，failure 保留首个失败的阶段与固定错误码。正在执行时 outcome 保持 running，预算耗尽将活动项目记为 timeout，且不覆盖更早的失败；状态目录整体无法枚举或运行记录无法写入时仍停止推进。任务持久保存原密文身份、摘要、已校验对象及固定字节的完成记录；上传失败退出 3，保留本地备份、密文和任务。daily 和所需 monthly 完成后追加本地完成事实，删除暂存密文与待上传项。长期失败会使本地积累直到 `disk_low`，不通过删除尚未取得副本资格的备份腾空间。

启用备份范围时，同一 daily/monthly 前缀下还会上传 `<archive>.scope.bundle.age` 与 `<archive>.scope.json`（`offsite.daily/monthly.scope`）：范围密文已在本地封存，不再重新加密；sidecar 只含摘要与相对路径，最后上传。旧待上传项没有范围对象时照常完成。对象路径为 `<prefix>/daily/YYYY/MM/DD/<run_id>/<文件名>`，日期取 manifest `created_at` 的 UTC 日期。每个目的地、每个备份 UTC 月的第一份完成副本还把相同密文写入 `monthly/YYYY/MM/<run_id>/`。月标记保存在 `<state-dir>/offsite/months/`；缺失时遍历 LIST 的全部月完成记录，格式、字段、缺件或长度/摘要无效的逐条跳过，只输出固定原因码 `monthly_record_invalid`。遇到首份完整有效记录即恢复标记；全部无效则正常创建本次月副本，LIST/GET 传输或权限错误仍使该项目失败。旧任务先前的未完成月选择会复核，避免新副本已完成后再次发布另一份月完成记录。先上传 archive、再 manifest，最后发布 `completed.json`（`auction-backup-upload.v1`：run_id、created_at、两份对象名/长度/密文 SHA-256/状态、明文 manifest SHA-256、age 版本、校验时间）；没有完成记录的副本不是成功恢复点。单次 PUT 原生 create-only；超过 128 MiB 用 64 MiB 起的分片、最多 10000 parts、并发最多 2。分片先 HEAD，其完成请求没有条件写入，依靠 bucket lock、唯一命名、原密文重用与完整校验保护不可变性。409/412 或响应丢失后，已有对象长度和完整 SHA-256 一致记 `already_present`，不一致为冲突；不覆盖、删除或换名。所有对象均 HEAD + 顺序区间回读校验；每个 get_range 不超过 64 MiB，累计实际长度和全部字节的 SHA-256，两个结果均匹配才承认成功。每段受 300 秒请求超时约束，整体仍受本次运行预算约束，不把 ETag 当摘要；工具不删除远端对象，淘汰由 bucket 生命周期完成。

磁盘使用备份目录文件系统的非特权可用块计算：字节与比例下限都须满足，任一次不足记录 `disk_low` 并退出 3，不先清理仍应保留的恢复点。总预算从命令启动计算，异步子进程、数据库等待、分块摘要读取和清理共享期限；到期记录 `timeout` 并退出 3；若此前已有项目失败，顶层 failure 保留首错，超时活动项目另记在 `offsite.failed_items`。终态同步及最多五秒的打卡另留 systemd 余量。`SIGKILL`、断电或 systemd 强制终止当次可能只留下运行中记录，故当次依赖 systemd 失败状态与 journal；下次启动取得同一状态目录锁后，把有效残留记录收口为 `interrupted`。若终态已发布、身份与已知 archive 证据一致，则沿用已有终态，不改写结果。残留记录无法解析、字段无效，或同名终态无效/冲突时，将原文件以 0600、无覆盖改名为 `<state-dir>/running.invalid-<UTC时间戳>-<本次run_id>.json`，记录固定告警码后照常备份；历史终态不修改。只有记录读写或改名保留等存储操作失败才记 `recovery_failed` 并停止。

终态文件为 `<state-dir>/receipts/<run_id>.json`，格式 `auction-backup-run.v1`，0600 临时文件写入并 fsync 后以 `RENAME_NOREPLACE` 无覆盖发布，再同步目录；历史终态不覆盖。运行中状态只有 `<state-dir>/running.json`，阶段更新以临时文件原子替换；`<state-dir>/scheduled.lock` 从初始化收口到打卡结束始终由当前进程持有，无单独记录租约。运行记录初始化先于配置加载，配置失败也写终态；状态目录本身无法创建或写入时依靠退出码和日志处理。

| 回执字段 | 含义 |
| --- | --- |
| `format/run_id/started_at/finished_at/elapsed_millis` | 格式、身份、UTC 时间与本次运行耗时 |
| `stage_timings` | 已结束阶段的单调时钟耗时；interrupted 保留最后 checkpoint 的已知值，不把停机时间补算成执行时间，finished_at 为收口时间 |
| `outcome/stage/failure` | 终态 `completed/failed/interrupted`；stage 是最后执行阶段，failure 保存首个失败的阶段与固定 `error_code`，不含底层错误链 |
| `database_name_sha256/output_dir/policy` | 库名绑定、受控输出目录、本次普通策略；配置尚未成功时 policy 可为空 |
| `archive` | 文件名、摘要、schema、创建时间、archive/manifest 的本机文件身份和 `verified`；恢复仍使用原 manifest v1 |
| `archive.scope` | 启用备份范围时的 sidecar/密文文件名、摘要、本机文件身份与文件数；旧 v1 回执缺省为空；不记录绝对来源目录或内容 |
| `disk_before/disk_after` | 检查时的总字节、可用字节、`reserved_bytes`（待写密文空间，旧 v1 默认 0）、阈值与是否通过；扣除预留后仍须满足两个水位 |
| `cleanup/recovered_interrupted` | 成功清理及跳过项目和计数、此次收口的中断数；不删除历史回执 |
| `recovery_warnings` | 旧记录无效时为 `running_record_invalid`，同名终态无效或冲突时为 `terminal_receipt_conflict`；只保存固定原因码，不包含文件内容，也不改变新备份结果；旧 v1 回执缺省为 `[]` |
| `heartbeat_configured` | 本次结果对应的成功或失败地址是否配置；不记录 URL 或发送结果，结果只写 stderr/systemd journal |
| `offsite` | `enabled/age_version`、`daily/monthly`（archive/manifest/completion 的 key、bytes、sha256、uploaded/already_present 及 verified_at）、`monthly_written`、`pending_objects`、`retried_runs/retried_count`；重试 ID 列表最多 256 项；旧 v1 缺省未启用 |
| `offsite.skipped_pending/skipped_pending_count` | 跳过旧任务的可选 run_id 与固定 reason；列表最多 256 项，另有完整计数；原因见下文，原任务与密文不改写、不删除 |
| `offsite.failed_items/failed_count/active_run_id` | 项目失败的 run_id、stage、error_code；列表最多 256 项，另有完整计数；active_run_id 为执行中的任务，正常终态为空，旧 v1 字段缺省兼容 |

`offsite.skipped_pending.reason` 为 `pending_unreadable`、`pending_record_invalid`、`pending_destination_changed`、`pending_identity_mismatch`、`pending_source_invalid` 或 `pending_source_mismatch`。告警只含固定原因码与可确认的 UUID，不记录文件内容、秘密或完整路径。当前 daily 即使已经成功，旧项失败仍会使整体 outcome 为 failed；选恢复点应核对 daily 完成证据和远端 completed.json。

常见错误码为 `config_error`、`output_lock_busy_or_invalid`、`output_directory_invalid`、`disk_check_failed`、`disk_low`、`create_failed`、`scope_failed`、`verify_failed`、`retention_failed`、`recovery_failed`、`receipt_failed`、`timeout`、`interrupted`。范围阶段失败时 archive 与 manifest 已发布但不带 sidecar，不能作为完整恢复点；按 `scope_failed` 排查来源权限、age、上限或文件变化后重跑。正常收口的成功/失败均输出一个 JSON 摘要（`outcome/run_id/receipt/failure`），调用方结合退出码判断；状态目录取锁失败不写回执，回执发布失败可能只保留运行中记录。

定时入口的回执与打卡只有阶段与固定错误码，不含底层错误链。同一错误码可能对应多种原因（如 `create_failed` 可以是 `--database` 与 Worker 配置的库名不一致、备份期间 schema 版本变化或备份源缺少 Auction schema 身份），因此收口失败（`recovery_failed`）、配置加载（`config_error`）、备份阶段与终态发布（`receipt_failed`）的错误另在 stderr（systemd 下即 journal）输出一行 `backup run_id=<run_id> stage=<阶段> detail=<原因>`：正文与手动命令打印的错误同源，只含已脱敏的上下文（不含连接串、口令、Cookie 或密钥；异机对象存储只给固定分类码，age 的 stderr 不输出），控制字符换成空格并截断到 512 个字符；错误链含任务 panic 时只写 `任务异常：panic`，不输出 panic 内容。总预算超时没有错误对象，不输出 detail。按回执的 `run_id` 用 `journalctl -u auction-backup` 找到同一次运行的 detail 行；journal 里另有 `pg_dump`/`pg_restore` 子进程自身写出的 stderr。

异机阶段为 `offsite_preflight/offsite_encrypt/offsite_retry/offsite_daily/offsite_monthly/offsite_finalize`，阶段错误码为 `offsite_preflight_failed/offsite_encryption_failed/offsite_retry_failed/offsite_daily_failed/offsite_monthly_failed/offsite_state_failed`；R2 适配器进一步给出固定分类 `offsite_configuration_invalid/offsite_local_read_failed/offsite_access_denied/offsite_transport_failed/offsite_object_conflict/offsite_remote_record_invalid`。底层 SDK 正文、凭据、签名 URL 和 age stderr 均不输出。回退为 `[backup.offsite] enabled = false`，下一次运行生效，暂停旧待上传项但不放宽其清理资格；停用 timer 停止后续全部定时任务。

打卡读取 Worker 敏感 TOML 的 `backup_heartbeat_success_url/backup_heartbeat_failure_url`，默认空即不建客户端、不联网。外部服务目前暂缓启用，示例保持空值。启用后，在终态发布后向对应地址发送一次 HTTPS GET，禁止 userinfo、重定向、环境代理与重试；连接预算三秒、请求总预算五秒，不携带 Cookie，不读取响应正文。结果只经 `progress()` 向 stderr 输出 `sent/failed/not_configured` 和可选 HTTP 状态码，systemd 下进入 journal，不另写打卡回执，不改变备份结果与退出码。Worker 配置尚不能加载时按未配置处理；回执存储失败则记录错误并尝试一次失败打卡。

### WAL 归档、每周基础备份与上传

```bash
# PostgreSQL archive_command 入口（以 postgres 账号执行，不读敏感 TOML）
auction-cli wal archive --staging-dir /var/lib/auction/wal-staging \
  --recipient age1<收件人公钥> /path/to/pg_wal/000000010000000000000001 000000010000000000000001

# 每周物理基础备份（以 postgres 账号执行，需要 REPLICATION 权限）
auction-cli wal base-backup --staging-dir /var/lib/auction/wal-staging \
  --recipient age1<收件人公钥>

# 独立上传器（auction 账号，systemd timer 每 5 分钟调用）
auction-cli --config-dir /etc/auction wal upload \
  --staging-dir /var/lib/auction/wal-staging --budget-seconds 300
```

`wal archive` 的 `SOURCE`（PostgreSQL `%p`）与 `NAME`（`%f`）都是位置参数，`NAME` 必须等于 `SOURCE` 的文件名；段名只接受 24 位十六进制 WAL 段、`<8 位十六进制>.history` 与 `<24 位>.backup`。命令校验收件人公钥形状（62 字节 `age1` + bech32）、暂存目录（绝对路径、非符号链接、禁止 other 写入）与源文件（无符号链接的普通文件），并对已打开源文件计算 SHA-256。随后按 `zstd -q -T1 -c -- <源>` → `age --encrypt --recipient <公钥>` 的顺序压缩与加密，写入 `<段名>.zst.age` 临时文件；两个子进程都退出 0 后才 `fsync` 文件、设为 0640、改名发布，再 `fsync` 目录并写入 `<段名>.zst.age.manifest.json`（`auction-wal-archive.v2`：段名、源字节数/mtime/SHA-256、密文长度/SHA-256、归档时刻）。任一步失败都以退出码 3 结束并清理本次临时文件，由 PostgreSQL 重试同一段；失败原因只含固定阶段与有界 stderr 文本，不含密钥。同一暂存目录同时只允许一个归档：互斥锁直接加在暂存目录上，不产生锁文件，被占用时以非零退出由 PostgreSQL 重试；旧版本留下的 `.wal-archive-<段名>.lock` 空文件不再使用，升级后可以删除。

重复归档只认 manifest 或上传回执：源字节数、mtime 与源 SHA-256 必须全部一致才输出 `already_archived` 并退出 0，不重复加密；本地密文还须匹配 manifest 中的长度和 SHA-256。旧 v1 manifest/回执虽可解析，但没有源摘要，不能证明同名内容相同，遇到时失败关闭，须由操作者核对后处理；只有密文而没有 manifest 表示上次在发布前中断，删除该密文后重新归档（PostgreSQL 从未收到成功退出）；manifest 存在而密文缺失或任一身份/摘要不符时失败关闭，不覆盖既有证据。

`wal base-backup` 生成每周物理基础备份，按 postgres 账号运行且不读敏感 TOML。它执行 `pg_basebackup --pgdata=- --format=tar --wal-method=fetch --checkpoint=fast --label <备份 ID> --no-password`，连接使用 libpq 默认值（本机 socket、peer 认证），因此执行账号必须有 `REPLICATION` 权限或为超级用户；`-D -` 要求集群没有额外表空间，`-X fetch` 把所需 WAL 并入同一个 `base.tar` 流。tar 流经 `zstd -q -T1 -c` 与 `age --encrypt --recipient` 写入 `<备份 ID>.tar.zst.age`（0640），`fsync` 文件与目录后发布 `<备份 ID>.tar.zst.age.manifest.json`（`auction-base-backup.v1`：备份 ID、开始/结束时刻、压缩前后字节数、密文 SHA-256）。备份 ID 固定为 `base-YYYYMMDDTHHMMSSZ`（UTC）；任一外部程序非零退出都以退出码 3 结束并清理临时文件，不发布任何一方；同一秒内重跑返回 `already_created`，只有密文而没有 manifest 时清理后重新生成。进程被超时、OOM 或重启强制终止时会留下 `<备份 ID>.tar.zst.age.tmp`（可接近整库压缩量），下一次 `wal base-backup` 开始时逐个取得该备份 ID 的锁 `.<备份 ID>.lock` 后删除，锁仍被持有的保留；清理结果写入 journal（`status=discarded_interrupted`/`interrupted_kept`），清理失败不阻止本次备份。

`wal upload` 的 `--budget-seconds` 范围 1–3600（默认 300），超出在参数层拒绝；超过 30 天的 `<段名>.wal-upload.json` 上传证据在每次运行末尾清理（同段 manifest 仍留在本地时保留），失败计入报告。它读取 Worker 配置，`[backup.offsite] enabled = false` 时执行本地基础备份保留清理，输出 `outcome = skipped`（`remaining` 如实报告未上传的 WAL 段）并退出 0；清理失败或存在无效暂存项时为 `failed` 并退出 3；否则在暂存目录内取 `wal-upload.lock` 互斥锁，按段名顺序把 `<段名>.zst.age` 上传到 `<prefix>/wal/<段名>.zst.age`，再按备份 ID 顺序把每组基础备份上传到 `<prefix>/base/<备份 ID>/`：先密文、再 manifest，最后发布字节固定的 `completed.json`（`auction-base-upload.v1`）。远端已有相同长度与完整 SHA-256 的对象记 `already_present`（bucket lock 下重传返回 409）；WAL 上传前重算本地密文 SHA-256 并与 manifest 比对，校验通过后先写 `<段名>.wal-upload.json` 持久证据（`auction-wal-upload.v2`，源字节/mtime/SHA-256、密文长度/SHA-256、远端键），再删除本地密文与 manifest 并 `fsync` 目录；PostgreSQL 重试同一段时必须匹配源摘要才能据此判定已归档。旧 v1 上传证据缺少源摘要，不能证明重复身份；v1 暂存 manifest 缺少密文 SHA-256，虽可解析并列为待上传项，上传器仍会在网络发送前失败关闭。两类旧证据均须由操作者核对后处理。基础备份成功上传后写入本机证据 `<备份 ID>.upload.json`（`auction-base-receipt.v1`，含目标身份），只有 endpoint、bucket 与前缀仍一致时后续运行才据此跳过重复回读（`base.already_verified`），证据缺失、无效或目标变化按未上传处理；本地保留最新 3 组完整暂存项，更旧的组依次删除本机证据、manifest 与密文，本次上传失败的组不参与删除。失败、冲突或预算耗尽保留本地文件并以退出码 3 结束。stdout 报告含 WAL 的 `uploaded/already_present/failed/invalid/incomplete/remaining` 与 `base.uploaded/base.already_present/base.already_verified/base.failed/base.retained/base.removed`：`invalid` 是 manifest 无效或长度不符的项，`incomplete` 是创建进程尚未发布完成的项（WAL 段名或基础备份 ID），两者都不删除本地文件。

归档密文是 age 公钥加密结果、manifest 无秘密，因此发布为 0640 并依赖暂存目录的 setgid 组共享（`postgres:auction`、`2770`）；上传器与归档命令使用不同账号时不要改成 0700。启用顺序、停机时段门禁、验证查询与时间点恢复见[ops/deploy/RECOVERY.md#wal-归档与时间点恢复](../../ops/deploy/RECOVERY.md#wal-归档与时间点恢复)。`archive_mode` 默认仍为 `off`。

### 主机侧运维告警报告

```bash
auction-cli --config-dir /etc/auction alert report \
  --backup-output-dir /var/backups/auction/scheduled \
  --backup-state-dir /var/lib/auction/backup \
  --wal-staging-dir /var/lib/auction/wal-staging \
  --restore-drill-dir /var/lib/auction/restore-drills
```

`alert report` 读取 Worker 配置（含 `[backup]` 水位与 `[backup.offsite]`）后采集三项主机事实：备份输出目录的 `statvfs` 非特权可用块、`<state-dir>/receipts/` 中开始时间最晚的终态回执、WAL 暂存目录中已发布 manifest 且尚未上传的段。它不执行备份、上传或迁移，也不写回执；报告只输出安全投影（kind/scope/count/age/fingerprint/摘要），不含路径、底层错误正文或凭据。

- `backup` 来源：可用空间不同时满足 `[backup].min_free_bytes` 与 `min_free_percent` 时产生 `disk_capacity_low`（count 为缺口字节）；最近一次终态为 `failed`/`interrupted` 时产生 `backup_failed`（age 为距 `finished_at` 的秒数）。目录或回执不可读、或没有任何终态回执时，观察标记为来源不完整（`source_unavailable`），已确认的异常仍然上报，但不会关闭该来源的历史告警。
- `backup` 来源的月度恢复演练（可选 `--restore-drill-dir`）：只读该目录一层的 `*.json`，只认成功的 `auction-postgres-restore.v1`（取 `restored_at`）与 `conclusion.result` 为 `passed` 的 `auction-migration-drill.v1`（取 `finished_at`），跳过符号链接、超过 1 MiB 与无法解析的文件。最新成功演练的完成时刻晚于本机时间超过 5 分钟时按回执不可信处理（告警码 `restore_drill_clock_ahead`，来源标记为不完整）。最新成功演练超过 35 天或没有任何成功回执时产生摘要级 `restore_drill_overdue`（从未演练时 count 为 0）；目录不可读时来源标记为不完整、不关闭历史告警；省略参数则不检查，已有的 `restore_drill_overdue` 保持原状（不会因本次缺席被关闭），同一报告中的磁盘与备份告警照常按结果关闭。
- `wal` 来源：`[backup.offsite] enabled = false` 时暂存是本机唯一副本，报告输出 `wal_offsite_disabled` 并解除历史告警；启用异机副本时，最老暂存段达到 30 分钟产生 `wal_upload_stalled`（count 为暂存段数，age 为最老段年龄）。manifest 无法解析、密文长度不符，或只剩 manifest 且没有上传证据（密文丢失）的段只在报告的 `warnings` 与日志中给出 `wal_invalid_entries`，不产生告警行，处置见[验证与失败处置](../../ops/deploy/RECOVERY.md#验证与失败处置)。暂存目录不可读时同样标记来源不完整。
- 未启用 `[worker.operations_alert]`（或告警运行状态为停用）时输出 `outcome = skipped`、`reason = operations_alert_disabled` 并退出 0，不写任何告警行。
- 幂等：signal fingerprint 只由 `kind` 与固定 scope 决定，重复运行是 upsert；`next_notify_at` 在已有行上保持不变，因此 CLI 重试不会产生第二条告警或重置冷却。`backup` 与 `wal` 独立提交，缺少一项证据不影响另一项来源的恢复判定。
- 固定观察窗口（代码常量，不进入运行配置）：WAL 暂存积压 30 分钟。timer 示例见 `ops/deploy/systemd/auction-alert-report.{service,timer}.example`；处置步骤见[ops/README.md#告警处置手册](../../ops/README.md#告警处置手册)。

## 业务运维

以下命令读取 Worker 配置。

### 凭据

```bash
auction-cli credential list --kind mail --status active
printf '%s' "$COOKIE" | auction-cli credential import --kind mail --world main --label bot-main --actor ops \
  --command-id <UUID>
```

`--command-id` 必填且必须由调用方生成：响应丢失或超时后用同一 ID 与相同参数重试，服务端只重放已提交结果，不会再登录远端或写入第二条 active 凭据。`import` 只从 stdin 读取 Cookie 头（去掉末尾换行），用敏感配置中的 `credential_data_key` 加密后写入，与 Admin 凭据页共用同一服务、命令账本与审计。两种凭据都必须含合法的 `ipb_member_id` 与 `ipb_pass_hash`：`--kind mail`（MoogleMail 游戏 Cookie）只保存这两个字段；`--kind forum`（E-Hentai 论坛 Cookie）保留通过校验的原始 Cookie 头。`--world shared` 同时服务 main 与 isekai。Worker 在启动时装载 active 凭据，导入后需重启 Worker 生效。`list` 只输出安全投影，不含密文或明文。

### 论坛写入恢复

```bash
auction-cli forum recovery --limit 100
auction-cli forum authorize-retry --auction-id <拍卖UUID> --command-id <UUID> --actor ops \
  --confirm 'AUTHORIZE FORUM WRITE <拍卖UUID>'
```

`recovery` 只读列出全部建帖失败的拍卖：写入结果未知、只读对账中、等待人工授权，以及建帖前就失败的主题（如 `protocol_drift`、`body_too_large`、`configuration`、`equipment_links_failed`）。建帖前失败的主题没有发出过创建请求，不需要也不接受 `authorize-retry`：按失败码修正后重启 Worker，仍在 Preview 或 Live 的场次每次启动各重试一次，已结束的场次不再补帖，见[docs/guide/forum.md#写入安全](../../docs/guide/forum.md#写入安全)。Worker 对未知写入先按精确标题只读查找主题；未命中时停在 `write_authorization_required`，此时才可用 `authorize-retry` 以稳定命令 ID、逐字确认与追加审计授权下一次创建尝试。同一命令 ID 换参数即冲突。

### 论坛撞名后释放旧名

论坛回帖出价者的显示名（按用户名与游戏角色 ID 比对，不区分大小写）已被其他用户占用时，该楼层按身份不可用跳过且不补录（见[docs/guide/forum.md#身份](../../docs/guide/forum.md#身份)）。由运维人工判断占名记录是否为旧名后，用改名释放该名字：

```bash
auction-cli user rename-preview --user-id <占名用户UUID> --new-name <新名字>
auction-cli user rename --user-id <占名用户UUID> --new-name <新名字> --expected-state-version <N> \
  --command-id <UUID> --actor ops --confirm 'RENAME USER <占名用户UUID> TO <新名字>'
```

- `rename-preview` 只读：输出用户安全投影（用户名、论坛账号数字 ID、`key_status`、`state_version`，不含 Key 与 Cookie）、`name_available`（新名字是否未被其他用户的用户名或游戏角色 ID 占用）、未完结结算义务与在途投递（按 `execution_state`、投递状态分组计数）与对象当前领先的未结 lot 数（不阻止改名）。
- `rename` 与 Admin 改名共用同一存储事务与命令账本：`username` 与 `game_player_id` 同改为新名字（数据库约束要求二者相同，不能只改其一），`state_version` 栅栏、`user_renames` 与 `audit_records`（`user.rename`）同事务写入。不改论坛账号绑定与论坛身份映射，不合并用户、不迁移出价与结算、不补录被跳过的楼层；出价人在名字释放后重新发帖即可登记。
- 拒绝条件（失败关闭，不写任何行）：版本与 `--expected-state-version` 不符；新名字与当前名相同或已被其他用户占用；对象仍有未完结结算义务（含以旧名冻结收件人的货款与退回装备义务）或以旧名为收件人的在途投递（`prepared`、`pending`、`claimed`、`sending`、`manual_reconcile`）。原因是买方成交与退款义务的收件人在履约时读取当前用户名，改名会改变货款与装备的去向；卖方义务冻结旧名，旧名释放后会寄给随后占用它的玩家；错误信息按状态分项给出计数。
  - 未完结结算义务指以该用户为收件人（卖方义务按冻结的旧名匹配，不区分大小写）、履约状态不是 `satisfied` 的义务，以及还没有履约行的非或有义务（计数里记为 `no_fulfillment`）。两类永久存在的行不算：每个成交 lot 留给买家的、从未激活的或有退款（没有待寄的邮件，日后被激活时按届时的用户名寄出）；已被恢复收口终结的 `failed`（Admin 确认收回或取消、COD 退回达到上限、装备收回，以对应的处置事实为证）。
  - `pending`、`prepared`、`enqueued` 等待其自然完成或先用 `settlement` 等命令处置完再改名。其余停在 `failed`、`manual_reconcile` 的履约同样拒绝（例如结算退件代管、装备损失后的线下补偿、结果未知的投递），这些状态不会自行解除；确需改名时由维护者人工核对去向后改走 Admin 改名接口。
- 幂等：`--command-id` 必填；同 ID 同参数重放已提交结果（输出 `replayed: true`，不重做检查），同 ID 不同参数冲突。输出的 `rename_id` 等于命令 ID，可在 Admin 改名历史页回滚；回滚时旧名若已被占用则返回冲突。
- 审计 actor 落为 `cli:<--actor>`；与 `forum authorize-retry` 等写命令不同，这里不记录 CLI 主机身份（沿用 Admin 改名的账本，没有对应列）。
- 风险：命令只保证新名字在本库唯一，不证明它属于被改名的人；若恰是他人的 HV 角色名，改名后该记录的 MoogleMail 身份会指向他人。`key_status` 为 `active` 的 MM 注册用户改名后，原玩家用旧名发邮件会被当作新玩家，需要 `rebind` 或重新 `register`。
- Admin 的 `PATCH /api/v1/admin/users`（`action=rename`）不受未完结义务门禁约束，门禁只在本命令路径生效。

### 装备 PM 对账

```bash
auction-cli pm list --status manual_reconcile
auction-cli pm reconcile --notification-id <UUID> --command-id <UUID> --expected-fencing-version <N> --actor ops
```

`--status` 取值限 `pending`、`claimed`、`sending`、`succeeded`、`suppressed`、`manual_reconcile`，其余在参数层拒绝；`list` 输出超价提醒私信的安全状态、fencing 版本、时间与原发送者，不含正文、收件人或租约 token。`reconcile` 以版本 CAS、稳定命令与追加审计请求 Worker 用原发送者只读核对 Sent；返回的是请求被接受的快照，不表示私信已送达。没有重发、放弃或强制成功入口。

### 邮件证据

```bash
auction-cli mail export-evidence <evidence-id> --output /secure/evidence-<id>.json
auction-cli mail inspect-sent <obligation-id> --output /secure/sent-<id>.json
auction-cli mail poll-status [--world main|isekai]
auction-cli mail skip-message --world main --mid <MID> --reason-code parse_failure \
  --reason '<单行说明>' --actor <ID> --command-id <UUID> --acknowledge-attachments-remain \
  [--apply --confirm 'SKIP MAIL main/<MID>']
```

- `export-evidence` 按 Worker 日志中的 `evidence_id` 解密导出 MoogleMail 诊断归档（目录为 `[worker.mooglemail.diagnostics].directory`）。归档头部的 `key_source` 决定使用哪个密钥域的密钥环（`mail_diagnostics`、`credential` 或 `equipment`），可用 `--key-source` 限定候选域；同一域内保留的旧 key 也能解密历史证据。未配置的域跳过；已配置但密钥格式无效的域直接报配置错误，不静默换用其他域。不联网、不写数据库。
- `inspect-sent` 只针对撤拍退回（`withdrawn_return`）义务：读取冻结的收件人、世界与装备，用该世界唯一的 active 邮件凭据只读查询 Sent 中的精确邮件，结果标记 `time_unverified`，`collected` 也不等于已送达证明。不发送、不改变履约状态。
- `poll-status` 只读数据库，输出各世界邮箱的游标、`consecutive_failures`、最近失败码与安全详情、下次轮询时间，以及待读窗口里的 MID、到达与登记时间和是否已登记跳过；不输出发件人、主题或正文。
- `skip-message` 为卡住整个世界收件的单封非寄售形状邮件（严格解析确定性失败，或发件人被白名单拒绝）登记人工跳过：一封一命令，`--reason-code` 取 `parse_failure`、`allowlist_block`、`other_deterministic`，`--reason` 为单行说明（不要写入邮件内容）。必须带 `--acknowledge-attachments-remain`，声明附件仍在游戏邮箱、需自行在游戏内处置；省略 `--apply` 只演练，`--apply` 还须 `--confirm 'SKIP MAIL <world>/<mid>'` 逐字确认，`--command-id` 与 `--actor` 必填。只有已在待读窗口登记、且尚无入站事实的 MID 才能登记（`not_staged`、`already_completed`、`already_skipped` 为拒绝结果）。结果未知时用同一 `--command-id` 与参数原样重试；同 ID 不同参数报 `command_id_conflict`。记录只追加，没有撤销入口。Worker 之后对清单内的 MID 不再 GET 详情，改写 `mail_operator_skipped` 的 rejected 入站事实并让游标越过它；寄售形状的邮件（主题 `consign`，或系统退件且不是可识别的结算退件）即使登记也不会被过滤，Worker 只记警告并照常读取，没有绕过开关。不产生告警，也不对附件做任何 Take、退回或重发。

### 装备损失人工收口

```bash
# 默认只读，不访问游戏或论坛
auction-cli --config-dir /etc/auction settlement equipment-loss <LOT_UUID>

# 逐字使用 preview 的版本、账户、卖方金额与 confirmation，先替换全部占位值
auction-cli --config-dir /etc/auction settlement equipment-loss <LOT_UUID> --execute \
  --command-id <STABLE_COMMAND_UUID> --actor ops --reason '<装备损失原因及人工处置责任>' \
  --funding-uid <UID> --expected-recovery-version <RECOVERY_V> \
  --expected-payment-version <PAYMENT_V> --expected-delivery-fencing-version <DELIVERY_V> \
  --seller-amount <SELLER_AMOUNT> --buyer-compensation-external \
  --confirm 'RESOLVE EQUIPMENT LOSS <LOT_UUID> <UID> <RECOVERY_V> <PAYMENT_V> <DELIVERY_V> <SELLER_AMOUNT> EXTERNAL BUYER COMPENSATION'
```

- `--reason` 须为 1–2048 字节、首尾无空白且不含换行的单行文本（`confirm-sent`、`release-unsent` 同），否则在参数层以退出码 2 拒绝。
- 默认输出 `outcome=preview`，`preview` 原样序列化应用端口的安全投影，包含 `eligible`、`blockers`、资金 UID、恢复/付款履约/投递版本与冻结买卖方金额。`execution.confirm` 给出逐字确认短语，`execution.argv_template` 给出独立参数数组模板；替换配置目录、稳定命令 UUID、操作者与原因占位值后按参数执行，不要把 JSON 直接交给 shell `eval`。没有可投影的资金 UID 时 `execution=null`；有模板不代表资格通过。
- 执行必须同时提供示例中的全部参数。缺少 `--execute` 时不得携带执行参数；缺参数、零 UUID、操作者格式错误或确认短语不匹配时在写入前拒绝。全部业务资格、资金模式与状态版本由结算 owner 在事务中校验；CLI 不另查 SQL 或推断 Sent。
- 本命令仅用于 main 已结算成交、原装备 COD 因库存读取失败而停在人工核对、全部发送尝试明确未开始外写的装备损失。只支持已就绪的 `record_only` 资金账户，`strict_cash` 拒绝执行；账户模式与既有结算金额均不改变。任何外写未知、既有收款或冲突恢复/资产处置都不能靠该命令绕过。
- `--buyer-compensation-external` 是操作者承担买方线下补偿责任的声明，不能证明线下补偿已支付。原付款以 `operator_equipment_loss_v1` 人工处置证明收口，绝不伪造 Sent、COD 收款或卖方已收款；责任资金沿原冻结结算分配，不记为真实 `collected_payment`。原结算与补偿流水保留，不走成交撤销冲正、重列或拉黑。
- 成功输出 `outcome=committed`，同一 ID 同参数重放输出 `outcome=replayed`，`result` 包含原付款投递、卖方义务与金额等审计结果。连接或响应错误不能证明未提交：必须原样重放同一命令 ID 与全部参数，不要先用新 preview 的版本替换原请求；同 ID 换参数冲突。
- 原装备投递永久终结为 `failed/equipment_destroyed`，不能再从 Admin 重试或恢复投递；不再催款或执行该件买方退款。卖方货款只解除阻塞，仍使用原冻结金额，通过正常 `SellerPayout` 履约和真实邮件支付，命令成功不代表卖方已收款。详见[docs/guide/settlement.md#装备损失人工处置](../../docs/guide/settlement.md#装备损失人工处置)。

### Sent 人工证据确认

```bash
# 只读数据库预览；证据由操作者观察原生 Sent 后准备，不发起游戏请求
auction-cli --config-dir /etc/auction settlement confirm-sent <DELIVERY_UUID> \
  --evidence /private/sent-evidence.json

# 逐字使用 preview 的版本、确认短语及要求的接受项
auction-cli --config-dir /etc/auction settlement confirm-sent <DELIVERY_UUID> \
  --evidence /private/sent-evidence.json --execute \
  --command-id <STABLE_COMMAND_UUID> --expected-fencing-version <FENCE> \
  --actor ops --reason '<原生证据来源及人工关联责任>' \
  --accept-collected-assets --accept-attempt-history --confirm '<PREVIEW_CONFIRM>'
```

- 证据只按闭集 `ManualSentEvidence` 解析：`schema_version=1`，`world_id`、`external_mail_id`、`sender_uid`、`sender_name`、`recipient`、`subject`、UTC `sent_minute`/`observed_at`、32 字节数组 `original_body_digest`/`observed_body_digest`、整数 `remaining_credits`/`cod_pending`、字符串数组 `equipment_ids`、布尔 `collected` 和原生 `receipt`。字段全部必填，未知字段拒绝。最多 64 KiB，使用既有有界、非阻塞普通文件读取器，拒绝符号链接、FIFO、设备等特殊文件；不要将凭据放进证据。
- 可确认的投递：结果未知（`manual_reconcile` 下的 `write_unknown`，或发送租约过期的 `lease_expired_outcome_unknown`）或被 Admin 判失败的 main 结算发送。`sender_uid` 对应的资金账户为 `ready` 或 `frozen` 都可执行；冻结账户上的确认不解冻，之后用零额 `funds reconcile` 复核。阻断项 `requires_unique_ready_sender_funding_account` 现在表示账户不存在、不唯一、UID 不符或尚未对账。
- `equipment_ids` 只记录远端当前实际剩余 EID，已领取时为空；不得将期待 EID 填入观察值。原始正文摘要绑定冻结发送正文，不能用当前模板重渲染；已领取时还须保留游戏追加的原生附件收取/COD 回执。应用端口统一核对冻结期待、发件身份、发送分钟区间、金额、附件与历史尝试。
- 入口支持 main 结算的单件装备 COD、流拍/撤拍退回，以及原货款已寄出的 `seller_payout`。原投递须有冻结发送尝试、处于结果未知的人工核对状态或被 Admin 对账判失败且其后无变化（预览 `corrects_admin_failure=true`），且无活跃 claim 或冲突处置。货款只接受正额 Credits、零 COD 与空 EID：未领取时原额仍在且回执为空，已领取时须带原生 `Removed attachment: <千分位金额> Credits` 回执并加 `--accept-collected-assets`；原 `seller/unknown` 资金占用及 reserve/unknown 分录必须精确绑定同一账户、lot、义务、投递和金额。默认 `outcome=preview`，`preview.blockers`/`eligible` 表示当前资格；预览不写入或授权重发。
- 预览与执行都在锁定投递的事务里对照 Worker 实见的附件编号。证据文件没有证据引用字段，按 `external_mail_id` 取该投递上同一 MID 最近一次 Worker 观察（`mailbox_sweep` 或 `sent_reference_sighting`），观察不能由证据文件代填。未领取的装备与货款需要这份清单：没有带编号的观察时 `preview.blockers` 含 `missing_observed_equipment_ids`，等 Worker 的 Sent 维护读到这封邮件后重新预览，没有参数可以跳过；实见清单与冻结清单或证据里的 `equipment_ids` 不一致时含 `observed_equipment_ids_mismatch`，先核对 MID 与证据内容，不要继续确认。已领取的装备不要求当前清单，但现存的领取前实见编号必须与冻结清单一致。
- 执行参数只能与 `--execute` 同时使用；命令 ID、版本、操作者、原因与 `--confirm` 全部必填。`--accept-collected-assets` 和 `--accept-attempt-history` 只在 preview 要求时加入，示例中的两项不能机械照抄。确认短语绑定投递、版本、MID、类型化证据摘要与两项接受声明，任何内容变化均须重新预览。`execution.argv_template` 是独立参数数组，不得 `eval`。
- 已收取附件后原 EID 无法再自动证明，接受项记录操作者承担的资产关联责任；旧尝试历史不完整时，另一接受项记录人工关联责任。系统保留全部旧尝试、原结果与审计，追加独立不可变确认，以 `sent_operator_confirmed_v1` 区别于 `sent_exact_payload_v1` 自动精确资产证明，不设置 `sent_verified=true` 冒充自动核验。Admin 仍不能仅凭手填 MID 确认主动 Send 成功。
- 成功输出 `outcome=committed`，同 ID 同参数重放输出 `outcome=replayed`。响应或连接错误不能证明未提交，必须保持原命令 ID、证据内容、原因、版本、接受项与确认短语重放；不要用新 preview 的版本替换原请求。同 ID 换参冲突。
- 装备确认只绑定真实 MID、恢复原投递及履约；COD 实收及后续卖方款仍由 Worker 使用真实收取证明与原冻结结算处理。已寄出的货款确认则复用资金 owner，将原 `unknown` 支出记为 `spent`，不创建新付款、收款来源或投递；同命令重放不重复支出。确认均不代表收件人已经领取，领取状态由正常流程继续核验。更正 Admin 失败结论时原失败命令与审计保留，履约从 failed 恢复正常对账；邮件早于当前尝试时须加 `--accept-attempt-history`。详见[docs/guide/settlement.md#sent-人工证据确认](../../docs/guide/settlement.md#sent-人工证据确认)。

### 未寄出投递的资金占用释放

```bash
# 只读数据库预览，不访问游戏
auction-cli --config-dir /etc/auction settlement release-unsent <DELIVERY_UUID>

# 逐字使用 preview 的版本与确认短语
auction-cli --config-dir /etc/auction settlement release-unsent <DELIVERY_UUID> --execute \
  --command-id <STABLE_COMMAND_UUID> --expected-fencing-version <FENCE> \
  --actor ops --reason '<释放原因及人工处置责任>' \
  --confirm 'RELEASE UNSENT FUNDS <DELIVERY_UUID> <FENCE> SYSTEM NOT STARTED REDISPATCH'
```

- 适用于带资金占用的卖方货款、买方退款投递，且系统已持久记录这次发送没有开始外写：投递 `failed`，结果元数据的 `write_started` 与 `outcome_unknown` 都是明确的 `false`。命令不接受操作者声明“确未寄出”；结果未知、已有 Sent 观察或退信编号、已被退件案件绑定、异世界付款载体与寄售合同义务都被拒绝。由退件案件授权的补寄可以释放，案件随释放链在最终寄出的派发得证后结束。
- 默认输出 `outcome=preview`：`preview.eligible`、阻断码数组 `preview.blockers`、当前 fencing 版本 `expected_fencing_version`、证明档位 `proof_tier`（只有 `system_not_started`）、义务、分配、金额与释放后授权的派发编号 `next_dispatch_no`。`eligible=true` 时 `execution` 给出确认短语与独立参数数组模板，否则为 `null`；不要把 JSON 交给 shell `eval`。
- 阻断码闭集：`delivery_not_found`、`unsupported_delivery_scope`、`requires_system_unsent_proof`、`stale_fencing_version`、`remote_reference_present`、`sent_evidence_present`、`return_or_loss_bound`、`requires_exact_unknown_reservation`、`fulfillment_not_current_dispatch`、`requires_funding_account`。预览只是只读投影，资格与版本以执行事务为准。
- 执行必须同时提供示例中的全部参数；缺参数、零 UUID、非正版本、操作者格式错误或确认短语不匹配在连接数据库前拒绝。
- 成功输出 `outcome=committed`，`result` 含义务、分配、金额、旧投递退役后的 fencing 版本 `retired_fencing_version` 与授权的派发编号 `released_dispatch_no`；同一 ID 同参数重放输出 `outcome=replayed`，不重复记账。连接或响应错误不能证明未提交：原样重放同一命令 ID 与全部参数；同 ID 换参数被拒绝。
- 执行后原资金占用恢复为可用，旧投递永久退役为 `failed/funding_released_unsent`，不能再从 Admin 重试、对账或用 `confirm-sent` 确认。义务以下一派发编号由履约 Worker 换新投递重寄给原冻结收件人并重新过资金门；命令成功不代表款项已寄出，这次补寄计入该义务的补寄次数。规则见[docs/guide/settlement.md#未寄出货款与退款的资金占用释放](../../docs/guide/settlement.md#未寄出货款与退款的资金占用释放)。

### Bot 资金

```bash
auction-cli funds preview --uid <UID>
auction-cli funds open-record-only --uid <UID> --command-id <UUID> --actor ops \
  --expected-version 0 --preview-digest <HEX> --confirm '<preview 给出的 open_record_only 模板>'
auction-cli funds reconcile --uid <UID> --command-id <UUID> --actor ops --expected-version <V> \
  --preview-digest <HEX> --proprietary-credits <P> --compensation-credits <C> --dedicated-account \
  --confirm 'RECONCILE BOT FUNDS <UID> <V> <P> <C> <HEX>'
```

Bot 内部履约（买卖双方之一是 Bot 自己时不经邮件外发）需要一个资金账户，见[docs/guide/settlement.md#bot-内部履约与资金账户](../../docs/guide/settlement.md#bot-内部履约与资金账户)。

- `preview` 只读数据库，输出账户版本、责任投影、阻断项、`preview_digest`、能否开 record_only 账户，以及两种写入的确认短语模板；不访问远端，不代表任何可用额度。
- `open-record-only`：全局尚无资金账户时，建立只记账（`record_only`）账户——系统记录结算责任与真实收款，不读取余额、不以 Bot 现金限制个人消费。已有账户不能用此命令切换模式。
- `preview` 的对账相关字段：`blocks` 按意图列出阻断项（`open` 为全部阻断项；`add_funds` 不含只在开户时成立的旧责任前提，也不含已外发未入账的拍卖 COD 及其召回派生项；`reverify` 只含结构性阻断项），`collection_reserve` 是为已外发未入账收款预留的额度，`collection_reserve_lots` 列出其中追加额度提交时将逐笔登记预留的在途拍卖 COD（`lot_id`、`payment_obligation_id`、`delivery_id`、`face_amount`），`notices` 是只提示不阻断的事项，`cash_floor` 给出零额复核所需观察现金（`reverify`）与追加额度的基数（`add_funds_base`，实际所需为基数加 `P + C`，`note` 字段附说明）。三种对账模式见[docs/guide/settlement.md#对账模式与解冻](../../docs/guide/settlement.md#对账模式与解冻)。
- `reconcile`：为 `strict_cash` 账户做现金对账，声明本次授权的自有额度与补偿额度；须声明 `--dedicated-account`（专用账号、无并发人工资金写入、无未登记外部负债、全部程序同版）。对账后账户状态不是 `ready`（账实缺口，新增支出冻结）时以 5 退出。
- 写入都先按原命令 ID 重放；之后在 30 秒共享预算内取得与 Worker 相同的邮件/论坛凭据 owner，用 Main 世界唯一的 active 邮件凭据与论坛凭据完成联合身份、干净草稿（以及 strict 模式的现金）观察，再在同一 opaque guard 内提交。因此**必须先停止 Worker**，并启用 `[worker.forum]` 与 `credential_data_key`。
- 输出 `committed`/`replayed` 才算完成；`rolled_back` 为确定回滚；`evidence_unavailable` 表示提交前证据未通过；`outcome_unknown` 表示提交阶段结果未知——保留原命令 ID 与全部参数重新执行，以重放核对，不要换 ID 重试。

凭据与资金命令在连接池建立后，将参数校验、客户端装配与执行错误统一带回连接池关闭路径；结算损失命令在连接前校验执行声明与确认短语，端口读取、提交、序列化和输出错误也统一带回关闭路径。退出前显式关闭连接池。

### 数据密钥环

```bash
auction-cli keys status --strict
auction-cli keys reencrypt --domain equipment                        # 演练，不写库
auction-cli keys reencrypt --domain equipment --apply \
  --actor ops@example --receipt /var/lib/auction/keys/equipment-20261105.json
auction-cli keys status --require-current-equipment                   # 零旧引用并以当前钥逐封复核
```

`status` 报告各域当前/旧 key ID、数据库实际引用的 key ID 与 12 个月保留期。`--strict` 在存在未配置 key 引用或过期未重加密的旧 key 时失败。`--require-current-equipment` 是独立的只读核对，拒绝旧引用，并使用仅含当前钥的密钥环分页认证装备域的所有活动信封，按来源输出复核计数。

`reencrypt` 依次处理 `equipment`、`user_login`、`credential`，也可用 `--domain` 指定。先解密旧信封，用当前钥重新封装并重新开封复核，`--apply` 时才 CAS 写回并追加 `system.data_key_reencrypt` 审计。`mail_diagnostics` 归档维持一次写入。装备域按表和表内主键分页，CAS 核对表、主键、原数据钥标识和 nonce。未更新时重新核对当前行，跳过已退休的登记，认证并发换到目标钥的信封，其他冲突中止。比较钥只重包原材料，登记账本维持原 MAC。

回执格式 `auction-key-reencrypt-receipt-v2` 的 `domains.equipment.sources` 分别记录 `equipment_secrets`、`consignment_registration_secrets`、`consignment_replay_keys` 的 `scanned` 和 `rewritten`，空来源计零。演练和并发跳过的信封不计入 `rewritten`。重封回执、审计和失败信息均隐去密钥标识与信封内容。

旧装备数据钥的在线退休依次要求全域扫描完成、旧引用为零、仅用新钥开封成功和隔离恢复副本验证通过，并遵守历史备份的密钥保管及保留期。执行步骤见[ops/README.md#装备数据密钥轮换](../../ops/README.md#装备数据密钥轮换)。

`--page-size` 每页扫描行数 1–200（默认 200），超出范围是参数错误。`--apply` 必须同时给出 `--receipt` 与 `--actor`，缺任一项是参数错误（退出码 2）。回执路径（绝对路径、父目录禁止 group/other 写入、文件尚不存在）、操作者（1–128 字节、首尾无空白且不含控制字符，与其他写入命令同一规则，带首尾空白或换行的输入会被拒绝）、`SUDO_USER` 与全部目标域的密钥环都在连接数据库之前核对，任一项无效时不改写任何信封。改写中途失败（扫描、解密、写回或 CAS 冲突）时，已提交的改写仍写入 `outcome=partial` 回执，并为完成的域、已有改写的失败域与写回结果未知（`write` 阶段，即使确认的改写数为 0）的失败域追加审计，再以原错误退出。回执或审计本身写不进去时两段原因一起返回。`--apply` 开始改写前屏蔽 SIGHUP/SIGINT/SIGTERM，收到后只提示并继续执行到写出回执（SIGKILL 不可捕获）。通用密钥环配置与保留期约束见[ops/keys/README.md](../../ops/keys/README.md)。

### 恢复后外部核对

命令顺序（发布带期限的 `switch set external_access_paused true` → `recovery external-reconcile --cutoff <RFC3339> --receipt <回执>` 只读演练 → 追加 `--apply --confirm 'APPLY EXTERNAL RECONCILIATION' --actor <操作者> --scan-id <演练回执的 scan_id>` 隔离）与可照抄的完整命令见[ops/deploy/RECOVERY.md#6-外部历史核对与启动](../../ops/deploy/RECOVERY.md#6-外部历史核对与启动)。参数与语义：

- 暂停参数的含义见[运行时开关](#运行时开关)，结果未知时用同一命令 ID 与参数原样重试；扫描上限参数为 `--maximum-pages` 与 `--maximum-forum-threads`。
- 命令要求 Worker 已处于全局暂停；未暂停时 Worker control 返回 `409 not_paused`，请求不发往远端。扫描只读；除显式 `--apply` 的本地隔离外不执行 Send/Take/Return、不标记已读、不写远端。
- 第一阶段枚举 `--cutoff` 之后的 Sent 与 Read Mail 摘要（`--maximum-pages` 每世界上限）并读取最多 `--maximum-forum-threads` 个已发布主题；第二阶段只为列表投影匹配的候选 MID 读取详情。列表标题/收件人是截断投影，只有详情完整收件人、完整标题、发送时间与冻结发送预期（金额、COD、装备 EID；已领取时只按身份）全部一致才形成精确匹配。
- `--apply` 把当前仍为 `pending`/`claimed` 且 fence 未变的精确匹配投递改为 `manual_reconcile`，在同事务追加 `delivery_external_quarantines` 与审计，寄售轮投递被收口时还同事务追加[订单阶段事件](../../docs/contracts/realtime.md#寄售订单阶段事件)；不重发、不领取、不改写资金或结算。同一 MID 在更早一次扫描里已证明另一条投递时，本条不写隔离事实，改按无法唯一归属阻塞（`deliveries.quarantined` 里该项的 `status` 为 `blocked`）。重复扫描或同 `--scan-id` 重放幂等跳过。凭 Sent 匹配隔离的投递目前没有系统出口：Admin“投递队列”拒绝对它们重试或判失败（Sent 里已有匹配的邮件，重试会重复寄出），`settlement confirm-sent` 也不接受，保持人工核对状态并按恢复手册步骤 4 列入清单；无法唯一归属而被阻塞的投递（`external_recovery_unresolved_send`）在游戏内确认确实未寄出后，仍可在“投递队列”对账重试。
- 回执 `auction-external-recovery.v1`（0600、不覆盖）记录扫描完整性（`sent_complete`/`read_mail_complete`/`errors`）、候选/精确/歧义/资产不一致计数、计划与已隔离投递、恢复库缺少的已读入站 MID 及论坛新楼层。扫描不完整、Worker 在扫描期间解除暂停或详情读取失败时，回执如实标记；`未观察到` 不能证明未发送，恢复库缺少的邮件/帖子必须人工核对。
- `apply_outcome`：演练为 `null`；`completed` 表示隔离与阻塞都已提交；`quarantine_unknown` 表示隔离事务返回错误（结果可能未知），阻塞未执行；`block_failed` 表示阻塞事务返回错误（结果可能未知），此前的隔离已提交。两种失败都先写回执（未完成的列表为空）再以错误退出。隔离、阻塞与回执写入的错误都带 `scan_id`：结果未知时用同一 `--scan-id` 与新的 `--receipt` 路径原样重放，已处理项幂等跳过。
- 完成后按核对结果恢复外部访问；隔离只表示“备份后可能已寄出”，不是送达或收款证明；对应义务保持人工核对状态，等待后续版本提供的确认出口，不要直接改数据库。

### 寄售权利补刷

```bash
auction-cli --config-dir /etc/auction consignment refresh-rights
```

读取 Worker 角色的数据库配置，按合同 ID 键集分批（每批 500）遍历全部寄售合同（不受订单读口分页上限约束），对每个合同按当前订单事实补刷买卖双方的权利状态；随后补刷以代管 position 为目标的 `withdraw_held` 权利（position 已是 `handed_over` / `season_ended` / `lost` 而权利仍 active 的，追加 `fulfilled` / `expired` 版本）。只追加状态版本，与续办共用权利锁；已与事实一致的权利不追加，重复执行安全。补刷不发码、不需要挑战码密钥。stdout 输出 JSON 字段 `orders_total`、`contracts_refreshed`、`states_appended`、`position_states_appended`、`complete`；已补刷合同数少于开始时的 `orders_total` 时 `complete=false` 并以非零退出，不静默跳过。何时执行见[ops/README.md#升级](../../ops/README.md#升级)，状态刷新规则见[docs/contracts/database.md#寄售损失受限权利与通知迁移-000137](../../docs/contracts/database.md#寄售损失受限权利与通知迁移-000137)。

### 寄售订单持久行重算

```bash
auction-cli --config-dir /etc/auction consignment refresh-order-heads
```

读取 Worker 角色的数据库配置，按合同 ID 分批遍历全部寄售合同（不经订单读口，不受其分页上限约束），每份合同在各自的事务里按当前订单事实与投影口径重写订单持久行。不追加订单阶段事件、不刷新权利，订单的版本与更新时间不变；与订单阶段写口在同一行上排队，可在服务运行时执行，重复执行安全。stdout 输出 JSON 字段 `contracts_total`（开始时的合同数）、`contracts_refreshed`、`heads_created`、`heads_corrected`、`failed_contract_id`、`complete`。某份合同重算失败（锁等待超时、订单事实不自洽等）时命令在该合同处停下，不跳过它：`failed_contract_id` 为它的 ID、`complete=false`，先输出 JSON 再以非零退出，失败原因只记在日志；原样重跑即可，仍停在同一合同时排查该合同的订单事实。没有失败时 `failed_contract_id` 为 `null`、`complete=true`。何时执行见[ops/README.md#升级](../../ops/README.md#升级)，持久行语义见[docs/contracts/database.md#寄售订单持久行迁移-000156](../../docs/contracts/database.md#寄售订单持久行迁移-000156)。

### 寄售滞留清单

```bash
auction-cli --config-dir /etc/auction consignment stuck-exits
```

读取 Worker 角色的数据库配置，在一个只读快照里按固定的九个统计项（末项为隔离重检未确认 `quarantine_recheck_unconfirmed`）统计寄售状态出口上没有自动出口的存量；不加行锁、不改任何状态，可在服务运行时执行。stdout 输出 JSON：`checks` 按固定顺序列出全部统计项（计数为零的也输出），每项含 `check`（稳定代码）、`total` 与 `groups`（`detail` 分组键与 `count`）；`reservation_gate_clear` 在 `active_reservation_on_closed_listing` 为零时为 `true`。命令只报告、不按计数决定退出码。各统计项的含义、期望值与处理办法见[ops/README.md#寄售滞留清单](../../ops/README.md#寄售滞留清单)。

## 运行时开关

`auction-cli --config-dir /etc/auction switch list` 只读返回数据库时间、七个已知名称的最新事实和 revision（未设置为 0），不证明运行进程已应用。set/clear 直接执行在线命令，不停机、不调用停机时段门禁、不隐式迁移，也不要求先停止 Worker。开关闭集、取值、消费角色与刷新语义见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)，操作步骤与核对指标见[ops/README.md#运行时开关](../../ops/README.md#运行时开关)。

```bash
auction-cli --config-dir /etc/auction switch set readiness_audit_failure_mode classified \
  --command-id <稳定非零UUID> --expected-revision <list中的版本> \
  --expires-at 2026-12-01T00:00:00Z --actor <操作者说明> --reason <非敏感原因>
auction-cli --config-dir /etc/auction switch clear readiness_audit_failure_mode \
  --command-id <新的稳定UUID> --expected-revision <list中的版本> \
  --actor <操作者说明> --reason <非敏感原因>
```

`--reason` 在参数层校验为 1–1024 字节单行文本。set 的绝对 RFC3339 到期与 `--no-expiry` 必须二选一；期限最多六位小数、不接受闰秒，与 PostgreSQL 微秒精度一致。clear 不删除历史，只追加事实并回落各进程启动时的 TOML 基线；修改文件基线仍按原部署流程执行。只允许在线收紧的开关（`metrics_reject_forwarded_requests`）在命令校验层拒绝放宽。名称不在闭集时错误列出全部可用名称；各参数的取值与约束见 `auction-cli switch set --help`。

命令返回 `status=database_accepted` 和固定 `accepted`，含义是“数据库已接受”。同 ID 同参重放原结果，即使已经过期或已有新命令也不续期、不覆盖。异参、旧 revision 被拒绝；重新读取后，新的意图使用新 ID。提交结果未知时必须使用原 ID 和全部原参数原样重试，不能换 ID 重发。`--actor` 当前仍是操作者声明，CLI 审计来源在 metadata 中标明 executor/entrypoint。

成功退出 0；clap 参数错误退出 2；switch 子命令的配置加载、连接、读取、校验、版本冲突及结果未知均归业务运维命令退出 5，不使用 service 的退出码 4，也不触发停机。

## SLI 汇总开关

Worker 专用 bool `metrics_sli_snapshot_enabled` 沿用上节的 set/clear 规则，TOML 基线为 common 的 `metrics.sli_snapshot_enabled`（默认 false）；关闭汇总应明确 set false，clear 只回到当前基线。启用、查看与回退见[ops/README.md#sli-基线与容量观察](../../ops/README.md#sli-基线与容量观察)。

## 数据库连接用途

CLI 始终显式选择维护用途，读取 Worker 敏感目标不代表使用 Worker 服务档；池档位、超时与预算规则由[ops/config/README.md#数据库连接分档](../../ops/config/README.md#数据库连接分档)拥有。

入口与 `application_name`：

- `db status`：`auction-cli-status`。
- `db migrate`、`db grants`、`service start/restart` 迁移、`fresh-schema` 重建后的迁移：`auction-cli-migrate`（连接使用 `--owner-secrets` 的迁移 owner，不是服务账号）。
- `db preflight` / `inventory`（含 `asset-reports`、`report-solvency`、`inspect-consistency`） / `retention-dry-run` / `retention-purge`：`auction-cli-preflight` / `auction-cli-inventory` / `auction-cli-retention-dry-run` / `auction-cli-retention-purge`。
- `backup create` / `scheduled` 的前后 SQL 核对：`auction-cli-backup-check`；外部 `pg_dump`：`auction-cli-backup`。
- `backup restore` 的前后核对及外部 `pg_restore`：`auction-cli-restore`（同样使用迁移 owner）；预检池先关闭，才执行外部恢复，之后另建核对池。
- `db create` / `rebuild` 的维护库直连：`auction-cli-create` / `auction-cli-rebuild`；建库后置目标库验证复用 `create` 用途。
- `deploy` / `rollback` 的数据库版本与兼容后缀只读门禁：`auction-cli-deploy`。
- 凭据、论坛、邮件、资金、结算、PM、告警报告、密钥环、寄售权利补刷和开关运维：`auction-cli-operations`。
- 停机窗口 inspect：`auction-cli-service-check`。
- `backup verify` / `pg_restore --list` 只读 archive，不连接数据库。

源码同时借出峰值通常为一个池连接；建库为维护库与目标验证直连共 2，重建 `fresh-schema` 为 guard 与迁移连接共 2，备份为 SQL 核对池与 `pg_dump` 会话重叠。`funds open-record-only`/`reconcile` 另长期持有邮件与论坛 owner 共 2 个再加一个普通事务，代码借出峰值为 3，默认 4 尚有 1 个余量，未发现超过默认 4 的路径。物理会话保守上限另看空闲池：备份/重建可能达到池上限 4 再加独立会话 1，该额外会话由 `external_reserved_connections` 预算覆盖，不能声称总数硬限 4。

`config_dir::check`（命令 `config check`）输出 `database_budget` 表，汇总三角色实际上限、长期预留、CLI 并行和外部预留，并输出 `mode`（`legacy`/`enforced`）与 `over_budget`；`enforced` 超预算失败，`legacy` 不拦截但 `over_budget` 仍如实为 true。`config show` 仅增加非敏感配置投影；预算不连接数据库或核实 reserve，字段和启用/回退顺序见[ops/config/README.md#数据库连接分档](../../ops/config/README.md#数据库连接分档)。

## 停止预算

排空配置和外层预算见[ops/config/README.md#排空与停止预算](../../ops/config/README.md#排空与停止预算)。systemctl 停止前只读取指定的 `TimeoutStopUSec` 属性，拒绝无限或无法解析的时长；不会把客户端超时视为 unit 已停止。
