---
name: auction-local-rebuild
description: 更新 Auction 本地隔离环境的 Public/Admin：冻结源码、隔离 worktree 受控构建、恢复点、迁移（含 checksum 失配时的保数据重建）、切换、验收与记录
---

# 适用范围

用户要求把 Auction 本地隔离环境（`<本地环境根>`）更新到某个源码版本时使用。只处理本地环境，不授权云端部署、数据刷新、浏览器业务测试或任何外部调用；这些需要用户另行明确要求。

权威规则以仓库为准：`AGENTS.md`、`ops/README.md`、`ops/deploy/RECOVERY.md` 与 `apps/auction-cli/src/cli/{mod.rs,database.rs}`（命令与参数）。本技能只记录环境事实、可复用工具和踩过的坑。占位符的含义见 `ops/skills/README.md`。

# 环境事实

- 环境说明与历次记录在 `<本地环境根>/README.md`：“当前状态”段是最新部署记录（上一轮改名为“上一状态”），另有“升级记录”与“当前 schema”行。`<云端配置副本>` 只供线上演练使用，不能用于本地启动，也不得读取其中的 Cookie、`.keyenv` 等秘密。
- 数据库：PostgreSQL 18，只用 `<本地 PG>/<本地库>`，由 `scripts/pg-local.sh status|start|stop` 控制；机器重启后集群是停的，先 `start`。不连接系统 5432，不用未显式指定目标的 psql。
- 应用：`scripts/app-local.sh check|start|stop|restart|status`。`start` 依次启动 Worker → Admin → Public（`stop` 相反），启动前做隔离检查（数据库目标、严格配置检查、外部集成与排期关闭），不隐式迁移。
- **Worker 默认保持停止**：库里有活动寄售挂单而本地关闭 MoogleMail 时，Worker 一启动就会访问外部装备页。只启动 Admin 与 Public 时，在 `<本地环境根>` 下加载脚本的函数段再调用 `start_one`；进程替换下脚本按 `BASH_SOURCE` 推出的根目录不对，加载后要重设路径变量。脚本带 `set -euo pipefail`，`start_one` 失败会直接 `exit`，所以把这段放进脚本或 `bash -c` 里运行，不要在交互 shell 里 source：

  ```bash
  source <(sed '/^case "\${1:-}" in/,$d' scripts/app-local.sh)
  ROOT=<本地环境根>; CFG="$ROOT/config"; BIN="$ROOT/bin"; LOG="$ROOT/logs"; STATE="$ROOT/state"
  CLI="$BIN/auction-cli"; WORKER_SOCKET="$ROOT/run/worker/control.sock"
  isolation_check
  start_one admin admin.toml auction-admin-api "$ADMIN_PORT"
  start_one public public.toml auction-public-api "$PUBLIC_PORT"
  ```

- 入口：Public `<Public 端口>`、Admin `<Admin 端口>`，应用只监听回环；Admin 每次启动都撤销旧会话。PID 在 `state/{admin,public}.pid`，日志在 `logs/{public-api,admin-api}.log`。局域网 `<局域网地址>` 入口与本机监控由用户级 unit（Caddy、Prometheus 与两个 exporter）提供，配置在 `<本地环境根>/monitoring/`；该目录缺失时这些 unit 持续重启、只有回环入口可用，不属于重建范围。
- 四个程序都安装为 0755（`app-local.sh` 的隔离检查要求 Worker 可执行）。论坛、MoogleMail 等外部功能保持关闭，不得导入 Cookie 或开启外部功能。
- 迁移 owner 凭据 `<本地环境根>/config/owner/postgres.toml`、维护账号凭据 `<本地环境根>/config/maintenance/postgres.toml` 只按路径传给 CLI，不读取内容。CLI 要求凭据路径是绝对且不经符号链接的规范路径，相对路径在连接前就被拒绝（`sensitive TOML path is invalid`）；manifest、`--output`、`--receipt` 等文件参数也一律写绝对路径。`db migrate`、`db rebuild`、`backup restore` 都带 `--no-systemd` 与 `--state-dir <本地环境根>/state/deployment`，迁移回执为 `guard=unmanaged`。不得手工创建 `owner.lock`、执行迁移 SQL 或伪造迁移账本。

# 可复用工具链

每轮新建 `<本地环境根>/backups/local-rebuild-<UTC 时间戳>/`，从最近一轮目录复制下列脚本，先改掉其中的提交号、轮次目录与预期变化等硬编码再用：

| 脚本 | 作用 |
| --- | --- |
| `freeze_source.py <仓库> <提交> <本轮目录>` | 冻结目标提交，与 `<本轮目录>/worktree` 逐文件核对，输出 `source-freeze.json`、`source-file-sha256.json` 与 `source.tar` |
| `collect_artifacts.sh` | 把 worktree 的四个程序、两端 `PAYLOAD-SHA256` 与 `WEB-BUILD-INFO`、构建信息归档到 `artifacts/embedded/` 并写 `SHA256SUMS`；只适用于调试预览构型（从 `target/debug/` 取程序、写死构型与 feature），发布候选直接用 `target/dist/artifacts/embedded/` |
| `install_and_start.sh` | 校验 `SHA256SUMS`、保留旧程序副本、原子安装四个程序（0755），只启动 Admin 与 Public |
| `db_snapshot.py <输出文件>`、`compare_snapshot.py <前> <后> <输出>` | 迁移前后的只读快照（SQLx checksum、表与列、行数、业务行摘要）及差异归类；连接目标写死在脚本里 |
| `verify.py <本轮目录>` | 隔离检查、严格配置检查、进程身份、readiness、两端 HTTP 资源摘要、增量日志、配置摘要与数据库状态 |
| `scratch_setup*.sh`、`transfer_data.sh`、`compare_dbs.py` | 只在迁移 checksum 失配时使用：临时集群、data-only 装载与逐表比对（见第 5 节） |

每轮必须按现场重新确定：schema 前后版本（旧 CLI `db status` 的 `latest_version`、候选 CLI 的 `expected_version`）与快照的预期变化表集合，不沿用上一轮的值。

# 流程

## 1. 定位与冻结

1. 读仓库 `AGENTS.md` 与 `<本地环境根>/README.md`；用 `scripts/app-local.sh status`、`scripts/pg-local.sh status` 核对 Public/Admin/PG 的真实状态。
2. 原服务保持运行。先记录配置摘要与权限、运行中程序的摘要、当前 schema 与迁移 checksum。
3. 确定目标提交（通常是与 `origin/main` 同步的 `main` HEAD）。`git status --short` 不干净时，只冻结目标提交，现场改动不纳入制品，记入 `live_source_differences`。
4. `git worktree add --detach <本轮目录>/worktree <commit>`，在 worktree 里 `mise trust`，再运行 `freeze_source.py` 逐文件证明内容一致。

## 2. 隔离构建

其他会话经常同时编辑主仓库，所以总在 detached worktree 里构建；cargo target 不放 `/tmp`。按环境当前形态选构型（看 README“当前状态”的标题与回执名）：

- **寄售调试预览**（回执 `state/CONSIGNMENT-PREVIEW-<时间戳>.json`）：约 5 分钟，产物在 `target/debug/` 与 `target/web/{public,admin}/`，只供本机预览。

  ```bash
  mise run web-prepare && mise run web-build
  export AUCTION_WEB_STACK=solid AUCTION_BUILD_ID=$(bash ci/release/release.sh web-build-id public)
  cargo build --locked -p auction-public-api -p auction-admin-api -p auction-worker -p auction-cli \
    --features 'auction-public-api/web-embed,auction-admin-api/web-embed,auction-public-api/consignment-dev-preview,auction-admin-api/consignment-dev-preview,auction-worker/consignment-dev-preview,auction-cli/consignment-dev-preview,rust-embed/debug-embed'
  ```

- **发布候选**（回执 `state/DEPLOYMENT-<时间戳>.json`）：`mise run web-prepare && CARGO_BUILD_JOBS=2 mise run verify && CARGO_BUILD_JOBS=2 mise run release-check`。release profile 约 15 分钟，全程约 25–35 分钟；Fat LTO 内存占用大，不要提高并发。产物是 `target/dist/artifacts/embedded/` 与 `target/dist/package/auction-rust-<版本>-<短提交>-candidate.tar.gz`，核对 `release package 检查通过` 行中的 commit、`state=clean` 与指纹。worktree 会把部分文件权限规范成 0664，构建指纹因此与冻结值不同，以 worktree 的构建指纹为准核对安装；冻结提交的 `mise.lock` 与本机已装版本不一致时，先在 worktree 里 `mise install`。live 工作树在构建期间被改动时，`release.sh` 会以“发布构建信息与当前构建输入不一致”失败；这是设计行为，保留失败证据到本轮 `failed-build/`，不要绕过。

本地构建的程序与包只用于本地环境。线上部署只接受 GitHub Release 资产（见 `auction-production-deploy`），不要把本地包带上线。

## 3. 迁移检查

先比对迁移目录 `git diff --stat <已装提交> <目标提交> -- migrations/postgres`，再用候选 CLI `db status`：

- 只有新增迁移：按第 4 节常规切换。
- 已应用迁移的文本被改过（未发布迁移就地收敛，候选 CLI 报 `migration history is not a complete, successful, checksum-verified prefix`）：不得改写账本或给 SQLx 打补丁，按第 5 节保数据重建。

## 4. 常规切换

1. 用候选 CLI 跑严格配置预检：`<候选>/auction-cli --config-dir config config check --strict`，通过后才停止旧服务（`scripts/app-local.sh stop`）。
2. 有待执行迁移时，在停服务后、安装与迁移前完成只读保护：
   - 用匹配当前 schema 的**旧 CLI** `backup create --database <本地库> --output …` 建立恢复点，再用新、旧 CLI 各 `backup verify --database … --manifest …` 一次；
   - 核对目标库精确为 `<本地 PG>/<本地库>`、全部角色已停止且没有其他数据库会话；
   - 运行 `db_snapshot.py` 记录迁移前快照。
3. 安装四个程序（0755）。有待执行迁移时用刚安装的 CLI 执行 `db migrate --owner-secrets <本地环境根>/config/owner/postgres.toml --no-systemd --state-dir <本地环境根>/state/deployment`，回执应为 `guard=unmanaged`；再取迁移后快照，SQLx checksum、表集合、行数与既有字段摘要只允许出现本轮预期的变化，新增的可空列不算改写既有数据。
4. 只启动 Admin 与 Public（见“环境事实”）。

## 5. 迁移 checksum 失配时的保数据重建

退回旧基线重新迁移会丢掉基线之后的本地数据，用下面的做法可以全部保留。临时集群一律放 `/tmp` 内存盘、只监听回环，用完即删：

1. 停全部角色，确认没有其他会话，用旧 CLI 建立恢复点 R0，新旧 CLI 都 `backup verify`。
2. 临时集群 A：用“迁移文本与库内账本一致”的旧提交构建一份 CLI，`backup restore` R0 后正式 `db migrate` 到新旧文本重新一致的版本。
3. 临时集群 B：候选 CLI 对空库正式 `db migrate` 到 head，得到真实账本。
4. 以集群超级用户把 A 的数据 data-only 装进 B：`pg_dump --data-only` 排除 `_sqlx_migrations` 与 `schema_migration_compatibility`；B 里先在 `session_replication_role = replica` 下 `TRUNCATE` 其余用户表，再 `pg_restore --data-only --disable-triggers --single-transaction --exit-on-error`。
5. 逐表行数与 md5、序列、账本、兼容登记与 schema 核对 A 与 B；CHECK 约束的括号写法差异是 pg_dump 往返的正常规范化，循环外键警告是 data-only 转储的预期输出。
6. 候选 CLI 对 B `backup create` 得到重建归档 M；再起一个 owner 角色名与本环境相同的临时集群，用第 7 步的正式命令完整预演，并与 B 比对。
7. 本环境只执行正式命令：确认服务全停、数据自 R0 起未变，然后依次执行下面两条（manifest 用绝对路径），恢复回执须 `runtime_privileges_applied=true`；再核对运行账号对全部表有 SELECT → `ANALYZE` → `db inspect-consistency` → 安装并只启动 Admin 与 Public。

   ```bash
   <候选>/auction-cli --config-dir config db rebuild --database <本地库> \
     --maintenance-secrets <本地环境根>/config/maintenance/postgres.toml --owner-secrets <本地环境根>/config/owner/postgres.toml \
     --mode empty-for-restore --backup-manifest <R0 manifest> \
     --execute --confirm "REBUILD <本地库>" --receipt <本轮目录>/rebuild-receipt.json \
     --no-systemd --state-dir <本地环境根>/state/deployment
   <候选>/auction-cli --config-dir config backup restore --manifest <M manifest> --database <本地库> \
     --owner-secrets <本地环境根>/config/owner/postgres.toml --receipt <本轮目录>/restore-receipt.json \
     --no-systemd --state-dir <本地环境根>/state/deployment
   ```
8. 迁移 `000163` 之前的授权函数不重放函数级 ACL：用早于它的 CLI 或备份恢复时，恢复库与迁移库的函数 ACL 差异属预期，迁到 `000163` 后消失。

## 6. 验收与记录

1. `verify.py`：实际进程身份与程序摘要、readiness、全部 HTTP 资源摘要、启动后的增量日志（允许 sqlx 慢查询与心跳 WARN）、配置内容与权限、schema 与一致性巡检。
2. 回执写入 `state/CONSIGNMENT-PREVIEW-<时间戳>.json` 或 `state/DEPLOYMENT-<时间戳>.json`；更新 README 的“当前状态”“升级记录”与“当前 schema”，写明提交、构型、迁移区间、恢复点及其 SHA-256、两端 payload 摘要与未纳入的现场改动；在 `<本地环境根>/ROUND-NOTES.md` 顶部追加本轮摘要。
3. 本轮目录写 `ROUND-NOTES.md`，保留制品副本（`artifacts/embedded/`、BUILD-INFO、SHA-256）、构建日志（或其收口摘要）与各项回执。
4. 确认归档完整后删除 worktree（`git worktree remove --force`；连同构建缓存可达数 G）与临时集群。
5. 最终向用户报告：访问地址、各项检查结果、schema 变化、隔离状态、回执与 README 条目位置，以及未执行的验证（浏览器业务流、Worker、外部调用等）。

# 回退

迁移只向前。迁移后不能直接换回旧 schema 的程序。需要恢复时，先停止全部本地角色，再用本轮恢复点和旧程序整套恢复（`ops/deploy/RECOVERY.md`）。同名库重置只经 `auction-cli db rebuild --mode empty-for-restore`，不得手写 `DROP DATABASE`。
