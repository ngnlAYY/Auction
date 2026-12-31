# 运维手册

[docs/README.md](../docs/README.md) · [ops/config/README.md](config/README.md) · [ops/keys/README.md](keys/README.md) · [ops/deploy/RECOVERY.md](deploy/RECOVERY.md) · [ops/skills/README.md](skills/README.md) · [apps/auction-cli/README.md](../apps/auction-cli/README.md) · [docs/architecture.md](../docs/architecture.md)

本手册覆盖生产部署、启停编排、升级、反向代理、监控与日常运维。常规运维通过 `auction-cli` 或 systemd 完成；普通服务启动从不隐式迁移、备份或删库。合并部署的首次设置在网页明确确认后，可由 `auction-server` 初始化预先建立的专用空库。

## 部署形态

| 形态 | 组成 | 适用 |
| --- | --- | --- |
| 分体部署 | Worker、Admin、Public 三个 systemd unit，`auction-stack.service` 调用 `auction-cli service` 按序编排 | 需要单独重启角色、细粒度资源限制或日后拆分主机 |
| 合并部署 | 一个 `auction-server.service`，以子进程运行三个角色 | 单主机、小规模、最少运维对象 |

两种形态共用同一配置布局与同一个 `auction-cli`，但不能同时用于同一套配置。

发布包 `auction-rust-<版本>-<提交前 12 位>[-single].tar.gz` 含 `bin/`、`docs/`（含 `WEB-{PUBLIC,ADMIN}-{SHA256,MANIFEST.v1}`）、`systemd/`、`caddy/`、`config/examples/` 与 `retention-policy.v2.json`；正式双端 Solid 发布包（`>= 0.1.9`）另含页面导出树 `web-assets/{public,admin}/` 与页面技术栈凭据 `docs/WEB-STACK.v1`；分体包另含 `tmpfiles/`，合并包另含首次设置代理示例。敏感模板以 `secrets.toml.example` 等命名，须复制为配置引用的实际文件名；用包内 `SHA256SUMS` 校验解压文件。两种包均含定时备份与 WAL 模板，仅由用户按[ops/deploy/RECOVERY.md](deploy/RECOVERY.md)单独启用；`docs/` 的 `MIGRATION-DRILL.md` 与回执模板用于含迁移部署，`WEB-SWITCH-DRILL.md` 是页面栈冷回切演练的浏览器步骤与人工签收清单（见[页面栈冷回切演练](deploy/WEB-SWITCH-DRILL.md)）。异机副本还须主机 `age`、离线密钥与 R2 配置，见[异机副本前置准备](deploy/RECOVERY.md#异机副本前置准备)。

## 目录与账号

| 路径 | 内容 | 建议属主与权限 |
| --- | --- | --- |
| `/opt/auction/bin/` | 程序（root 与 postgres 都会执行其中的 `auction-cli`） | 目录与程序 root:root 0755，`/opt`、`/opt/auction` 等各级父目录同样归 root 且禁止他人写入；三角色 unit 的运行账号还须能逐级进入安装目录并执行各自的程序（0700 的目录或缺执行位的程序会让替换后的启动失败），执行部署的账号须能执行其中的 `auction-cli`（`deploy` 停机后用它校验停机备份）；`deploy`/`rollback` 停机前核对，不符即拒绝、不自动修补 |
| `/etc/auction/` | 配置目录：`public.toml`、`admin.toml`、`worker.toml`、`common.toml` | 目录 root:auction 0750；文件 root:auction 0640 |
| `/etc/auction/secrets.toml` | 敏感配置 | auction:auction 0600 |
| `/etc/auction/runtime/admin.toml` | runtime 配置（Admin 写入） | 目录 auction:auction 0750；文件 auction:auction **0640** |
| `/etc/auction/maintenance/postgres.toml` | 集群 `postgres` 库维护凭据（可选，仅 `db create/rebuild`） | root 0600 |
| `/etc/auction/owner/postgres.toml` | 迁移 owner 凭据（`db create/migrate/rebuild`、`backup restore`、`service start/restart`）；常驻角色不得引用 | root 0600 |
| `/run/hv-auction/` | Public/Admin 的 Unix socket 与实例锁（tmpfiles 预建） | auction:auction 0750 |
| `/run/hv-auction/worker/` | Worker control socket（Worker unit 的 `RuntimeDirectory`） | auction，0750 |
| `/var/lib/auction/` | 各账号可写数据的公共父目录 | root:root 0755；运行账号不得拥有或写入它，否则能把其下 root 的部署状态目录整体改名替换。各账号的数据放在下列自有子目录 |
| `/var/lib/auction/deployment/` | 部署状态目录（`--state-dir`）：部署控制锁、回执 `receipts/` 与回滚记录 `rollback/`（后者每次 deploy/rollback 增加一份程序副本，见[升级](#升级)的容量说明） | root 0700（`auction-stack.service` 的 `StateDirectory=` 或 CLI 创建）；它与各级父目录都必须归 root 且禁止 group/other 写入，`service`、`deploy`、`rollback` 与停机维护命令取锁前核对，不符即拒绝、不自动修补 |
| `/var/lib/auction/` 下运行账号的子目录 | 邮件诊断归档 `mail-diagnostics/`、定时备份状态 `backup/`、恢复演练回执 `restore-drills/` 等 | 预建为 auction:auction 0700；WAL 暂存 `wal-staging/` 为 postgres:auction 2770，见[启用顺序](deploy/RECOVERY.md#启用顺序) |

```bash
install -d -o root -g root -m 0755 /var/lib/auction
useradd --system --home-dir /var/lib/auction --shell /usr/sbin/nologin auction
groupadd --system auction-worker-control
usermod -aG auction-worker-control auction
```

以上是分体部署的布局。合并部署的 `auction-server` 以运行账号在 `/var/lib/auction` 下自行建立配置目录与同级运行目录（见[合并部署](#合并部署)），该形态下 `/var/lib/auction` 归运行账号；它不使用 `auction-cli` 的部署状态目录，同一主机不要混用两种形态。它的 WAL 暂存目录须放在 `/var/lib/auction` 之外，见[合并部署的 WAL 路径](deploy/RECOVERY.md#合并部署的-wal-路径)。

`auction-cli config check --strict` 检查配置目录与普通配置文件不能被 group/other 写入、敏感文件只能 owner 访问，common 与敏感文件所在目录必须是非符号链接目录且不被 group/other 写入；runtime 文件在 loader 阶段就必须恰好 0640 且父目录禁止他人写入。`service start/restart` 还会核对 runtime 文件与父目录归 Admin unit 的固定 `User` 所有。

> 生产 `/etc` 对服务只读（`ProtectSystem=strict`），邮件诊断归档默认目录不可写。请在 `worker.toml` 把 `[worker.mooglemail.diagnostics] directory` 设为 `/var/lib/auction/mail-diagnostics` 这类可写的私有目录，并预建为 auction:auction 0700（`/var/lib/auction` 归 root，Worker 不能在其下新建目录）；runtime 配置不接管此路径。

## 首次部署

### 分体部署

1. **安装程序**：以 root 解压发布包，用 `install -o root -g root -m 0755` 把 `bin/*` 安装到 `/opt/auction/bin/`（不要改归服务账号）；按上文建立 `auction` 账号与 `auction-worker-control` 组。
2. **准备数据库账号与数据库**（PostgreSQL 18）：迁移 owner 与服务运行账号必须分离，数据库 owner 是迁移 owner。

   ```sql
   CREATE ROLE auction_owner LOGIN PASSWORD '<owner 密码>';      -- 迁移 owner，持有 DDL
   CREATE ROLE auction_runtime LOGIN PASSWORD '<运行密码>';      -- 服务账号，迁移 081 授予只读+显式写入面
   ```

   手工 `CREATE DATABASE auction OWNER auction_owner`，或先写好配置再用维护凭据与 owner 凭据创建缺失的库（`db create` 不创建角色、不迁移）：

   ```bash
   auction-cli --config-dir /etc/auction db create --database auction \
     --maintenance-secrets /etc/auction/maintenance/postgres.toml \
     --owner-secrets /etc/auction/owner/postgres.toml
   ```

   三角色 `secrets.toml` 的 `[database].username` 填 `auction_runtime`，`common.toml` 的 `[database_roles] owner = "auction_owner"`。首次设置向导会试连数据库，须预先建好库与两个角色；向导写入的敏感文件只含运行账号，随后手工补 owner 凭据。合并部署初始化空库必须提供 `--owner-secrets`。模板见[ops/config/examples/secrets/postgres-owner.toml](config/examples/secrets/postgres-owner.toml)。
3. **生成配置**，二选一：
   - 向导：先 `install -d -o auction -g auction -m 0700 /var/lib/auction/setup`（`/var/lib/auction` 本身保持 root:root 0755），再运行 `sudo -u auction /opt/auction/bin/auction-admin-api setup --output-dir /var/lib/auction/setup/new-config --control-group auction-worker-control`（目录须尚不存在）。从 stderr 取得设置地址与一次性令牌，经 SSH 隧道（`ssh -L 8091:127.0.0.1:8091 <主机>`）完成表单，然后把目录内容移入 `/etc/auction/` 并调整属主与权限。
   - 手工：以[ops/config/examples](config/examples)为模板编写，字段说明见[ops/config/README.md](config/README.md)。
4. **补齐关键配置**：`secrets.toml` 的 `[database]`、`admin_actor`/`admin_secret`、四组独立数据密钥（`equipment`、`user_login`、`credential`、`mail_diagnostics`，各 `openssl rand -base64 32`；启用寄售时另配独立处置证明签名密钥 `consignment_proof_signing_key_id`/`consignment_proof_signing_key`）；`worker.toml [worker.control] enabled = true` 且 `allowed_peer_uids` 含 Admin UID 与 **0**；Public `[http_security]` 与 Admin runtime `[security]` 的 `allowed_origins`、`cookie_secure = true`，代理在本机时 `trusted_proxy_cidrs = ["127.0.0.1/32"]`；每个 Public 实例使用唯一的 `realtime.consumer_key`。
5. **安装运行时目录与 unit**（在解压后的发布包根目录执行）：

   ```bash
   install -m 0644 tmpfiles/hv-auction.conf.example /etc/tmpfiles.d/hv-auction.conf
   systemd-tmpfiles --create /etc/tmpfiles.d/hv-auction.conf
   for unit in auction-worker auction-admin-api auction-public-api auction-stack; do
     install -m 0644 systemd/$unit.service.example /etc/systemd/system/$unit.service
   done
   systemctl daemon-reload
   systemctl enable auction-stack.service     # 不要单独 enable 三个角色 unit
   ```

6. **检查并启动**：`auction-cli --config-dir /etc/auction config check --strict`；`systemctl start auction-stack.service`（等价于 `service start`：预检 → 迁移 → 按序启动并等待就绪），用 `service status` 确认三个角色均 ready。
7. **反代与凭据**：配置反向代理并登录 Admin；在“Cookie 池”或 `auction-cli credential import` 录入 MoogleMail 与论坛 Cookie，在 `worker.toml` 启用对应功能后 `service restart`。

### 合并部署

1. 安装 `auction-server` 与 `auction-cli`，建立 `auction` 账号，预先建立专用的**空**数据库与应用角色。
2. 安装[ops/deploy/systemd/auction-server.service.example](deploy/systemd/auction-server.service.example)为 `/etc/systemd/system/auction-server.service`（配置目录 `/var/lib/auction/config`，运行目录 `/var/lib/auction/.config.server`），`systemctl enable --now auction-server`。
3. 配置目录不存在时进入首次设置：准备 owner 凭据 `/var/lib/auction/owner/postgres.toml` 并通过 `--owner-secrets` 传入；在 `journalctl -u auction-server` 取得令牌，经 SSH 隧道访问 `http://127.0.0.1:8091/setup`。核对确认框所列数据库的主机、端口和库名后保存，修改其中任一项须重新勾选。无法使用隧道时可临时用[ops/deploy/caddy/setup.Caddyfile.example](deploy/caddy/setup.Caddyfile.example)反代并加 `--allow-remote-setup --setup-origin https://<域名> --setup-proxy-ip 127.0.0.1`，完成后立即删除。

监管进程重读配置与迁移 owner 凭据后，须核对两者的实际连接目标都与网页确认一致才初始化。若目标不一致，初始化在写库前停止。核对已发布配置和 owner 凭据后走受控恢复。初始化失败或结果未知时服务不会自动重试（unit 为 `Restart=no`）：保留配置与数据库现场，核对后用 `auction-cli db` 系列命令恢复。合并部署是单一故障域：三个子进程任一退出都会停止其余角色，需要人工核对后恢复。

## 端口与套接字

| 端点 | 默认 | 说明 |
| --- | --- | --- |
| Public HTTP | `127.0.0.1:8090` | `public.toml [listener]`；可改 Unix socket（`/run/hv-auction/`）。Caddy 上游默认该地址 |
| Admin HTTP | `127.0.0.1:8091` | `admin.toml`/runtime `[listener]`；首次设置也临时使用 8091 |
| Worker control | `/run/hv-auction/worker/control.sock` | Unix socket，peer UID/GID allowlist；运行目录同放 `.worker-control.lock` 实例锁；路径与方法见[docs/contracts/routes.md#worker-controlunix-socket](../docs/contracts/routes.md#worker-controlunix-socket) |
| Public/Admin Unix socket | `/run/hv-auction/`（`mode = "unix"` 时） | tmpfiles 预建 `auction:auction 0750`；listener 同目录放 `.public-api-listener.lock` / `.admin-api-listener.lock` 实例锁 |
| 角色指标出口（可选） | `127.0.0.1:19100/19101/19102` | 仅 `metrics.enabled` 且填写 address 时监听；示例值，可改但不可重复 |
| PostgreSQL | `127.0.0.1:5432` | 只监听本机或 Unix socket，见[ops/postgres/README.md](postgres/README.md) |
| Caddy | `80/443` | 唯一对公网端口；`/metrics` 固定 404 |
| Prometheus / node / postgres exporter | `127.0.0.1:9090/9100/9187` | 仅本机；经 SSH 隧道查看 |

`ss -ltnp` 应只看到上表预期端口；出现 `0.0.0.0`/`::` 的 8090/8091、19100–19102、5432、9090、9100、9187 都要按[防火墙与端口](hardening.md#防火墙与端口)处理。

## systemd 服务与顺序控制

| unit | 说明 |
| --- | --- |
| `auction-worker.service` | `Restart=on-failure`；`RuntimeDirectory=hv-auction/worker` 管理 control socket 目录；`ReadWritePaths` 含 `/var/lib/auction`，实际只能写其下归运行账号的子目录 |
| `auction-admin-api.service` | `Wants=`/`After=` Worker；附加组 `auction-worker-control` 以访问 control socket；可写 `/etc/auction/runtime` |
| `auction-public-api.service` | `Wants=`/`After=` Worker 与 Admin |
| `auction-stack.service` | oneshot、`RemainAfterExit`，以 root 执行 `auction-cli service start/stop`；开机按序拉起 |
| `auction-server.service` | 合并部署专用；`KillMode=mixed`、`TimeoutStopSec=225s`、`Restart=no` |

Public/Admin unit 保持 `TimeoutStopSec=45s`，Worker 为 `120s`，stack 为 `330s`。外层上限按“普通 + 关键段 + tracing 上限 + 余量”计算：普通预算默认 10 秒，Worker 关键段默认 60 秒，tracing 上限 30 秒，supervisor 默认 195 秒；提高应用预算须同步提高 unit 上限，详见[排空与停止预算](config/README.md#排空与停止预算)。

**故障域隔离**：Public/Admin 对 Worker（Public 还对 Admin）只用 `Wants=` 与 `After=`，不用 `Requires=`。Worker 退出并重启时 Public 与 Admin 继续响应，依赖 Worker 的操作可能暂时失败，恢复后不重放外部写入；readiness 编排由 `auction-cli service` 负责。Worker 停止时取消尚未登记交接的准备期工作并保留持久 claim：delivery、PM 与 compose discard 在持久围栏前登记，关闭先赢时不发起围栏；已登记交接与关键段共享一次 60 秒截止，之后普通收口最多 10 秒，仅在既有结果端口确认提交后 complete。`deploy/rollback` 停机前执行在途发送门禁；直接 systemd 停止仍可能耗尽预算，届时按人工对账或只读证明处理，绝不自动重发。

**为什么用 `auction-cli service` 编排**：systemd 的 `After=` 只保证进程已启动，不保证就绪；`service` 在每个角色启动后等待 readiness 才启动下一个，并在启动前执行严格配置检查与迁移，详见[分体部署编排](../apps/auction-cli/README.md#分体部署编排)。

```bash
auction-cli --config-dir /etc/auction service status     # 状态与 readiness（未全部就绪时退出码 4）
auction-cli --config-dir /etc/auction service restart \
  --owner-secrets /etc/auction/owner/postgres.toml        # 预检 → 时段门禁 → 反序停止 → 迁移 → 顺序启动
auction-cli --config-dir /etc/auction service stop       # 时段门禁 → 按 Public → Admin → Worker 停止
```

三个角色 unit 的 `Wants=`/`After=` 不提供应用 readiness 编排；整体重启用 `service restart`。Worker 在凭据所有权失效、control 停止等运行时故障时非零退出并由 `Restart=on-failure` 拉起。迁移、建库、重建与恢复要求三个 unit 全部停止，见[停机门禁](../apps/auction-cli/README.md#停机门禁)。

### 停机时段保护

`service stop/restart` 在停机前只读检查数据库，Final 场次或有效截止落在保护窗口内的在拍 lot（含已过截止仍为 live）会被拒绝并以 4 退出，数据库不可达同样默认拒绝，`start` 不受影响；判定、输出与 `--force --reason` 例外语义见[停机时段门禁](../apps/auction-cli/README.md#停机时段门禁)。保护窗口 `--protection-window-minutes`（默认 60）须按[停机时长与窗口](deploy/MIGRATION-DRILL.md#停机时长与窗口)设为实测停机时长的 3 倍；原因不可含秘密或玩家信息。只读快照不冻结状态：直接 systemctl 停止、合并部署停机、自动更新重启、关机与断电都可能绕过 CLI，无人值守自动重启须按[无人值守升级与重启窗口](hardening.md#无人值守升级与重启窗口)关闭或排期。

## 主机加固基线

主机层基线（systemd 资源上限与沙箱、SSH、防火墙、PostgreSQL 监听、无人值守升级窗口、时间同步、journald）见[ops/hardening.md](hardening.md)：模板随发布包提供，仓库不改主机服务；须把指令合并进实际启用的 unit 后 `daemon-reload`，再按 `service restart` 受控生效。本手册的命令使用模板 unit 名（分体部署 `auction-{public-api,admin-api,worker}.service`，合并部署 `auction-server.service`），实际安装名称不同时按现场替换。

## 升级

**只部署 GitHub Release 资产。** 从 `main` 上 `v<版本>` tag 产生的 Release 下载 `*.tar.gz`、`SHA256SUMS` 与 `DEPENDENCIES.md`，部署前运行 `bash ci/release/verify-deployment-package.sh <归档> --tag <v版本> --receipt <回执路径>`（或 `mise run verify-package …`）核对摘要、包内清单、构建提交可从 tag 到达与来源证明。普通 CI 候选 artifact、本地 `mise run release-check` 产物、`-candidate`/`-dirty`/`-single` 包都不可部署；未通过校验的包不得安装、停止服务或迁移。正式发行两端都是 Solid 页面；已发布的 v0.1.0–v0.1.8 是 Dioxus 旧页面，只能经冷回切旧壳（见[ops/deploy/WEB-SWITCH-DRILL.md](deploy/WEB-SWITCH-DRILL.md)）使用。

分体部署用发布包内的 `auction-cli deploy` 完成停机、备份、替换程序、迁移与启动并追加回执，各步骤与门禁见[apps/auction-cli/README.md#制品部署与回退](../apps/auction-cli/README.md#制品部署与回退)。停机后到写出回执之前屏蔽 SIGHUP、SIGINT、SIGTERM（SIGKILL 除外，需按[ops/deploy/RECOVERY.md](deploy/RECOVERY.md)手工换回），建议在 tmux 或 `systemd-run` 下执行。含迁移的版本必须先用候选制品完成[迁移演练](deploy/MIGRATION-DRILL.md)并传入回执与外层 tarball 摘要。

来源校验通过后，对同一 Release tar.gz 计算并保留摘要；不要对解压目录重新计算来代替外层包摘要：

```bash
VERIFIED_RELEASE_TARBALL_SHA256=$(sha256sum "$RELEASE_TARBALL" | awk '{print $1}')
VERIFICATION_RECEIPT=<回执路径> # 校验脚本 --receipt 写出的回执，随包带到服务器
```

```bash
/opt/auction-run/<发布包>/bin/auction-cli --config-dir /etc/auction deploy /opt/auction-run/<发布包> \
  --owner-secrets /etc/auction/owner/postgres.toml --backup-dir /var/backups/auction \
  --package-sha256 "$VERIFIED_RELEASE_TARBALL_SHA256" \
  --verification-receipt "$VERIFICATION_RECEIPT" \
  --migration-drill-receipt /srv/auction-drill/receipts/<drill>.json
# 停机前查看计划
... deploy /opt/auction-run/<发布包> --package-sha256 "$VERIFIED_RELEASE_TARBALL_SHA256" \
  --verification-receipt "$VERIFICATION_RECEIPT" --dry-run
```

新格式包（0.1.9 起）的 deploy 强制核对来源验证回执：校验脚本须带 `--receipt` 运行，回执随包带到服务器，缺失或不符在停机前拒绝；回执记有包内 `SHA256SUMS` 的摘要，解压目录须出自同一个已验证的压缩包，脚本须取自待部署版本的 tag 检出（回执格式须与包内 `auction-cli` 一致；规则见[apps/auction-cli/README.md#制品部署与回退](../apps/auction-cli/README.md#制品部署与回退)）；请保存该回执文件，以便与成功回执的 `deploy.source_verification` 比对。

**失败与未知结果**（各失败步骤的系统状态与处置见[apps/auction-cli/README.md#制品部署与回退](../apps/auction-cli/README.md#制品部署与回退)，回执与回滚记录的对应关系见[apps/auction-cli/README.md#部署回执扩展](../apps/auction-cli/README.md#部署回执扩展)）：

- 停机前失败不停止、不安装、不写回执。安装目录属主或写权限不可信时按[重建安装目录信任](deploy/RECOVERY.md#重建安装目录信任)从已验证的 Release 重装，不要只改属主；只缺执行位时补回标准 0755；部署状态目录或其父目录不可信时按[目录与账号](#目录与账号)处理。
- 停机备份、双 CLI 校验、保留旧程序或安装中途失败时，恢复旧版只用安装目录中的 CLI 执行 `service start --owner-secrets …`，**不要用制品 CLI**；含“自动换回未完成”时按[安装中途失败的手工换回](deploy/RECOVERY.md#安装中途失败的手工换回)处理，安装目录恢复一致之前不要重跑 `deploy`。回执未写入（错误含“部署回执也未写入”）时没有可信的部署记录，用 `service status`、`/proc/<pid>/exe` 摘要与 `db status` 确认实际状态。任何情况下都不要在未逐个核对摘要时手工覆盖 `/opt/auction/bin/` 并直接启动。
- 启动或运行核对失败（新程序已安装、迁移可能已提交）：先看 `service status` 与 journal 修配置，再用 `service start --owner-secrets …` 完成升级（数据库已是该版本时迁移为空操作）；回到旧程序只能走 `rollback`（区间全为 `compatible`）或恢复停机备份；已开启一口价挂单时 `rollback` 在停机前拒绝，出路见下文“回退”。

**容量**：CLI 不自动清理回滚记录与停机备份，规划与人工清理步骤见[回滚记录与停机备份的容量](../apps/auction-cli/README.md#回滚记录与停机备份的容量)。

部署后核对（任一项不符按失败处理）：`service status` 三个 unit 的 `MainPID`/`InvocationID` 与 readiness 均为 ready；`service receipt show <id>` 的 `outcome=succeeded`、四个程序摘要与发布包一致、迁移版本等于期望、备份指向本次停机备份、演练回执已审核、`deploy.source_verification` 的 `receipt_sha256` 与保存的验证回执文件摘要一致且 `archive_sha256` 等于 `--package-sha256`；`db status` 与服务内嵌版本一致且无待执行迁移；`/proc/<MainPID>/exe` 摘要与回执一致。

手工流程（`deploy` 不适用时）：新配置先 `config check --strict`，含迁移版本完成演练并审核回执；`service stop` 后 `backup create` 并记下恢复点；保留旧程序、安装新程序；`service start --owner-secrets … --backup-id <恢复点>` 完成预检、迁移、按序启动与回执；`service status` 与 Admin 仪表盘确认。无迁移的小版本可直接 `service restart --owner-secrets …`。部署历史以状态目录回执为准；如需随备份归档，把 `[backup.scope].deployment_receipts_dir` 指向回执目录。

合并部署：`systemctl stop auction-server` → 备份 → 安装新程序 → `sudo -u auction auction-cli --config-dir /var/lib/auction/config db migrate --owner-secrets …` → `systemctl start auction-server`。迁移 owner 凭据只供该命令与首次设置使用。

历史迁移的强制约束：迁移 `000069` 后新建场次使用统一加价与代理上限出价；迁移 `000071` 把两个世界的补偿池合并为全局池并冻结旧表（见[database 契约](../docs/contracts/database.md#拍卖与竞价)与[补偿池](../docs/guide/settlement.md#补偿池)）。两类迁移都必须停止全部旧角色、备份、迁移后同版启动。

迁移 `000108` 起出站通知模板保存在数据库（见[ops/config/README.md#出站通知模板数据库](config/README.md#出站通知模板数据库)）。升级含该迁移的版本时注意：升级后所有模板先使用内置默认正文，runtime 文件里固化的旧正文不再生效（区块原样保留，只为回退时旧程序仍能加载）；需要沿用的定制正文在升级后到 Admin 参数页的“MoogleMail 模板”重新保存。`worker.toml` 若带有 `[worker.mooglemail.mail_templates]` 须先删除，否则 `config check` 与 Worker 启动失败。该迁移登记为 `compatible`，回退到旧程序后旧程序重新使用自身配置里的模板。

Admin 的邮件 Cookie 在线校验（`POST /api/v1/admin/credentials/{credential_id}/check`）自迁移 `000112` 所在的版本起改由 Worker 经 Worker control 代为执行，与邮件循环共用同账号的请求门、在途锁与账号忙熔断；Admin 不再直连 HentaiVerse，也不解密邮件 Cookie（论坛 Cookie 仍在 Admin 本进程检查）。升级前确认三项依赖：Worker 在运行且 `[worker.control]` 已启用，Admin 运行账号在 `allowed_peer_uids`/`allowed_peer_gids` 中（与手工装备读取相同）；Worker 启用了 MoogleMail；Worker 配置了 `credential_data_key`。任一不满足或 Worker 主动暂停外部访问时，邮件 Cookie 校验返回 `503 credential_check_unavailable`（“Cookie 校验暂不可用”），不回退到 Admin 直连；错误码与预算见[docs/contracts/routes.md#worker-controlunix-socket](../docs/contracts/routes.md#worker-controlunix-socket)。该变化不涉及迁移，回退到旧程序即恢复旧的 Admin 直连检查。

结算退件处理（迁移 `000114`–`000116`，均为 breaking）：升级时为已有的结算退件证据补建案件与开案事件、补登首寄派发历史与资金投递历史绑定，并把 `settlement_funding_returns` 收紧为只追加；不改写任何证据、投递或资金金额。升级后已转人工对账的退件改按退件案件计数（`settlement_return_pending`/`settlement_return_quarantined`），不再计入履约人工对账；偿付报告新增代管负债与“余额早于领回证明”标记（`balance_before_take` 为真时结论为 `unknown`，等下一次余额观察）。回退旧程序前须先确认没有未终结的 `settlement_return_action` Take 投递、补寄派发与资金返还事实，否则旧程序会把它们判为未知来源或无资金关联。结算退件 Take 只以数据库邮件凭据执行：只配置敏感 TOML `mooglemail_cookie` 的部署，领回会停在待领回并显示“领回能力不可用”，见[结算退件处理](#结算退件处理)。

同一版本的 Admin 新增“结算退件”页（`/settlement-returns`）与 `GET/POST /api/v1/admin/settlement-returns…` 接口，侧栏的导航待办读取、投递队列的列表与详情读取以及玩家支持读取都改带 `include=settlement_returns`（见[docs/contracts/routes.md#admin-api](../docs/contracts/routes.md#admin-api)）：不带该参数的缺省投影保持已发布的闭集，升级窗口内仍打开的旧页面看不到结算退件 Take 投递（直接打开其详情为 404 `delivery_projection_excluded`，玩家支持的投递分区与参考编号查询也不含它），也读不到装备收回处置，刷新后即为新页面。页面与服务端随同一制品发布：回退到旧服务端后，新页面的退件页读取为 404、导航待办、投递列表与玩家支持读取为 400 `invalid_query`（不显示徽标、队列与玩家支持显示读取失败），按构建号提示刷新后恢复。`auction-cli funds preview` 的 `preview_digest` 自本版本起改变（预览事实新增 main 收回、isekai 取消、三次退回与装备收回收口的识别字段；这些成交的原付款、卖方货款与交付不再按不明责任阻断）：升级前生成的摘要与确认短语在新版本上不再匹配，开户或现金对账前在新版本上重新执行 `funds preview`，使用新的摘要与确认短语。

含寄售资金预览的版本起，`auction-cli funds preview` 的预览事实新增 `consignment` 键（寄售的资金事实与阻断项），`preview_digest` 随之改变：部署前取得的预览摘要与确认短语，在部署后提交 `funds open-record-only`（record_only 开户）会因摘要不符被拒绝（CLI 报“账户版本或责任摘要已变化”，存储事务内同一核对返回 `Conflict`），失败关闭、不写入；`funds reconcile` 核对同一摘要。部署后在新版本上重新执行 `funds preview`，使用新的摘要与确认短语。

含寄售受限权利状态刷新的版本升级后，执行一次 `auction-cli consignment refresh-rights`：此前建立的合同（含迁移 `000137` 回填的权利）的权利状态可能停在登记时的版本、动作为空，补刷按当前订单事实追加状态版本。重复执行只会返回 0；`complete=false` 时命令以非零退出，排查后重跑。见[寄售权利补刷](../apps/auction-cli/README.md#寄售权利补刷)。

含寄售订单持久行（迁移 `000156`）的版本、以及随后签收寄售验证器并递增 `ORDER_PROJECTION_VERSION`（当前为 `2`）的版本升级后，执行一次 `auction-cli consignment refresh-order-heads`：此前建立的合同没有持久行或仍带旧版本，补齐/重算之前带订单态筛选的订单列表回退为逐份投影（结果正确，耗时随合同数线性增长，合同多时可能超出读超时）。以后递增订单投影口径版本的版本、以及回退旧程序并在新库上运行过之后，同样执行一次。重复执行时新建与改正都为 0；`complete=false` 时命令以非零退出，`failed_contract_id` 是停下的合同：原样重跑，仍停在同一合同时排查该合同。见[寄售订单持久行重算](../apps/auction-cli/README.md#寄售订单持久行重算)。

建议此后每次升级都执行一次 `refresh-order-heads` 作为漂移核对：命令幂等，可在服务运行时执行，与订单阶段写口在同一持久行上排队；每份合同都会改写一次持久行，合同多时耗时较长。上面三种情形（首次补齐、递增投影口径版本、旧程序在新库上运行过）之外仍报出 `heads_corrected > 0`，说明有写入绕过了订单阶段入口，或改动投影口径时漏了递增版本，应排查：过期的持久行会让订单从按订单态的筛选里漏掉（金额与资格不受影响），Admin 靠 `state=reconcile` 找待人工订单时尤其要留意。error 级日志“订单持久行与即时投影不一致，按订单态筛选失败关闭”（带 `contract_id`）表示筛选页内遇到了过期持久行，可作告警条件。

配置或修改 `[web].mount_root`，以及平时执行 `auction-cli web switch` 或用**当前运行版本**的发布包重装页面（`web install`）之后，都要重启 Public 与 Admin：两者只在启动时加载挂载与 `RECEIPT.v1`，内容不符即拒绝启动、不退回内嵌页面。**升级前用新版本发布包执行 `web install` / `web switch` 之后不要重启旧角色**：一份回执只登记一个 build 与一套程序摘要，此时登记的是新版本，开启一口价挂单的旧角色一旦被重启（或崩溃后被拉起）就会因回执不符而拒绝启动，这是有意的失败关闭；把这一步与随后的 `deploy` 连续执行，由 `deploy` 换上与回执一致的程序。字段见[寄售服务配置](config/README.md#寄售服务)，命令见[页面静态挂载](../apps/auction-cli/README.md#页面静态挂载)。

周排期（迁移 `000170`，`breaking`）：周轮次的唯一性收窄到 active 行，被取消的轮次不再占住该周，开拍与取消预览时建后继不再因目标周留有已取消轮次而整笔回滚；目标周已有 active 轮次时后继的周标签顺延，计划时间不变。同一版本起有三处行为变化，发布说明须写明：**人工暂停的邮箱不再被 Worker 自动恢复**——Worker 只恢复最近一条暂停命令由它自己（`auction-worker`）发出的邮箱，管理员暂停的收件轮询须在 Admin 手动恢复，升级时处于暂停且最近一条暂停命令不是 Worker 发出的邮箱同样保持暂停；开拍前的收件暂停改按轮次事实判定（已预览、未开拍、已到计划开拍前 2 小时），判据随改期后的开拍时间变化——改期到 2 小时窗口之外时 Worker 先恢复它自己的暂停，到新开拍时间前 2 小时再暂停，取消后也恢复；读不到某个世界的轮次事实时该周期不对其邮箱发任何暂停或恢复命令；**计划结束时间已过的空草稿会被 Worker 自动取消并在同一事务建下一期草稿**、移交收件目标（只在启用周排期且世界在排期范围内时发生，并要求该草稿从未有过任何 lot，已撤回的也算），名下有过装备的过期草稿不自动处理、只计入 `auction_phase_overdue`（见[告警处置手册](#告警处置手册)），计划结束时间已过的场次不能再进入预览（Admin 手动预览同样被拒，先改期）。回退：旧程序按世界+本地周取单行且不读 `phase_command_key`，一旦同一周（槽位）出现多行就不能直接换回旧程序，须恢复升级前备份；执行迁移前停止全部旧 Worker 与 Admin。

同一版本起 `service`、`deploy`、`rollback` 与停机维护命令在取部署锁前核对部署状态目录（`--state-dir`），口径见[apps/auction-cli/README.md#部署状态目录](../apps/auction-cli/README.md#部署状态目录)。线上 `/var/lib/auction` 已只读核实为 root:root 0755，不需要处理；按旧版首次部署说明把它建为 `auction` 所有的主机，升级前先改为 root:root 0755（运行账号的数据保留在其下自有子目录），否则包括开机 `auction-stack` 在内的 `service start` 都会拒绝。`deployment/` 及其中的回执与回滚记录若出现非 root 的条目，说明运行账号曾改动过它，不要只改属主，先人工核对来源。

迁移 `000170`–`000176` 随同一版本发布，按上面的流程在全部角色停止后执行，七个迁移都不需要额外的停机顺序；等级以各迁移文件末尾的登记为准。其中四个是 `breaking`：升级之后回退区间必然含 breaking，`rollback` 与手工换回都被拒绝，回到旧程序只能恢复升级前的停机备份（判定与步骤见[程序回退](deploy/RECOVERY.md#程序回退)）。寄售退件接管门的迁移 `000177`（`breaking`）可以与它们同批发布，也可以随之后的版本单独发布，执行要求与回退约束相同。

| 迁移 | 等级 | 执行时的锁与对旧程序的影响 | 升级前后的清点 |
| --- | --- | --- | --- |
| `000170` 周轮次唯一性 | breaking | 对 `scheduled_rounds` 取 `SHARE ROW EXCLUSIVE` 表锁，重建两个唯一索引并新增一列；执行前须已停止全部旧 Worker 与 Admin | 行为变化见上文“周排期”一段 |
| `000171` 寄售 `sale_pending` 出边 | breaking | 重建 `consignment_events` 的事件边 CHECK（只放宽；重建时持有该表的排他锁并校验既有事件行）并替换三个守卫函数，不建表、不改数据；旧程序从不写入新增的状态迁移，它在新库上的读写结果不变 | 升级后执行一次[寄售滞留清单](#寄售滞留清单) |
| `000172` 寄售派发作废 | compatible | 只新增表 `consignment_dispatch_voids` 及其守卫，旧程序不读不写 | 升级后执行一次[寄售派发结果未知的收口](#寄售派发结果未知的收口)里的存量清单 |
| `000173` 买方退款放行时刻 | compatible | `settlement_recoveries` 新增一个可空列，不回填；旧程序不读不写 | 升级前按[docs/guide/settlement.md#4-恢复付款超时与拒收](../docs/guide/settlement.md#4-恢复付款超时与拒收)“重挂被阻断时买方退款照常付出”一条的只读清单确认受影响的退款；同一装备再次成交的放行见[结算恢复存量的升级前清点](#结算恢复存量的升级前清点)的清点 E |
| `000174` 租约过期的人工 Sent 证明 | breaking | 只替换判定函数 `delivery_has_operator_sent_proof`，不取表锁、不改写任何行；新程序面对尚未迁移的库时，租约过期的 `confirm-sent` 被拒且不写入 | 无 |
| `000175` 资金占用释放 | breaking | 对 `settlement_funding_entries`、`settlement_fulfillment_dispatches` 取 `SHARE ROW EXCLUSIVE` 表锁，重建两处 CHECK（既有行都满足）、派发历史新增一列，并新增表 `settlement_unsent_releases` | 恢复升级前备份之前按[程序回退](deploy/RECOVERY.md#程序回退)清点释放事实 |
| `000176` 收款预留 | compatible | 只新增表 `settlement_funding_collection_reserves` 及其守卫，旧程序不读不写 | 升级后重新 `funds preview`（见[Bot 资金账户解冻前清点](#bot-资金账户解冻前清点)）；换回旧程序前按[程序回退](deploy/RECOVERY.md#程序回退)清点已预留未入账的付款 |
| `000177` 寄售退件接管的同 MID 约束 | breaking | 只把 `consignment_return_intakes` 的 CHECK `c6_intake_mail_distinct_ck` 换成方向相反的 `c6_intake_mail_same_ck`（`NOT VALID`，不校验也不改写存量行；替换时短暂持有该表的排他锁），不建表、不动数据；旧程序按“两个 MID 不同”放行的接管写入被库拒绝 | 升级前执行[寄售市场的停用与恢复](#寄售市场的停用与恢复)中的升级前三项清点；恢复升级前备份之前按该节“寄售退件的人工解除接管”末尾的说明保存“接管后跟踪”清点的全部输出 |
| `000178` 资金分录来源索引 | compatible | 只新增部分索引 `settlement_funding_entries_source_idx`；建索引期间阻止该表写入，在停机门禁下无影响 | 无 |
| `000179` 韩语预置规则补全 | compatible | 只更正从未在 Admin 发布过的韩语规则文档，不改结构 | 韩语规则由运营者发布过的库不受影响，须在 Admin“规则内容”页自行补上“最终阶段进入后不会恢复 Slow” |
| `000180` 撤回寄还件的确领证明 | breaking | 只替换触发器函数 `c6_guard_handoff_proof` 的判定，放行撤回合同的寄还义务；不改表、不动数据 | 升级后 Worker 读到卖家已领取的存量寄还件会自动收口（挂单关闭、释放占用，不可撤销）；升级前执行[收件、履约与派发存量的升级前清点](#收件履约与派发存量的升级前清点)的清点 S |
| `000181` 在售代管件重新上架 | breaking | 重建 `consignment_events` 的事件边 CHECK，只多放行 `available` 起态的 `relisted`；重建时持有该表的排他锁并校验既有事件行 | 无 |
| `000182` runtime 配置命令的未生效分类 | breaking | 重建 `runtime_config_admin_commands` 的一条 CHECK 与唯一未决索引，不改历史行 | 升级前执行同一节的清点 Q |
| `000183` 删除重复的实时事件索引 | breaking | 删除 `realtime_events_stream_idx`，读取改走列序相同的唯一约束索引 | 无 |
| `000184` 再次上拍的属性快照 | compatible | `lots` 新增两个可空列与一条 CHECK，不回填；增加 CHECK 时持有该表的排他锁并校验既有行；旧程序不读不写 | 无 |

同一版本另有不随迁移、升级后由 Worker 自动执行的存量处理（付款提醒的收口、带阻断记录的付款实收、已完成恢复记录的自愈、同一装备再次成交时资产冲突检查的放行、结果未知的恢复收回 Take 的系统证明、COD 退回队列不再被队头堵住、收回 Take 完成后不再被失败过的付款提醒重新阻断、未开户库的内部留存、主题不是全小写 `consign` 的寄售处置（其中 Return 会把资产寄还发件人）），升级前按三个小节清点：[结算恢复存量的升级前清点](#结算恢复存量的升级前清点)、[未开户库内部留存的升级前清点](#未开户库内部留存的升级前清点)、[寄售市场的停用与恢复](#寄售市场的停用与恢复)中的升级前三项清点（有寄售存量时）。

投递领取另有一处变化，没有对应的清点 SQL：一条 Send 在起写前被暂缓（资金门暂缓、准备阶段确定失败等）时，升级前 Worker 本轮不再领取同世界的任何 Send，排在队头的投递每轮被暂缓就会一直压住同世界的全部发送；升级后只跳过这一条，它带 Credits 时再跳过同世界其他带 Credits 的 Send，同一轮同世界第二条不同的投递再被暂缓才停掉整个世界。账户冻结或现金不足期间积压的不带 Credits 的投递（装备 COD、交付、通知）升级后会陆续寄出，升级前在 Admin“投递队列”看一遍已到期的 `pending` 投递。

**回退**：迁移只向前。分体部署用安装目录中的 `auction-cli rollback --receipt-id <deploy_receipt_id>` 把三个运行角色换回 `deploy` 保留的旧程序（CLI 不变、不执行迁移；跨迁移时三角色须先显式设 `migration_compatibility_mode = "compatible"`），门禁、中途失败的处置与回执见[apps/auction-cli/README.md#回退](../apps/auction-cli/README.md#回退)。合并部署没有 CLI 回退，只能换回旧的 `auction-server` 程序。迁移区间判定、含 `breaking` 时恢复升级前备份，以及手工回退的要求，见[程序回退](deploy/RECOVERY.md#程序回退)。**已开启一口价挂单（任一角色的有效配置 `[consignment] enabled = true`）时 `rollback` 在停机前拒绝**，`--dry-run` 与 `--receipt-id` 指向反向记录的重新前进同样被拒，不停止任何服务、不替换任何文件：页面栈回执只能登记一套程序，保留的 CLI 与换上的角色无法同时与它相符，换上的角色会拒绝启动。部署失败、服务已停止时同样适用。出路只有三条：修复后继续向前（`service start`，或用发布包重新 `deploy`）；先按[寄售市场的停用与恢复](#寄售市场的停用与恢复)停用寄售再回退（当前在售挂单立即失效；执行 `rollback` 前还须把页面入口指针切回回滚目标版本，否则旧角色继续提供新版本页面，步骤见[寄售开启时的回退](deploy/RECOVERY.md#寄售开启时的回退)）；按[恢复流程](deploy/RECOVERY.md#恢复流程)恢复停机备份。开启寄售的主机目前没有就地回退。

### 结算恢复存量的升级前清点

含迁移 `000170`–`000176` 的版本有四处变化会改变存量的结果（规则都在[docs/guide/settlement.md#4-恢复付款超时与拒收](../docs/guide/settlement.md#4-恢复付款超时与拒收)）：付款提醒的收口口径改变，带阻断的逾期记录在两种形态下照常实收付款，离开逾期阶段的提醒不再阻断恢复记录（“付款提醒”一条，清点 A–D、H）；发送前的资产冲突检查不再把同一件装备已了结的前场算作冲突（“发送前的资产冲突检查”一条，清点 E，与付款提醒无关）；结果未知的恢复收回 Take 有了系统证明出口（[docs/guide/mail-flows.md#邮箱维护](../docs/guide/mail-flows.md#邮箱维护)，清点 F）；COD 退回阶段不再被队头的报错记录堵住（“原 COD 被 Admin 判失败之后才收到退件”一条，清点 G）。存量恢复记录与待履约义务上有八种形态的结果与升级前不同，其中七种（A、C、D、E、F、G、H）会引出真实外发。升级前在只读事务里做八项清点并保存结果：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';

-- A. 带着领取令牌、尚未派发的付款提醒。升级后其中已付款、已离开付款逾期阶段的行会在租约到期后
--    被按付款成立收口，之后该恢复记录的买方退款可能真实寄出。
SELECT r.id AS recovery_id, r.lot_id, r.world_id, r.stage, r.resolution,
       a.id AS action_id, a.claim_expires_at,
       pf.execution_state = 'satisfied' AS paid,
       EXISTS (SELECT 1 FROM public.deliveries AS d
               WHERE (d.id = a.delivery_id
                      OR (d.origin_kind = 'settlement_recovery_action'
                          AND d.origin_id = 'recovery:' || r.id::text
                          AND d.payload_template = 'recovery_payment_reminder'))
                 AND d.status NOT IN ('succeeded', 'failed', 'manual_reconcile')) AS reminder_delivery_open,
       b.business_state AS refund_state, bf.execution_state AS refund_execution,
       b.amount AS refund_amount
FROM public.settlement_recovery_actions AS a
JOIN public.settlement_recoveries AS r ON r.id = a.recovery_id
JOIN public.settlement_obligation_fulfillments AS pf ON pf.obligation_id = r.payment_obligation_id
JOIN public.settlement_obligations AS b ON b.id = r.buyer_refund_obligation_id
JOIN public.settlement_obligation_fulfillments AS bf ON bf.obligation_id = b.id
WHERE a.kind = 'payment_reminder'
  AND a.execution_state = 'pending'
  AND a.claim_token IS NOT NULL
  AND r.stage <> 'completed'
ORDER BY a.claim_expires_at;

-- B. 买家已付款、恢复记录未完成且已离开付款阶段，付款提醒仍未收口。升级时不会立即处理这些行。
SELECT r.id AS recovery_id, r.lot_id, r.world_id, r.stage, r.resolution, r.blocking_code,
       r.manual_reconcile_delivery_id,
       a.id AS action_id, a.execution_state AS reminder_state, a.last_error_code,
       a.delivery_id AS reminder_delivery, d.status AS reminder_delivery_status,
       b.business_state AS refund_state, bf.execution_state AS refund_execution,
       b.amount AS refund_amount
FROM public.settlement_recovery_actions AS a
JOIN public.settlement_recoveries AS r ON r.id = a.recovery_id
JOIN public.settlement_obligation_fulfillments AS pf
  ON pf.obligation_id = r.payment_obligation_id AND pf.execution_state = 'satisfied'
JOIN public.settlement_obligations AS b ON b.id = r.buyer_refund_obligation_id
JOIN public.settlement_obligation_fulfillments AS bf ON bf.obligation_id = b.id
LEFT JOIN public.deliveries AS d ON d.id = a.delivery_id
WHERE a.kind = 'payment_reminder'
  AND (a.execution_state IN ('failed', 'manual_reconcile')
       OR (a.execution_state = 'pending' AND a.claim_token IS NULL))
  AND r.stage NOT IN ('awaiting_payment', 'payment_overdue', 'completed')
ORDER BY r.updated_at;

-- C. 停在付款逾期、阻断只来自零资产付款提醒或确定未外写的违约召回、原付款邮件已寄出而尚未入账的
--    成交。清单是上界：买家是否已付款要到游戏内 Sent 核对；已付款的行升级后自动入账并寄出卖方货款。
SELECT r.id AS recovery_id, r.lot_id, r.world_id, r.blocking_code,
       r.manual_reconcile_delivery_id IS NOT NULL AS manual_pointer, r.payment_default_at,
       a.execution_state AS reminder_state, a.last_error_code, a.delivery_id AS reminder_delivery,
       k.execution_state AS recall_state, k.proof_kind AS recall_proof,
       kd.status AS recall_delivery_status, kd.failure_code AS recall_failure,
       kd.sending_at IS NOT NULL AS recall_send_started,
       pd.id AS payment_delivery, pd.recipient, pd.external_reference AS payment_reference,
       pd.payload -> 'cod' AS cod, l.seller_amount,
       (SELECT count(*) FROM public.settlement_recovery_actions AS x
        WHERE x.recovery_id = r.id AND x.kind NOT IN ('payment_reminder', 'payment_recall')
          AND x.execution_state <> 'satisfied') AS other_open_actions,
       (r.return_mail_id IS NOT NULL OR r.custody_proof_kind IS NOT NULL
        OR EXISTS (SELECT 1 FROM public.inbound_mail AS m
                   WHERE m.mail_kind = 'delivery' AND m.status = 'accepted'
                     AND m.decision_code = 'settlement_recovery_returned'
                     AND m.decision_metadata ->> 'obligation_id' = r.payment_obligation_id::text
                     AND NOT EXISTS (SELECT 1
                                     FROM public.settlement_recovery_return_consumptions AS c
                                     WHERE c.return_mail_id = m.id))) AS return_pending
FROM public.settlement_recoveries AS r
LEFT JOIN public.settlement_recovery_actions AS a
  ON a.recovery_id = r.id AND a.kind = 'payment_reminder'
 AND a.execution_state IN ('failed', 'manual_reconcile')
LEFT JOIN public.deliveries AS d
  ON d.id = a.delivery_id AND d.origin_kind = 'settlement_recovery_action'
 AND d.origin_id = 'recovery:' || r.id::text
 AND d.payload_operation = 'send' AND d.payload_template = 'recovery_payment_reminder'
 AND d.payload -> 'credits' = '0'::jsonb AND d.payload -> 'cod' = '0'::jsonb
 AND d.payload -> 'attachment_ids' = '[]'::jsonb
LEFT JOIN public.settlement_recovery_actions AS k
  ON k.recovery_id = r.id AND k.kind = 'payment_recall'
LEFT JOIN public.deliveries AS kd ON kd.id = k.delivery_id
JOIN public.settlement_obligation_fulfillments AS pf
  ON pf.obligation_id = r.payment_obligation_id AND pf.execution_state = 'enqueued'
JOIN public.deliveries AS pd ON pd.id = pf.delivery_id AND pd.status = 'succeeded'
JOIN public.lot_settlements AS l ON l.lot_id = r.lot_id
WHERE r.stage = 'payment_overdue'
  AND r.resolution IS NULL
  AND r.blocking_code NOT IN ('send_unattributed', 'evidence_mismatch', 'relist_season_closed',
                              'relist_equipment_held', 'cod_delivery_admin_failed')
  AND (d.id IS NOT NULL
       OR (a.id IS NULL
           AND r.blocking_code = 'recovery_delivery_failed'
           AND r.manual_reconcile_delivery_id IS NULL
           AND k.execution_state = 'failed'
           AND kd.status = 'failed' AND kd.failure_code = 'recall_unavailable'
           AND kd.external_reference IS NULL))
ORDER BY r.payment_deadline_at;

-- D. 已完成的恢复记录上留有未收口的付款提醒或阻断码，拦着同一件装备另一笔成交的买方退款。升级后
--    已完成记录被自动收口，退款可能真实寄出。
SELECT r.id AS recovery_id, r.lot_id, r.world_id, r.stage, r.blocking_code AS refund_block,
       b.id AS refund_obligation, b.business_state AS refund_state,
       bf.execution_state AS refund_execution, b.amount AS refund_amount,
       prior.id AS completed_recovery, prior.lot_id AS completed_lot,
       prior.blocking_code AS completed_block,
       prior.manual_reconcile_delivery_id IS NOT NULL AS completed_manual_pointer,
       a.execution_state AS reminder_state, a.delivery_id AS reminder_delivery,
       d.status AS reminder_delivery_status,
       (SELECT count(*) FROM public.settlement_recovery_actions AS x
        WHERE x.recovery_id = prior.id AND x.kind <> 'payment_reminder'
          AND x.execution_state <> 'satisfied') AS completed_other_open_actions
FROM public.settlement_recoveries AS r
JOIN public.settlement_obligations AS b ON b.id = r.buyer_refund_obligation_id
JOIN public.settlement_obligation_fulfillments AS bf
  ON bf.obligation_id = b.id AND bf.execution_state <> 'satisfied'
JOIN public.equipment AS e ON e.id = b.equipment_id
JOIN public.equipment AS pe
  ON pe.external_equipment_id = e.external_equipment_id AND pe.world_id = e.world_id
JOIN public.settlement_obligations AS pp ON pp.equipment_id = pe.id
JOIN public.settlement_recoveries AS prior
  ON prior.payment_obligation_id = pp.id AND prior.stage = 'completed' AND prior.id <> r.id
LEFT JOIN public.settlement_recovery_actions AS a
  ON a.recovery_id = prior.id AND a.kind = 'payment_reminder' AND a.execution_state <> 'satisfied'
LEFT JOIN public.deliveries AS d ON d.id = a.delivery_id
WHERE r.resolution = 'equipment_recovered'
  AND r.stage <> 'completed'
  AND (a.id IS NOT NULL OR prior.blocking_code IS NOT NULL)
ORDER BY r.updated_at;

-- E. 同一件装备另有其它成交或上架记录，本笔的买方退款或 Bot 自己的购买 / 交接尚未执行。升级后资产
--    冲突检查不再把已了结的前场算作冲突，这些履约可能自动放行。清单是上界。
SELECT o.lot_id, o.id AS obligation_id, o.obligation_kind, o.recipient_game_identity AS recipient,
       o.amount,
       EXISTS (SELECT 1 FROM public.credential_keys AS c
               WHERE c.credential_kind = 'mail_cookie' AND c.status = 'active'
                 AND c.player_name = o.recipient_game_identity) AS recipient_is_mail_account,
       s.recipient_game_identity AS seller, s.amount AS seller_amount
FROM public.settlement_obligations AS o
JOIN public.settlement_obligation_fulfillments AS f
  ON f.obligation_id = o.id AND f.execution_state = 'pending' AND f.delivery_id IS NULL
JOIN public.equipment AS e ON e.id = o.equipment_id
LEFT JOIN public.settlement_obligations AS s
  ON s.lot_id = o.lot_id AND s.obligation_kind = 'seller_payout' AND s.business_state = 'blocked'
WHERE o.business_state = 'ready' AND o.contract_id IS NULL
  AND o.obligation_kind IN ('buyer_refund', 'winner_equipment_cod', 'winner_payment_carrier_cod',
                            'winner_equipment_handoff')
  AND EXISTS (SELECT 1 FROM public.settlement_obligations AS po
              JOIN public.equipment AS pe ON pe.id = po.equipment_id
              WHERE pe.external_equipment_id = e.external_equipment_id AND pe.world_id = e.world_id
                AND po.lot_id <> o.lot_id)
ORDER BY recipient_is_mail_account DESC, o.obligation_kind, o.lot_id;

-- F. 结果未知、停在人工核对的恢复收回 Take。升级后邮箱维护按原凭据重读原退件，领取回执成立即
--    收口，恢复流程随之继续；main 的记录接着进入清点 G 的形态。
SELECT r.id AS recovery_id, r.lot_id, r.world_id, r.stage, r.blocking_code,
       r.manual_reconcile_delivery_id = d.id AS block_is_this_take,
       r.cod_return_count, r.cod_return_limit, r.payment_default_at IS NOT NULL AS defaulted,
       a.id AS action_id, a.kind, d.id AS take_delivery,
       COALESCE(d.payload_world, 'main') AS take_world,
       d.payload ->> 'external_mail_id' AS return_mail_id, d.completed_at AS unknown_since,
       t.expectation -> 'credential' ->> 'credential_id' AS take_credential,
       EXISTS (SELECT 1 FROM public.credential_keys AS c
               WHERE c.id::text = t.expectation -> 'credential' ->> 'credential_id'
                 AND c.credential_kind = 'mail_cookie' AND c.status = 'active'
                 AND c.state_version::text = t.expectation -> 'credential' ->> 'credential_version')
         AS take_credential_current
FROM public.settlement_recovery_actions AS a
JOIN public.settlement_recoveries AS r ON r.id = a.recovery_id
JOIN public.deliveries AS d ON d.id = a.delivery_id
LEFT JOIN LATERAL public.delivery_current_take_attempt(d.id) AS t ON true
WHERE a.kind IN ('reclaim_equipment_take', 'cancel_carrier_take', 'recover_equipment_take')
  AND a.execution_state = 'manual_reconcile'
  AND a.last_error_code = 'recovery_outcome_unknown'
  AND a.proof_kind IS NULL
  AND r.stage <> 'completed'
  AND r.resolution IS NULL
  AND d.origin_kind = 'settlement_recovery_action'
  AND d.status = 'manual_reconcile' AND d.payload_operation = 'take'
  AND d.external_reference IS NULL
  AND d.sending_at IS NOT NULL AND d.completed_at IS NOT NULL
ORDER BY d.completed_at;

-- G. main 上装备已收回、等待重寄原 COD 或退回卖家的恢复记录。正常情况下一轮内处理完；升级前长期
--    留在清单里的行多半被排在前面、每轮报错的记录堵住，升级后会被依次处理并真实外发。
SELECT r.id AS recovery_id, r.lot_id, r.blocking_code, r.next_attempt_at, r.updated_at,
       r.cod_return_count, r.cod_return_limit, r.payment_default_at IS NOT NULL AS defaulted,
       EXISTS (SELECT 1 FROM public.settlement_recovery_actions AS k
               WHERE k.recovery_id = r.id AND k.kind = 'buyer_blacklist'
                 AND k.execution_state = 'satisfied') AS blacklist_done,
       pf.execution_state AS payment_execution, pf.last_error_code AS payment_error,
       p.recipient_game_identity AS buyer, p.amount AS cod_amount
FROM public.settlement_recoveries AS r
JOIN public.settlement_obligations AS p ON p.id = r.payment_obligation_id
JOIN public.settlement_obligation_fulfillments AS pf ON pf.obligation_id = p.id
WHERE r.stage = 'reclaiming'
  AND r.world_id = 'main'
  AND (r.blocking_code IS NULL OR r.blocking_code = 'send_unattributed')
  AND r.custody_proof_kind IS NOT NULL
  AND r.cod_return_count BETWEEN 1 AND r.cod_return_limit
  AND EXISTS (SELECT 1 FROM public.settlement_recovery_actions AS k
              WHERE k.recovery_id = r.id AND k.kind = 'reclaim_equipment_take'
                AND k.execution_state = 'satisfied')
ORDER BY r.updated_at, r.id;

-- H. main 上退件已消费、收回 Take 尚未完成，且留有寄送失败或结果未知的付款提醒。升级前的程序在
--    Take 完成时会因这条提醒重新阻断记录，升级后不再阻断，随后自动重寄原 COD 或退回卖家。
SELECT r.id AS recovery_id, r.lot_id, r.blocking_code, r.updated_at,
       r.cod_return_count, r.cod_return_limit, r.payment_default_at IS NOT NULL AS defaulted,
       a.execution_state AS reminder_state, a.last_error_code,
       k.execution_state AS take_state, k.delivery_id AS take_delivery, d.status AS take_status,
       p.recipient_game_identity AS buyer, p.amount AS cod_amount
FROM public.settlement_recoveries AS r
JOIN public.settlement_recovery_actions AS a
  ON a.recovery_id = r.id AND a.kind = 'payment_reminder'
 AND a.execution_state IN ('failed', 'manual_reconcile')
JOIN public.settlement_recovery_actions AS k
  ON k.recovery_id = r.id AND k.kind = 'reclaim_equipment_take'
 AND k.execution_state NOT IN ('satisfied', 'failed', 'manual_reconcile')
JOIN public.settlement_obligations AS p ON p.id = r.payment_obligation_id
LEFT JOIN public.deliveries AS d ON d.id = k.delivery_id
WHERE r.stage = 'reclaiming' AND r.world_id = 'main'
  AND r.resolution IS NULL AND r.blocking_code IS NULL
ORDER BY r.updated_at, r.id;

ROLLBACK;
```

清点 A 列出带领取令牌的未派发提醒。Worker 正常运行时这类行随领取出现、随释放或下一次领取消失，通常为空；停机排空可能留下新的令牌，升级后在 `claim_expires_at` 之前按同一查询再查一次。各列读法与动作：

- `paid` 为真、`stage` 不是 `payment_overdue`、`reminder_delivery_open` 为假的行：升级后在 `claim_expires_at` 之后，由恢复循环的空闲轮次按付款成立收口（审计 `recovery.payment_reminder_closed`，不寄提醒、不改投递）。收口后这条提醒不再被当成同一装备的未完成恢复动作；`refund_state` 为 `ready` 而 `refund_execution` 不是 `satisfied` 时，买方退款（`refund_amount`）随后可能真实寄出。
- `reminder_delivery_open` 为真的行：提醒已有未落定的投递，记录未完成时沿原投递走完（激活、寄出、观察），提醒仍可能寄出，与 `paid` 和阶段无关。
- 以下各行 `reminder_delivery_open` 为假。`paid` 为真、`stage` 为 `payment_overdue`：恢复推进先让记录离开逾期阶段（main 直接完成，isekai 进入装备交付），提醒在租约到期后按付款成立或记录完成收口，不寄提醒。
- `paid` 为假、`stage` 为 `payment_overdue`：租约到期后照常重新领取并寄出，升级不改变它。
- `paid` 为假、`stage` 为其他阶段（退件收回、重寄后重新等待付款等）：升级后不再派发，提醒停在原状态，重寄后再次逾期时由同一动作寄出；升级前的程序会在租约到期后领取并寄出。
- 有待放行退款的行逐笔确认该退款应当付出（装备已收回、买家已付款）。想先确认再放行时，升级前发布[主动暂停外部访问](#主动暂停外部访问)，升级并核对后解除。

清点 B 列出买家已付款、恢复记录未完成且已离开付款阶段，而付款提醒仍未收口的存量。升级时不会立即处理这些行。`stage` 为 `delivering_equipment` 的行（含 `reminder_state` 为 `pending` 的）在买家领取装备、记录完成时由恢复推进按付款成立收口提醒并解除它留下的阻断，不寄提醒；装备交付邮件不等这条阻断。其余的行在记录完成之前不会自动收口：提醒继续被当成同一装备的未完成恢复动作，装备收回后的买方退款一直被拦，升级前写下的 `blocking_code` 也保持原样。按行处理：

- `stage` 为 `delivering_equipment`、`resolution` 为空：先不操作，等买家领取装备。只有装备交付邮件已被退回、或确知买家不会领取时，才在 Admin 确认装备收回（`resolution` 落定为 `equipment_recovered`）**之前**按下一条重试或选择 Sent 证据；落定之后投递台不再有出口。
- `reminder_state` 为 `failed` 或 `manual_reconcile`、`resolution` 为空且 `blocking_code` 与 `last_error_code` 相同：在 Admin“投递队列”对 `reminder_delivery` 重试（`failed`）或对账重试（`manual_reconcile`）。重试清空阻断并让提醒重新排队，**提醒会真实寄给已付款的买家**；寄出后动作按寄出证明完成，再次失败或结果未知时动作在同一事务按付款成立收口。`manual_reconcile` 的行若游戏内 Sent 确有这封提醒，改为在投递详情选择已记录的 Sent 证据，不重寄。重试被拒绝（恢复记录另有阻断等）时不要改库，登记给维护者。
- `resolution` 非空，或阻断码与 `last_error_code` 不同：投递台的重试与 Sent 证明都不会改动这条恢复动作，目前没有系统内出口，登记给维护者。
- `reminder_state` 为 `pending`：已释放领取、从未派发的提醒，没有可重试的投递。`stage` 为 `delivering_equipment` 的等记录完成时自动收口；其余阶段（以及装备交付已被退回的 `delivering_equipment`）系统不再派发也不会收口，登记给维护者。
- 只把提醒投递判为失败不改恢复动作与阻断，不能代替上述处理。

清点 C 列出停在 `payment_overdue`、原付款邮件已寄出而尚未入账、阻断属于以下两种形态之一的成交：阻断来自零资产付款提醒的寄送失败或结果未知（`reminder_state` 非空）；或者没有失败的提醒，阻断只来自确定未外写的违约召回（`reminder_state` 为空、`recall_state` 为 `failed`、`recall_failure` 为 `recall_unavailable`：原邮件已没有召回入口，买家多半在召回前已付款，优先核对）。升级前这两种阻断都挡住付款实收；升级后只要买家其实已付款，Worker 下一轮即自动入账，随后寄出卖方货款（`seller_amount`），isekai 另寄装备交付邮件，提醒与召回由恢复推进收口。系统内看不到买家是否已付款（实收时才读 Sent），所以清单是上界：按 `payment_reference`（`mooglemail:<世界>:send:<邮件 ID>`）与 `recipient` 在游戏内 Sent 逐笔核对原付款邮件是否已被领取，`cod` 是买家应付的面额。各列读法与动作：

- `reminder_state` 非空、`recall_state` 为空、`other_open_actions` 为 0 且 `return_pending` 为假：符合放行形态，买家已付款即入账。
- `reminder_state` 为空的行（召回形态）：`other_open_actions` 为 0 时符合放行形态，买家已付款即入账；这种形态不看 `return_pending`。
- `reminder_state` 与 `recall_state` 都非空（提醒阻断与违约召回并存，`payment_default_at` 非空）：召回投递以 `recall_unavailable` 失败（`recall_delivery_status` 为 `failed`、`recall_failure` 为 `recall_unavailable`，不论 `recall_state` 是 `failed` 还是仍未落终态），或召回尚未落终态而没有投递、投递还没有进入发送（`recall_send_started` 为假且 `recall_delivery_status` 是 `prepared` / `pending` / `claimed`）时放行；召回在途、结果未知（`manual_reconcile`）或其他原因失败的仍挡实收，先按恢复流程收口。`recall_state` 为 `satisfied` 而 `recall_proof` 不是 `recovery_recall_payment_observed` 的不放行：付款邮件已被召回。
- `other_open_actions` 大于 0：另有未完成的恢复动作，其中失败或结果未知的仍挡实收，提醒形态下投递已进入发送的也挡，先按恢复流程收口。
- `return_pending` 为真（提醒形态）：付款邮件已被退回，不会入账。`manual_pointer` 为假时退件随即被消费；为真时要等这封提醒在投递台重试或对账之后才被消费。消费之后，收回 Take 完成时记录不再被这条提醒阻断：main 的行按清点 H 自动重寄原 COD 或把装备退回卖家；isekai 的行只收回载体，不自动重寄，等 Admin 确认 `cancelled`。
- 核对为已付款的行：确认升级后寄出这些货款符合预期，且 Bot 现金足够（`strict_cash` 账户现金不足时账户冻结，账户已冻结时实收等解冻后才入账，见[Bot 资金账户解冻前清点](#bot-资金账户解冻前清点)）。系统没有暂缓单笔入账的入口，想逐笔确认时升级前发布[主动暂停外部访问](#主动暂停外部访问)，升级并核对后解除。
- 未付款的行升级前后都不变，买家之后付款时同样自动入账。

放行形态的完整判据见[docs/guide/settlement.md#对账模式与解冻](../docs/guide/settlement.md#对账模式与解冻)的“冻结期间已判违约的成交”。

清点 D 列出买方退款尚未付出（装备已确认收回、恢复记录未完成），而同一件装备（同一外部装备 ID 与世界）另有一条已完成的恢复记录仍留着未收口的付款提醒或阻断码的成交。已完成记录上的这些残留会被资产冲突检查当成同一装备的未完成恢复事实，拦住这笔退款。升级后 Worker 在恢复循环的空闲轮次自愈已完成的记录：收口遗留的提醒（审计 `recovery.payment_reminder_closed`），并在没有任何未完成动作时清掉残留的阻断码与人工核对指针（审计 `recovery.completed_block_cleared`），纯记账、不寄提醒；残留清空后被拦的退款（`refund_amount`）随即可能真实寄出。各列读法与动作：

- `reminder_state` 为 `failed` / `manual_reconcile`，或提醒尚未落终态而 `reminder_delivery_status` 为空、`prepared`、`succeeded`、`failed`、`manual_reconcile`：升级后被收口。投递仍在途（`pending` / `claimed` / `sending`）的等它落定后再收口。
- `completed_block` 属于保留码（`send_unattributed`、`evidence_mismatch`、`relist_season_closed`、`relist_equipment_held`、`cod_delivery_admin_failed`），或 `completed_other_open_actions` 大于 0：自愈不清这些残留（阻断码与 `completed_manual_pointer` 保持原样），退款继续被拦，按各自的恢复流程处理。
- 退款是否随即付出还取决于它自己的恢复记录：`refund_state` 为 `ready`，且 `stage` 为 `refunding`、`refund_block` 为空，或重挂被阻断而退款已放行（见[docs/guide/settlement.md#4-恢复付款超时与拒收](../docs/guide/settlement.md#4-恢复付款超时与拒收)）。
- 非空时逐笔确认 `refund_amount` 应当付出（装备已收回、买家已付款）。想先确认再放行时，升级前发布[主动暂停外部访问](#主动暂停外部访问)，升级并核对后解除。
- 同一自愈还会放行同一件装备上 Bot 自己的内部履约（按[docs/guide/settlement.md#bot-内部履约与资金账户](../docs/guide/settlement.md#bot-内部履约与资金账户)记账），不在本清单内。Bot 作为卖方的货款留存不外发；Bot 作为买方的购买（isekai 另有交接）本身不外发，但完成后会解锁该成交的卖方货款，卖方不是 Bot 时**随后真实寄出**。这类成交见清点 E。

清点 E 列出待执行的买方退款，以及 Bot 可能作为买方的购买与交接，条件是同一件装备（同一外部装备 ID 与世界）在别的 lot 上还有结算义务。升级前，每笔正常完成的成交留下的未触发买方退款（或有义务）一直被资产冲突检查算作冲突，所以同一件装备再次成交后，后一场的买方退款与 Bot 自己的购买过不了检查；升级后前场已了结（场次已结算或已整场取消、义务都已满足或从未激活、恢复记录已完成）即不算冲突，Worker 自动放行。清单不判断前场是否已了结，是上界。各列读法与动作：

- `obligation_kind` 为 `buyer_refund`：前场都已了结时，退款（`amount`）升级后可能真实寄出，逐笔确认应当付出。本标的装备来自邮件投稿、恢复记录停在 `refunding` 的退款另见[docs/guide/settlement.md#4-恢复付款超时与拒收](../docs/guide/settlement.md#4-恢复付款超时与拒收)“重挂被阻断时买方退款照常付出”一条的只读清单。
- 其余种类只看收件人是 Bot 的行（`recipient_is_mail_account` 为真；邮件凭据没有登记角色名、或只配置了敏感 TOML 的邮件 Cookie 时该列恒为假，按 `recipient` 人工判断）：购买或交接在 Bot 内部完成后，卖方货款（`seller_amount`）解锁，`seller` 不是 Bot 时随后真实寄出（isekai 的购买先解锁交接，交接完成后才解锁货款）。Bot 的购买还要求资金账户就绪，否则保持等待。收件人不是 Bot 的行是普通的待寄付款或交付，不受影响。
- 前场仍有未了结的义务或恢复记录时照旧阻断，判据见[docs/guide/settlement.md#4-恢复付款超时与拒收](../docs/guide/settlement.md#4-恢复付款超时与拒收)的“发送前的资产冲突检查”一条；前场只剩已完成恢复记录上的残留时见清点 D。
- 想先确认再放行时，升级前发布[主动暂停外部访问](#主动暂停外部访问)，升级并核对后解除。

清点 F 列出结果未知、停在人工核对的恢复收回 Take（`reclaim_equipment_take`、`cancel_carrier_take`、`recover_equipment_take`）。升级前系统不会自动收口它；升级后邮箱维护在原 Take 的凭据下重读那封退件，领取回执证明资产已进入 Bot 账号时把投递收口为成功、动作改回排队（审计 `auction.recovery.delivery_proven`），恢复 Worker 随后按常规观察完成动作，证明强度与条件见[docs/guide/mail-flows.md#邮箱维护](../docs/guide/mail-flows.md#邮箱维护)。各列读法与动作：

- `take_credential` 为空（Take 由配置 Cookie 执行，没有冻结凭据）或 `take_credential_current` 为假（凭据已停用、删除或换了版本）：不读远端，保持人工核对，升级前后不变。退件证据缺原收件人或原正文摘要的旧行同样不读远端，清单不区分这一种。
- 其余行按 `return_mail_id` 在游戏内 `take_world` 的收件箱核对：邮件里的资产已被领走的，升级后会被自动证明；原信仍完整留在收件箱的不自动处理，仍由 Admin 在投递台“对账重试”。
- 自动证明之后：`kind` 为 `reclaim_equipment_take`（main）的记录在 `blocking_code` 清空后进入清点 G 的形态，**随后自动重寄原 COD 或把装备退回卖家**；`cancel_carrier_take`、`recover_equipment_take`（isekai）的记录等 Admin 确认 `cancelled` / `equipment_recovered`，不自动外发。
- `block_is_this_take` 不为真（阻断码或人工核对指针来自别的动作）：证明后阻断保持原样，记录仍按原阻断处理。
- 想先确认再放行时，升级前发布[主动暂停外部访问](#主动暂停外部访问)，升级并核对后解除。

清点 G 列出 main 上装备已收回、等待 COD 退回阶段处理的恢复记录。这一阶段每轮从排在最前的一条开始依次处理，遇到报错即结束本轮；升级前报错的记录不让位，一条持久事实不符的记录（例如原 COD 在退件到达前被 Admin 判失败）每轮报错就会一直堵住它后面的全部记录。升级后报错的记录被轮到队尾（审计 `recovery.cod_return_skipped`）或写上阻断码退出候选，其余记录按 `updated_at` 先后处理，规则见[docs/guide/settlement.md#4-恢复付款超时与拒收](../docs/guide/settlement.md#4-恢复付款超时与拒收)的“原 COD 被 Admin 判失败之后才收到退件”一条。Worker 正常运行时清单为空或只有刚到的行；隔几分钟再查仍在、`updated_at` 不变的行是被堵住的存量。各列读法与动作：

- `cod_return_count` 小于 `cod_return_limit` 且 `defaulted` 为假：升级后**原 COD 重新寄给买家**（`buyer`，装备加 `cod_amount` 面额，付款期限重新起算）。
- 已达上限或 `defaulted` 为真、`blacklist_done` 为真：升级后**装备退回卖家**、成交撤销、补偿池冲正；`blacklist_done` 为假的等拉黑完成。
- `payment_execution` 为 `failed` 且 `payment_error` 不是 `cod_returned_three_times` / `equipment_returned_to_seller`：原 COD 已被 Admin 判失败，不重寄也不退回卖家；未达上限且未违约的升级后被写上 `cod_delivery_admin_failed`，其余等 Admin 确认 `reclaimed`。
- `blocking_code` 为 `send_unattributed`：到 `next_attempt_at` 后按发送归属复核，归属成立才继续上面的处理。
- 逐笔确认重寄或退回符合预期（买家是否仍应收到这件装备、卖家是否仍应收回）。想先确认再放行时，升级前发布[主动暂停外部访问](#主动暂停外部访问)，升级并核对后解除。

清点 H 列出 main 上退件已消费、收回 Take 尚未完成（`take_state` 为 `pending` / `prepared` / `enqueued`），而记录上留有寄送失败或结果未知的付款提醒的成交。升级前 Take 完成时记录会被这条提醒重新阻断、停下等人工；升级后离开逾期阶段的提醒不再阻断，Take 完成后记录直接进入清点 G 的形态。Worker 正常运行时 Take 在一两轮内完成，清单通常为空；非空多半是停机时 Take 正在途，或因邮件凭据、暂停外部访问而滞留。各列读法与动作：

- `cod_return_count` 小于 `cod_return_limit` 且 `defaulted` 为假：Take 完成后**原 COD 重新寄给买家**（`buyer`，装备加 `cod_amount` 面额，付款期限重新起算）。
- 已达上限或 `defaulted` 为真：Take 完成、拉黑完成后**装备退回卖家**、成交撤销、补偿池冲正。
- 留下的提醒（`reminder_state`、`last_error_code`）保持原状态，重寄后再次逾期时按它当时的状态重新阻断记录，届时在 Admin“投递队列”重试或对账。
- Take 已完成、`blocking_code` 已被升级前的程序写成提醒失败码的记录不在清单内：升级前后都保持阻断，不会自动外发。
- 逐笔确认重寄或退回符合预期。想先确认再放行时，升级前发布[主动暂停外部访问](#主动暂停外部访问)，升级并核对后解除。

### 未开户库内部留存的升级前清点

全库还没有 `ready` 或 `frozen` 的资金账户时，Bot 自己是卖家、原付款已有 Sent 领取证明的成交，其卖方货款在升级后由 Worker 自动记为内部留存：不外发、不写资金事实，只写命令账本与审计 `auction.fulfillment.internally_satisfied`，规则见[docs/guide/settlement.md#开户前提旧成交的货款与退款](../docs/guide/settlement.md#开户前提旧成交的货款与退款)。已有账户的库不发生这项处理，下面的查询恒为空。升级前在只读事务里列出会被处理的义务与金额：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';

SELECT l.lot_id, s.id AS seller_obligation, s.recipient_game_identity AS seller, s.amount,
       l.tax_amount, pf.proof_reference AS payment_mail_id,
       EXISTS (SELECT 1 FROM public.credential_keys AS c
               WHERE c.credential_kind = 'mail_cookie' AND c.status = 'active'
                 AND c.player_name = s.recipient_game_identity) AS seller_is_mail_account
FROM public.lot_settlements AS l
JOIN public.settlement_obligations AS p
  ON p.lot_id = l.lot_id
 AND p.obligation_kind IN ('winner_equipment_cod', 'winner_payment_carrier_cod')
JOIN public.settlement_obligation_fulfillments AS pf
  ON pf.obligation_id = p.id AND pf.execution_state = 'satisfied'
 AND pf.proof_kind = 'mooglemail_sent_collected'
JOIN public.settlement_obligations AS s
  ON s.lot_id = l.lot_id AND s.obligation_kind = 'seller_payout' AND s.business_state = 'ready'
JOIN public.settlement_obligation_fulfillments AS sf
  ON sf.obligation_id = s.id AND sf.execution_state = 'pending' AND sf.delivery_id IS NULL
WHERE NOT EXISTS (SELECT 1 FROM public.settlement_funding_accounts
                  WHERE status IN ('ready', 'frozen'))
ORDER BY seller_is_mail_account DESC, l.lot_id;

ROLLBACK;
```

- `seller_is_mail_account` 为真的行（卖方收件人名与 active 邮件凭据登记的角色名逐字相同）升级后会被留存：`amount` 是留存的货款，`payment_mail_id` 是原付款邮件的 ID，之后开户时这些 lot 只隔离 `tax_amount`。
- 为假的行是等待寄出的普通卖方货款，不受影响。邮件凭据没有登记角色名、或只配置了敏感 TOML 的邮件 Cookie 时该列恒为假，改按 `seller` 是否就是 Bot 的角色名人工判断。
- 清单是上界：留存还要求运行期认证身份与收件人一致、Bot 的 UID 没有任何账户行、成交未被恢复流程撤销并通过资产冲突检查，不满足的保持等待。
- 非空时把清单与金额合计交维护者确认。留存是纯记账，不动 Bot 现金，没有需要先做的操作；之后开户前等它做完（预览里该 lot 的 `legacy_seller_unsettled` 消失）即可。

### 收件、履约与派发存量的升级前清点

含迁移 `000178`、`000179` 的版本有一批修复会让 Worker 在升级后自动推进存量：整封拒收退回不再只认一种决定码、超大来信与读取失败的寄售工作不再卡死、Sent 证明容忍收件人大小写与截断标题。它们都不重发外部写入（结果未知的一律只读对账），但会让此前停住的收口与后续履约继续。升级前在只读事务里执行下面的清点并保存输出；非空的行按各条注释处理后再升级。两条迁移本身不需要清点。迁移 `000180`–`000184` 可以与它们同批发布，也可以随之后的版本单独发布；前四个都是 `breaking`，升级后不能就地换回旧程序，回退只能恢复升级前的停机备份（见[程序回退](deploy/RECOVERY.md#程序回退)），升级前另看清点 Q 与 S。

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';

-- A. 整封拒收退回放宽后会自动解除资产冲突、可能随即继续履约的义务。清单是上界，逐行核对装备确在 Bot 库存。
SELECT im.world_id, im.external_mail_id, im.decision_code, d.id AS return_delivery_id, d.completed_at,
       eid.value AS external_equipment_id, o.id AS obligation_id, o.lot_id, o.obligation_kind,
       COALESCE(f.execution_state, 'no_fulfillment') AS execution_state, f.last_error_code
FROM public.deliveries d
JOIN public.inbound_mail im ON im.external_mail_id = d.payload->>'external_mail_id'
 AND im.world_id = d.payload_world AND im.mailbox_key = 'mooglemail:' || im.world_id
CROSS JOIN LATERAL jsonb_array_elements_text(
  CASE WHEN jsonb_typeof(d.payload->'attachment_ids') = 'array'
       THEN d.payload->'attachment_ids' ELSE '[]'::jsonb END) AS eid(value)
JOIN public.equipment e ON e.world_id = d.payload_world AND e.external_equipment_id = eid.value
JOIN public.settlement_obligations o ON o.equipment_id = e.id
LEFT JOIN public.settlement_obligation_fulfillments f ON f.obligation_id = o.id
WHERE d.origin_kind = 'mail_intake' AND d.payload_operation = 'return' AND d.status = 'succeeded'
  AND im.status = 'rejected'
  AND im.decision_code IN ('auction_assets_rejected','unknown_assets_rejected','user_assets_rejected')
  AND COALESCE(f.execution_state, 'pending') <> 'satisfied' AND NOT COALESCE(f.dormant, false);

-- B. 带前导零的历史装备行。这些实物再次来信投稿时按同一件装备命中并整封退回；0 行则无影响。
SELECT id, world_id, external_equipment_id, name FROM public.equipment WHERE external_equipment_id ~ '^0' ORDER BY world_id, external_equipment_id;

-- C. 连续收件失败的邮箱。若卡在超出边界的寄售来信，升级后会自动推进，并可能产生寄售领取或退回决定，先看清是哪封信。
SELECT mailbox_key, cursor_value, last_poll_at, next_poll_at, consecutive_failures, paused FROM public.mail_poll_state WHERE consecutive_failures > 0 ORDER BY mailbox_key;

-- D. 待读来信。预期 0 行；legacy_disposition 为真的行升级后仍走旧路由，其余行在寄售收件打开时按寄售重新分类。
SELECT p.read_sequence, p.mailbox_key, p.world_id, p.external_mail_id, p.received_at, p.staged_at,
  p.received_minute_raw IS NULL AS missing_list_snapshot,
  EXISTS (SELECT 1 FROM public.deliveries d WHERE d.origin_kind = 'mail_intake' AND d.payload_world = p.world_id AND d.payload->>'external_mail_id' = p.external_mail_id AND d.payload_operation IN ('take','return')) AS legacy_disposition,
  EXISTS (SELECT 1 FROM public.mail_initial_decisions c WHERE c.world_id = p.world_id AND c.external_mid = p.external_mail_id) AS consignment_decided,
  EXISTS (SELECT 1 FROM public.inbound_mail i WHERE i.mailbox_key = p.mailbox_key AND i.external_mail_id = p.external_mail_id) AS inbound_recorded
FROM public.mail_poll_pending_reads p
ORDER BY p.mailbox_key, p.read_sequence;

-- E. 旧路由已入队领取或退回、但没有入站事实的来信。预期 0 行；有行时先确认原信去向。
SELECT d.id, d.payload_world, d.payload->>'external_mail_id' AS external_mail_id, d.payload_operation, d.status, d.created_at
FROM public.deliveries d
WHERE d.origin_kind = 'mail_intake' AND d.payload_operation IN ('take','return')
  AND NOT EXISTS (SELECT 1 FROM public.inbound_mail i WHERE i.world_id = COALESCE(d.payload_world, 'main') AND i.external_mail_id = d.payload->>'external_mail_id')
ORDER BY d.created_at;

-- F. 同一封信同时有旧路由处置与寄售首决。预期 0 行；有行说明历史上已出现双重处置，人工核对。
SELECT d.id AS delivery_id, d.payload_operation, d.status, c.id AS decision_id, c.kind, c.world_id, c.external_mid, c.decided_at
FROM public.mail_initial_decisions c
JOIN public.deliveries d ON d.origin_kind = 'mail_intake' AND d.payload_world = c.world_id
  AND d.payload->>'external_mail_id' = c.external_mid AND d.payload_operation IN ('take','return')
ORDER BY c.decided_at;

-- G. 未收口的寄售处置工作。未起写的工作读不出页面时改为重试、不再转人工；已在 manual_reconcile 的行不会被改写。
SELECT w.action, d.status, d.failure_code, count(*) AS total, count(s.work_id) AS write_started
FROM public.mail_disposition_work w
JOIN public.deliveries d ON d.id = w.delivery_id
LEFT JOIN public.mail_disposition_write_starts s ON s.work_id = w.id
WHERE w.action IN ('take','return') AND d.status IN ('pending','claimed','sending','manual_reconcile')
GROUP BY w.action, d.status, d.failure_code
ORDER BY w.action, d.status;

-- H. 没有冻结尝试的历史结算发送。升级后标题在 Sent 列表里被截断的也会进入详情核对，证明齐全时自动收口，不重发。
SELECT d.id, d.origin_id, d.recipient, d.sending_at FROM public.deliveries d WHERE d.status = 'manual_reconcile' AND d.origin_kind = 'settlement' AND d.payload->>'operation' = 'send' AND d.external_reference IS NULL AND NOT EXISTS (SELECT 1 FROM public.delivery_send_attempts a WHERE a.delivery_id = d.id) ORDER BY d.sending_at;

-- I. 仍为 sending、租约已过且没有 Sent 绑定的寄售派发轮。升级后只读补证可能为仅收件人大小写不同的轮补记绑定，不重发。
SELECT r.contract_id, r.obligation_id, r.round, r.world_id, d.id AS delivery_id, d.recipient, d.sending_at FROM public.consignment_dispatch_rounds r JOIN public.deliveries d ON d.id = r.delivery_id WHERE d.status = 'sending' AND d.lease_expires_at < now() AND NOT EXISTS (SELECT 1 FROM public.delivery_sent_bindings b WHERE b.delivery_id = d.id) ORDER BY d.sending_at;

-- J. 已因证据不符转人工的履约。升级后不会自动恢复，其中仅收件人大小写不同的须人工处理。
SELECT f.obligation_id, f.delivery_id, d.recipient, d.external_reference, f.updated_at FROM public.settlement_obligation_fulfillments f LEFT JOIN public.deliveries d ON d.id = f.delivery_id WHERE f.execution_state = 'manual_reconcile' AND f.last_error_code = 'evidence_mismatch' ORDER BY f.updated_at;

-- K. 收件人已改名、尚未开始发送的关注提醒。升级后不再领取，按已改名退役。
SELECT d.id, d.status, n.recipient, u.username FROM public.deliveries d JOIN public.lot_watch_notifications n ON n.delivery_id = d.id JOIN public.users u ON u.id = n.user_id WHERE d.origin_kind = 'lot_watch' AND d.status IN ('pending', 'claimed') AND u.username IS DISTINCT FROM n.recipient ORDER BY d.created_at;

-- L. 缺固定楼层的已发布论坛主题。升级后改为只读对账，查不到时停在 write_authorization_required。
SELECT auction_id, thread_id, catalog_post_id, system_log_post_id, updated_at FROM public.auction_forum_sync WHERE status = 'published' AND (catalog_post_id IS NULL OR system_log_post_id IS NULL) ORDER BY updated_at;

-- M. 带阻断动作而父记录指针为空的未完成恢复。代码修复不改写存量，须人工处理。
SELECT r.id, r.stage, r.blocking_code, a.kind, a.delivery_id FROM public.settlement_recoveries AS r JOIN public.settlement_recovery_actions AS a ON a.recovery_id = r.id WHERE r.stage <> 'completed' AND r.resolution IS NULL AND r.manual_reconcile_delivery_id IS NULL AND a.execution_state = 'manual_reconcile' AND NOT (a.kind = 'payment_reminder' AND r.stage <> 'payment_overdue');

-- N. 仍在自动重试、已连续失败 10 次的恢复动作。升级后会计入 `recovery_failed` 紧急告警；先按 last_error_code 排除原因。
SELECT a.recovery_id, a.kind, a.execution_state, a.retry_count, a.last_error_code, r.stage FROM public.settlement_recovery_actions AS a JOIN public.settlement_recoveries AS r ON r.id = a.recovery_id WHERE a.execution_state IN ('pending', 'prepared', 'enqueued') AND r.stage <> 'completed' AND r.blocking_code IS NULL AND a.retry_count >= 10 AND a.last_error_code NOT IN ('recovery_evidence_not_observed', 'recovery_recipient_ineligible') AND NOT (a.kind = 'payment_reminder' AND a.execution_state = 'pending' AND r.stage <> 'payment_overdue') AND NOT (a.kind = 'payment_recall' AND a.execution_state <> 'enqueued' AND (r.stage <> 'payment_overdue' OR r.return_mail_id IS NOT NULL));

-- O. 停滞的出价关注事件。预期 0 行；有行时升级后计入投递失败告警。
SELECT count(*) AS stalled, min(occurred_at) AS oldest, max(attempts) AS max_attempts FROM public.lot_watch_events WHERE event_kind = 'bid_accepted' AND status <> 'done' AND (attempts >= 10 OR occurred_at <= now() - interval '15 minutes');

-- P. 收件人已改名的待补寄义务。升级后按 `recipient_unavailable` 退避，改回原名后自动寄出，不会寄给新名字。
SELECT f.obligation_id, f.dispatch_no, f.last_error_code, d.recipient AS frozen_recipient, COALESCE(u.username, o.recipient_game_identity) AS current_recipient FROM public.settlement_obligation_fulfillments AS f JOIN public.settlement_obligations AS o ON o.id = f.obligation_id LEFT JOIN public.users AS u ON u.id = o.recipient_user_id JOIN LATERAL (SELECT c.delivery_id FROM public.settlement_return_cases AS c WHERE c.obligation_id = f.obligation_id AND c.resend_dispatch_no = f.dispatch_no UNION ALL SELECT s.delivery_id FROM public.settlement_unsent_releases AS s WHERE s.obligation_id = f.obligation_id AND s.released_dispatch_no = f.dispatch_no) AS origin ON true JOIN public.deliveries AS d ON d.id = origin.delivery_id WHERE f.execution_state = 'pending' AND f.dispatch_no > 1 AND d.recipient <> COALESCE(u.username, o.recipient_game_identity);

-- Q. 未完成的 runtime 配置命令。预期 0 行；有 pending 行时先在旧版本上重启 Admin 收口，收不了口且怀疑写过文件的先按
--    ops/deploy/RECOVERY.md 核对再升级：升级到含迁移 000182 的版本后，pending 且参数通不过校验的自动记为未生效。
--    unknown 的仍须人工处理，否则 Admin 可能拒绝启动。
SELECT command_id, state, unknown_category, actor_id, occurred_at FROM public.runtime_config_admin_commands WHERE state IN ('pending', 'unknown');

-- R. 寄售相关存量。从未启用寄售的库四项都是 0。
SELECT (SELECT count(*) FROM public.consignment_listings WHERE state = 'available') AS available_listings, (SELECT count(*) FROM public.consignment_offers AS o JOIN public.consignment_listings AS l ON l.id = o.listing_id WHERE l.mode = 'direct' AND l.state = 'displayed' AND o.state = 'accepted') AS accepted_direct_offers, (SELECT count(*) FROM public.mail_quarantine_rechecks WHERE state IN ('queued', 'leased')) AS open_rechecks, (SELECT count(*) FROM public.mail_evidence_envelopes) AS evidence_envelopes;

-- S. 撤回寄还件。升级到含迁移 000180 的版本后，withdrawal_pending、投递 succeeded、returned 为假且卖家已领取的会自动
--    收口，不可撤销；credential_version 与当前邮件会话不同的不会自动收口。从未启用寄售的库是 0 行。
SELECT c.world_id, l.state AS listing_state, p.state AS position_state, f.execution_state, d.status AS delivery_status,
       a.expectation -> 'credential' ->> 'credential_version' AS credential_version,
       EXISTS (SELECT 1 FROM public.consignment_return_intakes i WHERE i.contract_id = c.contract_id) AS returned,
       count(*)
FROM public.consignment_contracts c
JOIN public.settlement_obligations o ON o.contract_id = c.contract_id
JOIN public.settlement_obligation_fulfillments f ON f.obligation_id = o.id
JOIN public.consignment_listings l ON l.id = c.listing_id
JOIN public.consignment_custody_positions p ON p.id = c.position_id
LEFT JOIN public.deliveries d ON d.id = f.delivery_id
LEFT JOIN public.delivery_send_attempts a ON a.delivery_id = d.id AND a.fencing_version = d.fencing_version
WHERE c.kind = 'withdrawal' AND o.obligation_kind = 'withdrawn_return'
GROUP BY 1, 2, 3, 4, 5, 6, 7;

COMMIT;
```

**配置与部署侧**：升级前用新版本的 `auction-cli config check --strict` 检查三个角色的配置；下列情况现在会在停机前或启动时被拒绝：Public 配置的 credential 密钥环与 Admin、Worker 不一致，`[database_pool].max_connections` 在 Public 小于 3 或 Admin 小于 2（默认 16 不受影响），systemd unit 里的 `AUCTION_CONFIG_FILE` 不是绝对路径，敏感 TOML 配了 `admin_otlp_headers` 而 runtime 的 tracing 地址与 `admin.toml` 的 `[tracing].endpoint` 不同（只写在 runtime 的，先把同一地址补进 `admin.toml`）。迁移演练回执的迁移起止时间必须落在它登记的停机时间线之内；不满足的旧回执按[迁移演练](deploy/MIGRATION-DRILL.md)重做。

## 反向代理

[ops/deploy/caddy/Caddyfile](deploy/caddy/Caddyfile)是 Public 与 Admin 站点模板：自动 HTTPS；`/api/v1/ws` 由 `reverse_proxy` 透传；对公网屏蔽 `/metrics`（404）。上游默认 `127.0.0.1:8090` 与 `8091`，可改 Unix socket（同步 listener 的 `mode`、`trusted_unix_proxy` 与组权限）。服务端只采信 `trusted_proxy_cidrs`（或受信 Unix 上游）的 `X-Forwarded-For`。HTTPS 只在 Caddy 或前置 CDN 终止；HSTS 依赖 `X-Forwarded-Proto`，不要在 `header_up` 固定为 `http`。建议 Admin 只对内网或额外认证开放。

模板的几项约定：

- **客户端地址**：全局 `servers` 段把 CDN 的回源地址段列为可信代理，并按 `CF-Connecting-IP`、`X-Forwarded-For` 解析真实客户端；`reverse_proxy` 只把解析后的单个地址写入 `X-Forwarded-For`。可信代理不是访问白名单，只决定是否采信转发头。Cloudflare 地址段变化时同步列表；不经 CDN 的部署可删除该段。
- **压缩**：入口文档与静态资源全部压缩（带指纹的资源由后端提供构建期 brotli 副本，Caddy 只兜底）。接口只压缩后端标了新鲜度（`max-age`）的公开只读响应，让源站到 CDN 这一段不再传未压缩的 JSON；带会话、身份或命令结果的响应是 `no-store`，不压缩。压缩后的 ETag 带 `-gzip`/`-zstd` 后缀，Caddy 在转发条件请求前去掉后缀，后端的 304 再验证不受影响。
- **缓存头**：Caddy 不改写任何缓存头，浏览器与 CDN 的策略完全来自后端（见[docs/contracts/routes.md#缓存头](../docs/contracts/routes.md#缓存头)）。
- 修改后用 `caddy validate --config <文件> --adapter caddyfile` 校验，再 `systemctl reload caddy`。线上文件若另有监控站点等本机专属内容，按模板逐段合并，不要整文件覆盖。

### CDN（Cloudflare）

Cloudflare 默认只按**文件扩展名**决定能否缓存：`.js`、`.css`、`.svg` 等在默认名单里，HTML、JSON、`.ftl` 以及冷回切旧壳才包含的 `.wasm` 不在，后者无论源站发什么缓存头都是 `cf-cache-status: DYNAMIC`。因此只靠默认行为时，所有可缓存 API JSON 与 `.ftl`（以及旧壳 `.wasm`）都会每次回源。后端已经为每个响应单独下发 `Cloudflare-CDN-Cache-Control`（默认 `no-store`，只有明确批准的响应才是可缓存指令），所以可以放心把缓存资格交给规则、把“存不存、存多久”交给源站。

在 Caching → Cache Rules 建两条规则（先匹配先生效，Admin 放前面）：

| 顺序 | 匹配 | 设置 |
| --- | --- | --- |
| 1 | 主机名等于 Admin 域名 | Cache eligibility：Bypass cache |
| 2 | 主机名等于 Public 域名 | Cache eligibility：Eligible for cache；Edge TTL：Use cache-control header if present, bypass cache if not；Browser TTL：Respect origin |

第 2 条生效后各类响应的缓存档位与 `Cache-Control` 取值见[docs/contracts/routes.md#缓存头](../docs/contracts/routes.md#缓存头)：带内容指纹的资源与低频、已结算内容首次 `MISS` 之后 `HIT`；`no-cache` 的入口文档与稳定文件名资源、补偿池汇总、履约进度每次向源站再验证（`REVALIDATED`）；进行中场次的读取、会话、`/api/v1/me/*`、就绪检查、全部写入与错误为 `no-store`（`BYPASS`/`DYNAMIC`）。

进行中场次的读取不进边缘缓存是刻意的：竞价事件之后客户端立即再验证，边缘上哪怕 2 秒的旧副本也会把它答成 304。只要源站指令是 `no-store`，规则再宽也不会缓存它；不要用“Ignore cache-control header and use this TTL”覆盖 `/api/*`。

低频内容的可见延迟：在管理端发布规则或关于、增删黑名单、启停世界，或场次结算之后，公开端最迟在“5 分钟后的第二次访问”看到新内容，单次访问看到的内容最多旧约 65 分钟。这些内容只是公示，准入与金额由服务端即时判定，不受缓存影响。需要立即生效时，在 Caching → Configuration → Custom Purge 按 URL 清除对应接口（如 `https://<Public 域名>/api/v1/rules?lang=zh-CN`；带查询串的接口每个查询串是独立的缓存项），或按前缀 `/api/v1/` 清除。

改名的可见延迟：已结算批次的状态与金额不再变化，但 lots、lot 详情与竞价日志里的领先者与出价人是账号的当前用户名。管理端改名或回滚改名（以及玩家 `rebind` 换绑、论坛身份同步改名）之后，这三类接口最迟在“1 天后的第二次访问”显示新名字，单次访问看到的名字最多旧约 8 天（1 天新鲜期加 7 天先回旧值）；价格历史、补偿池明细与黑名单同样显示当前用户名，按上面的低频延迟更新；履约进度也显示当前用户名，但每次再验证，随下一次读取更新。需要立即生效时，按前缀清除 `/api/v1/auctions/` 与 `/api/v1/lots/`（列表与竞价日志的每个查询串都是独立缓存项，按 URL 清除容易遗漏）；浏览器已保存的副本不受 CDN 清除影响，仍按 1 天到期，且同样遵守 `stale-while-revalidate`：过期后的第一次访问仍可能先显示旧名、再在后台刷新。

其余设置：

- **Rocket Loader：建议关闭**（Speed → Optimization → Content Optimization，或对 Public/Admin 主机名建 Configuration Rule）。它会把入口文档里的模块脚本改写成自己的类型、等自身加载器执行后才启动应用，对纯客户端渲染的单页应用（Solid 或旧壳 WASM）只增加一次往返和延迟；它与其他会注入内联脚本的功能还会被本站 CSP（不允许内联脚本）拦截。构建时 `ci/release/web-bundle.sh` 已给入口模块脚本加上 `data-cfasync="false"`，即使 zone 级开着 Rocket Loader 也不会改写应用脚本；关闭它只是省掉一次无用的 `rocket-loader.min.js` 注入。
- **Early Hints：开启**（Speed → Optimization → Protocol Optimization）。入口文档带 `Link: rel=preload` 响应头，Cloudflare 记住后会在等待源站应答入口文档期间先发 103，浏览器提前取回首屏脚本、模块预加载、样式（回切旧壳时还有 WASM）。
- **Tiered Cache：开启 Smart Tiered Cache**（Caching → Tiered Cache）。访问量小时单个节点很容易没有副本，开启后节点未命中先问上层节点而不是回源。
- **Browser Cache TTL：Respect Existing Headers**；缓存键保持默认（包含查询串），不要启用忽略查询串。
- **SSL/TLS：Full (strict)**。
- **升级静态资源缓存策略**。免清除仅适用于文件名带内容指纹的资源。本版将 `/assets/` 下的稳定文件名资源从一年 `immutable` 改为按内容 ETag 再验证，CDN 中的旧条目仍会沿用旧有效期。新版本就绪后，将按完整 URL 清除一次 CDN 缓存纳入升级步骤，或等待旧条目过期。清除范围为 `/assets/<固定文件名>` 和 `/assets/<子目录>/<固定文件名>` 等无内容指纹的资源，带查询串的 URL 要保留对应查询串。浏览器已保存的副本按旧有效期到期，独立于 CDN 清除。
- **升级改变了公开只读接口的响应形状时**，部署后在 Caching → Configuration 做一次 Purge Everything（或按前缀 `/api/` 清除）：边缘上旧形状的已结算/历史响应最长可保留一天，新页面的严格解码会拒绝它们。

配置后的核对（把域名换成实际值；静态资源文件名取自入口文档 `index.html`，默认 Solid 核对 `.js`/`.css`/`.ftl`/`.svg`，冷回切旧壳时同理核对 `.wasm`）：

```bash
curl -sI https://auction.example.com/ | grep -iE 'cf-cache-status|^link'
curl -sI -H 'Accept-Encoding: br' https://auction.example.com/assets/<名称>.js | grep -i cf-cache-status     # 第二次起为 HIT
curl -sI https://auction.example.com/api/v1/worlds | grep -iE 'cf-cache-status|cdn-cache-control'            # 第二次起为 HIT
curl -sI 'https://auction.example.com/api/v1/auctions/current?world=main' | grep -i cf-cache-status           # 始终 BYPASS/DYNAMIC
curl -s https://auction.example.com/ | grep -c rocket-loader                                                  # 关闭后为 0
```

命中率的上限由请求构成决定：就绪检查、会话与进行中场次的读取必须回源，它们在访问量小的时候占请求的大多数；上述配置解决的是“该缓存的没有缓存”（静态资源与译文、入口文档、世界目录与已结算/历史内容；冷回切旧壳时同样覆盖 `.wasm`）。

## 监控与日志

指标名、label 闭集与口径由[crates/auction-observability/README.md](../crates/auction-observability/README.md)拥有；本节只保留安装、启用与核对命令。

### 健康检查

Public/Admin：`GET /health/live`、`GET /health/ready`（数据库按迁移模式校验、审计门禁通过；Public 另要求 realtime relay 新鲜；默认一秒进程缓存）。Worker：control socket 的 `GET /v1/health/ready`（与 Public/Admin 同一数据库/审计模式判定），例如 `curl --unix-socket /run/hv-auction/worker/control.sock http://localhost/v1/health/ready`（调用者须在 peer allowlist 中）。分体部署用 `auction-cli service status` 汇总。三个角色每 10 秒写心跳（TTL 30 秒），Admin 仪表盘将过期心跳显示为缺失；`/v1/external-accounts` 只是只读诊断快照，不参与就绪或审计裁决。

### 指标

Public/Worker 的 `metrics.enabled` 来自 common；Admin 使用 runtime 时只有 enabled 由 runtime 覆盖，地址与拒绝策略仍来自 common。附加出口的行为见[docs/contracts/routes.md#三角色附加指标出口loopback-tcp](../docs/contracts/routes.md#三角色附加指标出口loopback-tcp)，字段见[ops/config/README.md#commontoml](config/README.md#commontoml)。绑定或服务失败只降级采集（日志 `kind=metrics_bind_failed` 等），scrape 不查询数据库或外部服务；Caddy 的公网 `/metrics` 404 规则继续保留，采集不经过反代或 Cloudflare。

#### Prometheus 与 exporter（用户安装）

以下安装由用户执行，仓库静态门禁不代替；模板按约 1.9 GB 内存、有限磁盘的小型单机取值，先保留 15 天。

1. **固定版本与账号。** 安装 Prometheus、node_exporter、postgres_exporter，记录来源与版本；建立系统账号 `prometheus`、`node_exporter`、`auction_metrics`。数据库角色由 DBA 执行（库名换成实际目标）：

   ```sql
   CREATE ROLE auction_metrics LOGIN
     NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS
     CONNECTION LIMIT 2;
   GRANT CONNECT ON DATABASE auction TO auction_metrics;
   GRANT pg_read_all_stats TO auction_metrics;
   GRANT EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() TO auction_metrics;
   ALTER ROLE auction_metrics SET default_transaction_read_only = on;
   ALTER ROLE auction_metrics SET statement_timeout = '2s';
   ALTER ROLE auction_metrics SET application_name = 'auction-postgres-exporter';
   ```

   不授予应用表读写、对象所有权或整个 `pg_monitor`；查询只导出聚合。优先 Unix socket peer 认证（`pg_hba.conf` 允许 `local auction auction_metrics peer`），密码只放私有凭据文件。
2. **配置与 unit。** 从仓库根复制并核对路径、用户与权限；`postgres-exporter.env` 设 root owner、`auction_metrics` group 与 0640：

   ```bash
   install -d -m 0755 /etc/prometheus
   install -m 0644 ops/monitoring/prometheus.yml.example /etc/prometheus/prometheus.yml
   install -m 0644 ops/monitoring/auction-recording.rules.yml /etc/prometheus/auction-recording.rules.yml
   install -m 0644 ops/monitoring/postgres-queries.yml.example /etc/prometheus/postgres-queries.yml
   install -m 0644 ops/monitoring/prometheus.service.example /etc/systemd/system/auction-prometheus.service
   install -m 0644 ops/monitoring/node-exporter.service.example /etc/systemd/system/auction-node-exporter.service
   install -m 0644 ops/monitoring/postgres-exporter.service.example /etc/systemd/system/auction-postgres-exporter.service
   ```

   自定义查询须按安装版本的配置接口接入；用 `promtool check config` 核对后 `systemctl daemon-reload` 并启用三个监控 unit（与 Auction 角色没有 Requires 关系）。
3. **启用出口。** 在 common 开启 metrics 并填三个地址（Public `127.0.0.1:19100`、Admin `19101`、Worker `19102`）；有 Admin runtime 时另设 `metrics.enabled = true`。重启后 `ss -ltnp` 确认只绑定 `127.0.0.1`。
4. **采集核对。** 在部署主机直接请求各 `/metrics`（不附转发头），确认 `up{job=~"auction-public|auction-admin|auction-worker|node|postgres"} = 1`，且 exporter、WAL 大小、autovacuum、长事务与锁等待采集持续更新。SSH 隧道 `-L 19090:127.0.0.1:9090` 查看；`auction-alerts.rules.yml.template` 含占位，**不加入 `rule_files`**。采集失败先核对二进制路径、`EnvironmentFile` 权限与 peer 认证，不要把指标端口暴露到公网。回退：删除对应 `*_loopback_listen_address` 并重启角色，或关闭 `metrics.enabled`；转发拒绝须改 common 的 `reject_forwarded_requests = false` 并重启。

### 审计就绪影子观察

默认 `[readiness] audit_failure_mode = "shadow"`、`cache_enabled = true`：shadow 保持旧就绪判定及心跳全部失败累计，同时在数据库检查成功后比对审计门禁；classified 只由 permanent + unknown 失败阻断，须经影子观察后由用户显式切换；`legacy` 仍可选。分类字典见[crates/auction-storage/README.md#审计失败与就绪](../crates/auction-storage/README.md#审计失败与就绪)。

1. 先确保指标采集可见：Public/Worker 取 common，Admin 有 runtime 时另查开关，Worker 从 control socket 抓取。
2. 用户把 common 基线改为 `shadow` 并受控重启，或在线设置 `readiness_audit_failure_mode=shadow`。日志 target `auction::storage::audit_health` 只在 `log_filter` 追加 `,auction::storage::audit_health=warn` 时输出分类（关闭用 `=off`）。
3. 用下列 PromQL 核对：影子期差异只允许 transient，permanent/unknown 必须为零，且必须有对应分支样本；无样本不算通过，不得为取样连接生产库或制造故障。
4. 审阅证据后在线切 `classified`；修改 common 基线仍需受控重启，系统不自动切换。
5. 回退：set `shadow` 或 `legacy`、`readiness_cache_enabled=false`；clear 只回 TOML 基线（默认 shadow）。不提供清零接口或试探审计。

```promql
sum by (instance, class, sqlstate_class, kind) (auction_audit_write_failures_total)
sum by (instance, class) (increase(auction_readiness_shadow_mismatch_total[1h]))
sum by (instance, branch) (increase(auction_shadow_evaluations_total{owner="audit_readiness"}[1h]))
sum by (instance) (increase(auction_shadow_mismatch_total{owner="audit_readiness"}[1h]))
auction_audit_readiness_blocked
sum by (instance, outcome) (rate(auction_readiness_cache_requests_total[5m]))
sum by (instance, result) (rate(auction_readiness_checks_total[5m]))
histogram_quantile(0.95, sum by (instance, le) (rate(auction_readiness_check_duration_seconds_bucket[5m])))
```

### Sent 发送基线影子观察

默认 `[worker.mooglemail] sent_baseline_mode = "shadow"`：旧完整排除集唯一裁决，水位分支复用同一读取轮次的页面，不执行额外 POST。四族指标口径见[crates/auction-observability/README.md#sent-发送基线局部影子指标](../crates/auction-observability/README.md#sent-发送基线局部影子指标)。

1. 保持 shadow，按 world 与 branch 核对四族样本与共享框架样本；零值或无样本不算通过。
2. Sent MID 语义的浏览器只读核实需另行授权，分别查看 main/isekai；只读 Sent 列表，不打开未读邮件或登录 key 邮件，不为采样发信或删除邮件。
3. 观察 7–14 天并至少覆盖一个含 Final 与结算的完整场次；正常可比较样本差异必须为零，超时/取消/窗口不一致样本单列。`cache_boundary_delta`、`invalid_mid/order_violation/anchor_changed/scope_changed/response_hint_conflict` 等前提异常未解释时不得切换。
4. 通过后由用户把 TOML 改为 `watermark` 并受控重启（不接入在线开关）；回退 `full`。完整扫描仍有 100 页上限，找不到 Sent 不等于未发送，绝不自动重发；换回旧二进制前移除其不认识的新字段。

```promql
sum by (instance, world, branch) (increase(auction_mooglemail_sent_baseline_shadow_evaluations_total[24h]))
sum by (instance, world, class) (increase(auction_mooglemail_sent_baseline_shadow_mismatch_total[24h]))
sum by (instance, world, reason) (increase(auction_mooglemail_sent_baseline_shadow_uncomparable_total[24h]))
sum by (instance, world, phase, reason) (increase(auction_mooglemail_sent_baseline_fallback_total[24h]))
```

### SLI 基线与容量观察

`[metrics] sli_snapshot_enabled` 默认 false，Admin runtime 不覆盖；TOML 基线须启动加载，已有有效 metrics 后可由用户在线设置：

```bash
auction-cli --config-dir /etc/auction switch list
auction-cli --config-dir /etc/auction switch set metrics_sli_snapshot_enabled true \
  --command-id <稳定UUID> --expected-revision <list中的版本> \
  --no-expiry --actor <操作者说明> --reason <非敏感原因>
```

数据库覆盖在下一次五秒刷新应用，汇总按六十秒唤醒，因此还要等待下一轮成功快照；默认禁用不发 SLI SQL，metrics 未启用或无数据库时不建任务。用 `auction_runtime_switch_effective_value{role="worker",switch="metrics_sli_snapshot_enabled"}`、`auction_sli_snapshot_enabled`、`auction_sli_snapshot_available`、`auction_sli_snapshot_age_seconds`、`auction_sli_snapshot_refreshes_total` 核对：available=0、age=-1 表示尚未成功，不能当作业务延迟为零；关闭开关也保留最后值。`busy` 表示没有空闲池连接、`limited` 表示候选超过 10000（整轮不发布截断统计），timeout/storage/invalid_data 只降级采集。完整口径见[crates/auction-observability/README.md#sli-与容量基线](../crates/auction-observability/README.md#sli-与容量基线)。

复制并加载 `ops/monitoring/auction-recording.rules.yml`，用 `promtool check rules` 与 `check config` 核对后由用户重载。`auction-alerts.rules.yml.template` 含占位，**不加入 rule_files**。记录规则：

```promql
auction:sli_bid_http_p99_seconds:5m
auction:sli_realtime_push_p99_seconds:5m
auction:sli_bid_conflict_abort_ratio:5m
auction:sli_final_bid_retry_exhausted_since_start
auction:sli_final_bid_commands_per_second:last_snapshot
auction:sli_final_bid_peak_per_second:last_snapshot
auction:websocket_connections_peak:7d
auction_sli_pending{flow="slow_proxy_execution"}
sum by (flow, world) (auction_sli_window_samples)
```

Final 耗尽原始累计非零即提前评估同场热点改造。WS 峰值是采样下界，数据库单秒峰值是已接受命令基线，都不是压力测试能力；历史邮件、提醒、结算与慢速 tick 的派生窗口以 unknown/incomplete 与 flow_available 明示，不报告零延迟或 SLO 已达标。所有 SLO 与容量目标保持占位，基线观察后由用户确认；回退在线 set false，clear 只回 TOML 基线。

### 运维告警

`[worker.operations_alert]` 的扫描与主动通知已拆分：`scan_enabled`（默认 true）让 Worker 定期扫描并写入告警台；`notify_enabled`（默认 false）才通过 MoogleMail 发送告警邮件，启用时还需要 MoogleMail 已启用且收件人在同一世界。Worker 扫描九个来源：`process`、`delivery`、`fulfillment`、`recovery`、`mail`、`credential`、`lifecycle`、`forum`、`notification`；`reconciliation` 由资产对账报告产生。

主机侧另有两个来源由 `auction-cli alert report` 报告（timer 示例见 `ops/deploy/systemd/auction-alert-report.{service,timer}.example`）：`backup`（备份目录容量低于 `[backup]` 水位、最近一次定时备份终态不是 `completed`）与 `wal`（WAL 暂存段超过 30 分钟仍未上传）。Worker 无法读取主机文件系统，因此不扫描这两个来源；同一事实重复提交是幂等 upsert。

同一信号有冷却时间（默认 30 分钟），通知按窗口合并。需要立即处理的种类沿用冷却后重复通知；付款逾期、待重列、队列延迟、论坛主题发布失败与非结算通知失败属于自动重试/自动推进的等待类，24 小时内最多合并为一封每日摘要。观察窗口是代码常量：收件轮询停滞与生命周期宽限各 15 分钟、队列延迟 10 分钟、账号持续忙 15 分钟、WAL 暂存积压 30 分钟；Sent 与论坛远端页数在达到该次扫描观察携带的有效上限的 80% 时告警。告警种类、来源与范围是数据库 CHECK 闭集（涉及迁移 005、015、020、085、091、095、099、101 等），新增来源必须随迁移扩展并按迁移兼容登记规则声明等级。每个来源的处置步骤见[告警处置手册](#告警处置手册)。

### 告警台与 Admin 仪表盘

告警台在 `scan_enabled = true` 时始终可用，列出活动与历史告警（`active`/`resolved`/`all`），表头锚点对应上文处置表。确认只追加操作者事实；静默只把重复通知推到到期时间，不关闭告警也不延长截止；恢复后再出现属于新周期。告警台只显示安全分类（kind/source/scope/计数）。仪表盘展示进程与 Worker 状态、邮箱轮询、realtime 滞后、凭据健康、投递/履约/恢复积压（区分等待付款与等待前置；已寄出、只等收件人在游戏内领取的义务单列为“等待领取”，主计数是寄出时长达到长期未领取阈值的件数，另显示总等待数、寄出后最久等待天数与最近一次 Sent 读取失败数，不计入积压；有超期件时列出“长期未领取清单”：寄出最早优先、最多 20 条，逐项给出场次与 lot、装备、类别、收件人、寄出时间、已等待天数与最近一次读取是否失败）、告警状态与资产对账（缺失装备、待付缺口与只展示的在途装备、在途货款）。资产对账报告缺失时显示不可用，不用空数据冒充无差异；外部账号仅在 Worker control 快照整体不可用时标为不可用。

### 日志

- 所有进程向 stdout 输出 JSON 日志（无 ANSI），由 journald 收集：`journalctl -u auction-worker -o cat | jq`。
- 过滤器由 `common.toml` 的 `log_filter` 控制（默认 `info,<服务名>=debug`）：逗号分隔的 `级别` 或 `target=级别`，只按 target 前缀与级别过滤，语法见[ops/config/README.md#commontoml](config/README.md#commontoml)。
- 日志只包含安全分类与标识（命令 ID、拍卖/lot/义务 ID、错误码），不含连接串、Cookie、密钥、登录 key 或邮件正文。
- 可选 OTLP/HTTP tracing：在角色文件 `[tracing]` 启用，导出头只能写在敏感文件的 `*_otlp_headers` 中（进程环境中的 `OTEL_EXPORTER_OTLP_*HEADERS` 会导致拒绝启动）。

### 安全错误与未持久化指标

日志 target 为 `auction::diagnostics`：`kind` 是简短 owner，`phase` 是语义步骤，`safe_kind` 是安全错误类别；同一二元组只表示同一种原因，禁止序号和模块路径。不同原因不修改持久化 defer reason/失败码，旧版本仍能读取与恢复原事实。`kind` 与 `phase` 是源码中的固定字面量（`record_error` 及各 crate `diagnostics`/`safe_diagnostics` 包装的参数），本手册不维护清单：线上按 `.fields.kind` 聚合实际出现的值，需要完整集合时在源码中枚举这些调用（标签不是调用字面量参数的位置见[crates/auction-integrations/README.md#安全错误记录](../crates/auction-integrations/README.md#安全错误记录)）。

HTTP 用 `.fields.route`（路由模板）与 `.span`/`.spans` 的 request_id 过滤，不用原始路径或请求头。Sent 回退看 `mooglemail_baseline` 的 `fallback_before_send`/`fallback_after_send`；HTTP 就绪看 `http_readiness`；Storage 审计分类仍用 `auction::storage::audit_health`。去重汇总位于 `auction_observability::log_dedup`（固定 kind/phase/safe_kind 与 suppressed_count，汇总不保存业务标识）。不要打开原错误正文、Cookie 或 URL 日志；配置回退沿用 `log_filter`。

无对应持久处置的失败计 `auction_worker_unpersisted_error_total{loop,kind}`：`sum by (loop, kind) (increase(auction_worker_unpersisted_error_total[15m]))`。它与轮次 error、持久重试计数分别解释，不能相加推断失败义务数；提交未知计入但不授权重发。口径见[crates/auction-observability/README.md#未持久化错误](../crates/auction-observability/README.md#未持久化错误)。

### COD 实收资金化诊断

COD 实收资金化诊断使用独立 target `auction::settlement::funding_diagnostics`。默认 `info,<服务名>=debug` 已包含其 WARN；自定义过滤器屏蔽该 target 时，在 `log_filter` 末尾追加 `,auction::settlement::funding_diagnostics=warn`（关闭用 `=off`），修改后按停机门禁重启。先按 target 收窄，只输出义务/投递/命令标识、`stage`、`safe_kind`、`cause_kind`、`defer_reason` 与 `outcome`：`jq` 模板见[crates/auction-observability/README.md#未持久化错误](../crates/auction-observability/README.md#未持久化错误)。辅助只读诊断只在原授权查询无行时同事务执行，250ms 超时或任一失败归回原泛化拒绝；分类字典与辅助 SQL 语义见[crates/auction-application/README.md#错误诊断](../crates/auction-application/README.md#错误诊断)与[crates/auction-storage/README.md#授权查询无行的只读诊断](../crates/auction-storage/README.md#授权查询无行的只读诊断)。

线上证据核对只选必要标识、状态、时间与布尔比较结果，区分重放、业务拒绝、已确认回滚、未确认结果与 defer 持久化失败；不导出 UID、金额、正文、payload、metadata 或摘要。确认根因后另行批准修复，不据诊断修改人工 Sent、更正原失败命令或自动重发。

## 数据库连接预算与启用顺序

先用 `auction-cli config check --strict` 查看 `database_budget`，再决定是否启用服务超时。字段、默认值下的计划合计与余量，以及并行 CLI、备份池与外部会话的重叠边界见[数据库连接分档](config/README.md#数据库连接分档)；增加实例、维护命令或 exporter 前须重新核对。

启用顺序：默认 profiled、服务超时关闭，先完成指标采集并观察完整场次，影子观察须覆盖 Final 与结算；用户审阅后显式把 readiness 切为 classified（默认 shadow）；用户填写 acquire 2000ms、statement 5000ms、lock 1000ms 后启用超时（idle 默认 0）；经[停机时段保护](#停机时段保护)重启使全部池和长期会话一致。回退先关超时并重启，再考虑 readiness 回 shadow/legacy；`legacy` 为池 16、acquire 30 秒的完整旧路径。重启同样受停机门禁约束。

## 告警处置手册

每个来源对应一行；告警正文只含安全分类与计数。<a id="alert-runbook-process"></a><a id="alert-runbook-delivery"></a><a id="alert-runbook-fulfillment"></a><a id="alert-runbook-recovery"></a><a id="alert-runbook-mail"></a><a id="alert-runbook-credential"></a><a id="alert-runbook-lifecycle"></a><a id="alert-runbook-forum"></a><a id="alert-runbook-notification"></a><a id="alert-runbook-backup"></a><a id="alert-runbook-wal"></a><a id="alert-runbook-reconciliation"></a>

| 来源 | 现象与处置 | 恢复判定 |
| --- | --- | --- |
| process | `service_missing`/`service_degraded`、`audit_failure` 增长：`systemctl status auction-{public-api,admin-api,worker}`，核对 `/health/ready` 与 `auction::*` 日志；Worker 反复退出先停 unit，按[Panic](#panic-排障)与[告警处置手册](#告警处置手册)的 recovery 行定位。三角色同时降级多为数据库问题：查 PostgreSQL、`statement_timeout` 与[连接预算](#数据库连接预算与启用顺序)。 | 连续两轮均 `ready`，`audit_failure` 不再增长 |
| delivery | `delivery_pending`、`delivery_manual_reconcile`、`delivery_returned_mail`、`queue_latency`：在 Admin“投递队列”按状态过滤，人工对账/退信按[日常运维](#日常运维)处理，绝不自动重发；结算退件 Take 投递（来源 `settlement_return_action`）不计入投递积压、失败与人工对账，由结算退件告警承担，见[结算退件处理](#结算退件处理)；寄售处置与寄售退件接管的 Take 投递（来源 `consignment_disposition`）计入投递积压与人工对账，退件接管的 Take 按[寄售退件的人工解除接管](#寄售市场的停用与恢复)的“接管后跟踪”清点核对；`queue_latency` 检查 Worker、账号忙与 `request_timeout_seconds` 是否超过停机预算。 | 积压与最老年龄低于阈值，已领取行终态 |
| fulfillment | `fulfillment_backlog`、`fulfillment_failed`、`fulfillment_manual_reconcile`、`fulfillment_collection_overdue`：在结算报表看义务状态，失败项核对 `last_error_code`，人工对账与投递同源。积压只统计尚未寄出的工作；已寄出、只等收件人领取的义务在仪表盘“等待领取”分组（原投递的系统退件已被恢复流程消费的交付不在其中，也不算积压，按恢复记录处理），其中“最近一次读取 Sent 失败”（`last_error_code = evidence_unavailable`）只说明读不到、不代表未领取，日志按[安全错误与未持久化指标](#安全错误与未持久化指标)区分 `read_sent_receipt`（读取失败）与 `wait_asset_collection`（已读到、未领取）；已寄出的投递不得重试或重发。`fulfillment_collection_overdue`（每日摘要级）表示有等待领取的寄出时长达到 `fulfillment_collection_overdue_age_seconds`（默认 72 小时），计数是达到阈值的件数（超期件数），年龄是最久一笔的寄出时长，仪表盘“长期未领取清单”逐项列出（最多 20 条）：资产仍在已寄出的邮件里，只需在游戏内核对 Sent 的 Read 列与附件并联系收件人；系统不会自动重发、撤回或改写义务，手工重发等于重复付款；`settlement_return_pending`、`settlement_return_quarantined`、`settlement_return_take_unknown`：在 Admin 结算退件页按案件处理——已绑定的选择领回补寄、领回代管或留箱结案，`untrusted` 只能标记已核对，`unbound` 可标记已核对或提交只读重新核验；`take_unknown` 按详情 `take_unknown_reason` 与指引处理，只有 `assets_claimable` 且自动重排用满时才出现“再次领回”，其余等原会话观察或系统可验证的领取证明（投递台不能对该 Take 人工重试或声明结果） | 义务 `satisfied` 或进入人工决定，年龄回落；长期未领取在超期件全部领取或离开等待领取（超期件数回落到 0）后解除；退件告警在案件全部结案后由扫描关闭，`settlement_return_take_unknown` 按原因作用域随原因改变或结案关闭，确认或静音不改变案件 |
| recovery | `recovery_payment_overdue`、`recovery_payment_mail_unsent`、`recovery_relist_pending`、`recovery_failed`、`recovery_manual_reconcile`、`balance_low`、`evidence_stale`、`account_busy`：付款邮件未证明时先核对投递与 Sent，不能重发或改期限；提醒后 24 小时仍未付款会被判定违约并自动召回付款邮件（`payment_recall`），召回失败或停在人工核对时可在 HV 手工召回，退件到达后系统自动接续（结果未知的召回投递随退件消费自动收口为成功，之后 Bot 自己取回装备、拉黑买家并寄回卖家，不需要人工领取）；账号忙停止人为触发并等待退避，超过 15 分钟查第二个 Worker/CLI；余额与 evidence 分别补 Credits 或恢复页面读取。`recovery_failed` 除终态失败的动作外，也计入仍在自动重试、但已连续失败 10 次的动作（默认重试间隔下约 10 分钟；等外部结果与买家不可收信属于正常等待，不计）：系统不会转人工，也不停止重试；在只读事务中按 `SELECT action.recovery_id, action.kind, action.execution_state, action.retry_count, action.last_error_code FROM public.settlement_recovery_actions AS action JOIN public.settlement_recoveries AS recovery ON recovery.id = action.recovery_id WHERE action.execution_state IN ('pending','prepared','enqueued') AND recovery.stage <> 'completed' AND recovery.blocking_code IS NULL AND action.retry_count >= 10 AND action.last_error_code NOT IN ('recovery_evidence_not_observed','recovery_recipient_ineligible')` 查出动作，按 `last_error_code` 与 Worker 日志排除原因（`recovery_delivery_unavailable` 先核对 MoogleMail 是否已停用），原因消除后下一轮自动继续。 | 两世界余额与 evidence 为 `ok`，逾期/重挂归零 |
| mail | `mail_poll_stalled`、`mail_sent_page_limit_approaching`：核对 `mail_poll_state` 的 `last_poll_at`、`consecutive_failures`、`paused`；页数告警在硬上限 100 内提高 `maximum_pages` 或清理旧 Sent，不能把前缀扫描当完整枚举；Cookie 失效按 credential 处理。 | 成功轮询后 `last_poll_at` 前进、失败数归零 |
| credential | `credential_invalid`（`mail_cookie`/`external_api`）：Admin“Cookie 池”录入新值并停用旧值（每种 kind 只能一个 active）或 `credential import`，再 `service restart`；疑似账号被盗按[游戏页面变化与账号风险](#游戏页面结构变化与账号风险)处理。 | 当前行不再是 `invalid`，收件与论坛写入恢复 |
| lifecycle | `auction_phase_overdue`、`proxy_expiry_overdue`、`season_obligations_pending`：确认 Worker 生命周期循环运行且未被结算长期占用；前两者由 Worker 推进，换季义务到边界后由提醒与人工收口；Final 期间故障只告警、不延长截止。`auction_phase_overdue` 也统计计划结束时间已过仍未开拍（草稿或预览中）的轮次：这类场次不会再被预览或开拍。启用周排期且世界在排期范围内时，从未有过任何 lot（已撤回的也算）的草稿由 Worker 自动取消并建下一期；其余情形——未启用周排期或世界不在排期范围、草稿名下有过装备（含已全部撤回）、已进入预览——都不会自动处理，须在 Admin 场次页取消（装备按取消流程退还）或改期到未来时间。已进入预览的过期场次还会让该世界所用邮箱的收件轮询一直保持 Worker 暂停（共用该邮箱的其他世界的投稿、注册、换绑与退件邮件一并停收，`mail_poll_stalled` 不统计已暂停的邮箱），取消后恢复，改期到距新开拍时间 2 小时以上时也先恢复、到新开拍前 2 小时再暂停；管理员期间手动暂停过的不会被恢复），应尽快处理。 | 场次进入 Final/结算、到期代理完成，计数归零 |
| forum | `forum_sync_failed`、`forum_message_failed`、`forum_topic_page_limit_approaching`：`auction-cli forum recovery` 查看写入未知与失败主题，修正原因后重启 Worker 会各重试一次，处理办法见[docs/guide/forum.md#写入安全](../docs/guide/forum.md#写入安全)（开拍前已取消的场次，以及已结算且从未建过主题或未启用终态刷新的场次，不计入 `forum_sync_failed`，但仍列在 recovery 中）；`pm list`/`pm reconcile` 处理私信（进入人工对账说明可能已发出）；页数告警确认硬上限与主题拆分需求。 | 主题 `published`、私信 `succeeded` 或人工对账完成 |
| notification | `notification_delivery_failed`、`notification_postage_insufficient`：邮资不足时补充 Bot Credits 后在“投递队列”重试，补足前不要反复重试。`notification_delivery_failed` 同时计入停滞的出价关注事件（发生超过 15 分钟仍未处理完，或已处理 10 次仍未成功）：同一拍品的事件按顺序处理，最早的一条失败会挡住其后的全部被超提醒与自动标记，系统不跳过事件。投递队列里没有失败项时，在只读事务中查 `SELECT lot_id, event_id, status, attempts, last_error_code, occurred_at FROM public.lot_watch_events WHERE event_kind = 'bid_accepted' AND status <> 'done' ORDER BY lot_id, state_version`，按每个拍品第一条的 `last_error_code` 与 Worker 日志 `lot watch event processing failed` 排除原因（次数为 0 且整体积压时检查 Worker）；原因消除后自动按序补发，不要手工改事件状态。 | 失败与最老年龄归零、无停滞事件，新通知可寄出 |
| backup | `disk_capacity_low`、`backup_failed`、`restore_drill_overdue`、`source_unavailable`：`df -h /var/backups/auction`；终态与失败阶段见 `<state-dir>/receipts/<run_id>.json`，回执只有阶段与固定错误码；具体原因看 `journalctl -u auction-backup` 中同一 `run_id` 的 `detail=` 行（单行、已脱敏、最多 512 字符，另有 pg_dump/pg_restore 自身输出），见[定时备份](../apps/auction-cli/README.md#定时备份)；演练逾期按[从 R2 取回并演练恢复](deploy/RECOVERY.md#从-r2-取回并演练恢复)完成并把回执复制到演练目录。 | 一次 `completed` 且空间满足字节与比例下限 |
| wal | `wal_upload_stalled`、`source_unavailable`、`wal_offsite_disabled`：核对 `journalctl -u auction-wal-upload` 与 `wal upload` JSON，检查 R2 凭据、bucket lock 与网络；积压会阻塞 PostgreSQL 回收，优先处理。`wal_offsite_disabled` 只是报告跳过项。 | `wal upload` 为 `completed` 且暂存无超阈段 |
| reconciliation | `custody_drift`、`solvency_shortfall`、`reconciliation_stale`、`source_unavailable`：`db asset-reports` 读取最近报告并按 `missing_samples.reason` 核对 Armory 与 delivery；`db report-solvency` 重算并核对余额状态。已成功寄出的装备与已支出、且寄出不晚于余额观察的货款/退款在 v2 报告中单列为在途（`in_transit_*`），不计为缺失或待付；寄出晚于余额观察的支出仍计入待付，等下一次余额观察后再移出。寄出后转人工核对或失败的单列为在途待核对（`in_transit_review_*`），按 fulfillment 行的人工核对处理，不得据此重寄或重付；成交撤销后已由恢复收回的装备不再列为在途，按恢复去向计入应持（缺失样本原因 `recovery_relist_pending`、`relisted_draft`），已撤销的卖方货款不计入待付；在途长期不收口按 fulfillment 行的等待领取处理。报告只读，不授权转账、退款、重发或转移；Armory 只扫描七个 organize 分类，未命中不代表装备不存在。 | 下次报告无差异且年龄在阈值内 |

### 游戏页面结构变化与账号风险

- 页面结构变化（装备分组、Sent 列表、固定楼层标记）：表现为 `mail_poll_stalled`、协议漂移的投递失败或论坛同步失败。先保存脱敏页面样本，再按对应来源处置；不要放宽解析或改用人工确认绕过证据。
- 账号被盗或被封：立即停止 Worker，停用该 Cookie 与相关 key，替换为新账号凭据；同时核对 Sent 与论坛是否出现未知写入，结果未知的一律转人工对账。
- 恢复判定：结构与登录恢复正常，且不再出现新的协议漂移失败。

### 邮件收件整页卡住（单封邮件）

`mail_poll_stalled` 持续、同一世界的游标长时间不前进，且排除了凭据失效与页面整体结构变化（后者所有详情同时失败，不是单封问题，见上节）后，可能是某一封非寄售形状邮件的严格详情解析或处理确定性失败，或其发件人被白名单拒绝。系统不会自动越过任何邮件。

1. `auction-cli mail poll-status --world <world>`：看 `consecutive_failures`、`last_failure_code` 与待读窗口。
2. 定位 MID：Worker 日志里整页读取中止时有 `external_mail_id` 字段（消息“详情读取或解析失败，整页读取中止”，只含世界、MID 与错误分类）；也可用日志中的 `evidence_id` 执行 `mail export-evidence` 看解析失败原因。待读窗口可能含多封邮件，日志没有给出 MID 时（例如失败发生在列表阶段，或诊断归档未启用）本入口无法定位，也不适用——此类按“页面结构变化”处置。
3. 确认是单封确定性失败后，先演练再写入：`auction-cli mail skip-message --world <world> --mid <MID> --reason-code <码> --reason '<单行说明>' --actor <ID> --command-id <UUID> --acknowledge-attachments-remain`，确认输出后加 `--apply --confirm 'SKIP MAIL <world>/<MID>'`。
4. 在 Admin 触发一次轮询；此后该邮件以 `decision_code=mail_operator_skipped` 的 rejected 入站事实出现在“收件审核”，游标越过它。

注意：被跳过的邮件若带附件，附件仍留在游戏邮箱，系统不会 Take、退回或重发，也没有新告警，必须在游戏内人工处置；寄售形状的邮件不能这样跳过（Worker 不会过滤），确认非寄售形状后再用；系统结算退件（发件人 `MoogleMail`、主题 `[RTS] Auction …`）可以跳过，跳过后它不会被恢复流程消费，装备或 Credits 须在游戏内人工取回并人工对账。结果未知时用同一 `--command-id` 原样重试。

## 日常运维

| 任务 | 做法 |
| --- | --- |
| 更换外部 Cookie | Admin “Cookie 池”录入新凭据并停用旧凭据（每种 kind 同时只能一个 active），或 `auction-cli credential import`；然后重启 Worker（分体部署用 `service restart`） |
| 轮换装备数据密钥 | 停机窗口内演练、重封并核对三处来源，见[装备数据密钥轮换](#装备数据密钥轮换) |
| 停用或恢复寄售市场 | 停止旧写入角色，调整共用配置后按顺序重启，见[寄售市场的停用与恢复](#寄售市场的停用与恢复) |
| 暂停/恢复收件 | Admin 仪表盘或“收件审核”页；恢复轮询不绕过场次冻结的赛季收件门禁，见[docs/business-rules.md#赛季早鸟期auctionscheduleearly_bird](../docs/business-rules.md#赛季早鸟期auctionscheduleearly_bird) |
| 结果未知的投递 | Admin “投递队列”按动作与证据人工对账；主动 Send 禁止仅凭外部引用人工确认成功，须由冻结的精确 Sent 证明恢复。未找到 Sent 不证明未发送。寄售派发轮见[寄售派发结果未知的收口](#寄售派发结果未知的收口) |
| 恢复确认 | Admin “结算报表”中确认 `reclaimed` / `cancelled` / `equipment_recovered`；付款截止与跨赛季重列限制见[4 恢复付款超时与拒收](../docs/guide/settlement.md#4-恢复付款超时与拒收)。确认返回 `recovery_send_unattributed`，或 Worker 自动重寄/退回卖家以报表阻断码 `recovery_evidence_mismatch` 停下且有审计 `recovery.send_attribution_blocked`，表示退件不能唯一归属到原投递的一次发送（可能有另一封邮件仍在对方手里）：报表的证据列显示具体原因（`send_attribution_blocker`）。Worker 每 10 分钟按持久事实复核一次，Sent 恢复为每一次可能外达的发送补上远端 MID、且与已消费的退件一一对应时自动解除（审计 `recovery.send_attribution_released`，`rule=sent_mid`）并继续推进；仍不成立时按投递详情的冻结发送尝试与 Sent 人工核对，系统不提供绕过的确认入口。原付款投递在退件之前被重新排队而停在待发时不再阻断，收口时由恢复流程终结为 `failed/recovery_superseded`（投递台只在扩展投影中列出）或由自动重寄接替 |
| 结算退件 | Admin “结算退件”页（`/settlement-returns`，侧栏显示未结案待办数）按案件处理，动作只在详情页按服务端给出的允许动作确认后提交，处理流程见[结算退件处理](#结算退件处理)；代管与留箱结案的资产用[结算退件代管查询](#结算退件代管查询)只读核对，偿付报告单列代管负债 |
| 论坛写入未知与私信对账 | `auction-cli forum recovery` 查看，必要时 `forum authorize-retry`；私信用 `pm list` / `pm reconcile`，核对只看论坛 Sent 最新 8 页，对账完成前不要清空 Sent |
| 规则与“关于”发布 | Admin “规则内容”“关于内容”页（内容直接写入数据库，没有文件导入） |
| 查看部署历史 | `auction-cli service receipt list` / `service receipt show <receipt_id>`；回执由 `service start/restart` 与 `deploy`/`rollback` 追加，含程序摘要、迁移版本、恢复点、操作者与时间 |
| 修改运行参数 | Admin “参数配置”页（校验后原子写入 runtime 文件），随后重启相关角色生效 |
| Bot 资金账户 | `auction-cli funds preview` 可在线只读执行；开户或现金对账写入前须先停止 Worker，见[docs/guide/settlement.md#bot-内部履约与资金账户](../docs/guide/settlement.md#bot-内部履约与资金账户) |
| 导出邮件诊断证据 | `auction-cli mail export-evidence <evidence-id> --output <文件>` |
| 人工跳过卡住收件的单封邮件 | `auction-cli mail poll-status` 定位，再 `mail skip-message`，步骤见[邮件收件整页卡住](#邮件收件整页卡住单封邮件) |
| 数据保留与清理 | `auction-cli db inventory` 只统计不授权删除；`db retention-dry-run` 按政策 v2 写 run id 回执；执行用 `db retention-purge --dry-run-receipt <回执> --approve <family>=<token> --execute --confirm 'PURGE <库名>' --receipt <回执>`，只删运行态族、逐族令牌绑定演练计数并追加 `auction.retention.purge` 审计，审计/资金/业务事实与有效会话永不删除 |

### Bot 资金账户解冻前清点

冻结的 `strict_cash` 账户用零额 `funds reconcile` 解冻（模式与阻断范围见[docs/guide/settlement.md#对账模式与解冻](../docs/guide/settlement.md#对账模式与解冻)）。解冻是显式命令，之后 Worker 会把已外发、买家已付的 COD 入账并寄出卖方货款；执行前在只读事务里清点已外发未入账的拍卖 COD 及其恢复状态：

```sql
SELECT l.lot_id, p.id AS payment_obligation, pf.execution_state, d.status, d.payload->'cod' AS cod,
       r.stage, r.payment_default_at, r.blocking_code,
       (SELECT a.execution_state FROM public.settlement_recovery_actions a
         WHERE a.recovery_id = r.id AND a.kind = 'payment_recall') AS recall_state
FROM public.lot_settlements l
JOIN public.settlement_obligations p ON p.lot_id = l.lot_id
     AND p.obligation_kind IN ('winner_equipment_cod','winner_payment_carrier_cod')
JOIN public.settlement_obligation_fulfillments pf ON pf.obligation_id = p.id AND pf.execution_state <> 'satisfied'
JOIN public.deliveries d ON d.id = pf.delivery_id AND (d.status = 'succeeded' OR d.sending_at IS NOT NULL)
LEFT JOIN public.settlement_recoveries r ON r.payment_obligation_id = p.id
WHERE NOT EXISTS (SELECT 1 FROM public.settlement_funding_lots f WHERE f.lot_id = l.lot_id);
```

步骤：补足 Bot 现金 → 停止 Worker → `auction-cli funds preview` 取新的版本、摘要与 `cash_floor.reverify` → `funds reconcile --proprietary-credits 0 --compensation-credits 0` → 输出 `committed` 且账户 `ready`（退出码 0）后启动 Worker。追加额度（`P > 0` 或 `C > 0`，含补偿额度不足时的 `--compensation-credits`）同样先做这份清点：预览 `collection_reserve_lots` 列出的付款（有寄出时刻、`cod` 为正且等于付款义务的 `amount + carrier_credit`）本身不再挡住追加，提交时逐笔按 `cod` 面额登记收款预留；清单里没有寄出时刻或面额与义务不符的行，以及带其他非空 `blocking_code`（召回结果未知、提醒结果未知、证据不符等；阻断只来自确定未外写的召回或寄送失败的零资产付款提醒的不在此列）的行，仍以 `Unproven` 挡住追加且不写入，能否追加以预览的 `blocks.add_funds` 为空为准；重挂阻断在退款付清或成交已撤销后只进 `notices`，仍会长期留在 `blocks.add_funds` 里的记录与只读清单见[docs/guide/settlement.md#对账模式与解冻](../docs/guide/settlement.md#对账模式与解冻)的“补偿额度不足时的操作”。所需观察现金为 `cash_floor.add_funds_base + P + C`，基数含 `collection_reserve_lots` 全部付款的面额（买家尚未付款的也计入），提交后按[docs/guide/settlement.md#对账模式与解冻](../docs/guide/settlement.md#对账模式与解冻)确认实收已入账；`blocking_code` 为 `recovery_delivery_failed`、`recall_state` 为 `failed` 且召回投递是 `failed/recall_unavailable` 的行（买家在召回前已付款）解冻后照常入账并由恢复推进收口召回；`recall_state` 为空、阻断只来自寄送失败或结果未知的零资产付款提醒的行解冻后同样照常入账并由恢复推进收口提醒（判据见[docs/guide/settlement.md#对账模式与解冻](../docs/guide/settlement.md#对账模式与解冻)）；其他非空 `blocking_code`（召回结果未知、证据不符等）解冻后仍挡实收，先按恢复流程收口。升级到含对账模式的版本后，此前取得的预览摘要与确认短语须在新版本上重新生成。升级到含收款预留（迁移 `000176`）的版本后同样须重新 `funds preview`。寄售退件接管的 Take 停在人工核对（`manual_reconcile`）、从未起写且 Credits 与 COD 均为 0 时不挡预览、开户与追加，只在 `notices` 列为 `delivery:<id>:return_take_reconciled_unwritten`（邮件仍在 Bot 收件箱，等人工处置）；已有起写的退件 Take 与寄件原信的寄售处置停在 `manual_reconcile` 时照旧报 `delivery:<id>:outcome_unknown`，判定见[数据库契约](../docs/contracts/database.md#资金预览的阻断类别预留与提示)。这项判定让预览的 `facts` 增列，升级到含它的版本后也须重新 `funds preview`；程序回退前的清点见[ops/deploy/RECOVERY.md#程序回退](deploy/RECOVERY.md#程序回退)。

### 寄售市场的停用与恢复

1. 停止旧 Public、Admin、Worker 写入角色，合并部署则停止 `auction-server`。在三角色共用的 `common.toml` 设置 `[consignment] enabled = false`。保持原数据库目标，分体部署先启动 Worker 并确认就绪，再启动 Admin 与 Public。
2. Worker 在领单和宣布就绪以前同步停用。由开转关会增加一次持久代次、关闭准入并清除登记心跳。重复以关闭配置重启会沿用该代次。旧代活动挂单立即有效关闭，在途结果失去提交资格，补扫随后提交清退并退休登记信封。关闭只停止新承诺：仍有存量时，处置维护与隔离重检两条寄售循环照常启动（派发、补寄、下游首轮、退件 Take、订单复核、收款确领推进与恢复循环同样照存量运行，见[Worker 装配](../apps/auction-worker/README.md#寄售市场)）；有需要邮件能力的存量却缺少 MoogleMail 读取器/传输或 Credential 数据密钥时启动失败，只剩处罚与恢复存量时照常启动。数据库不可用、同步结果未确认或 Worker 以无数据库骨架启动时，保留停用配置，待原数据库恢复后完成同步。
3. 恢复只在当前制品允许的环境执行。仍须先停旧写角色，再切换共用配置、先启动 Worker。开启会沿用停用后的代次，未代管的旧挂单须重新登记；已代管的下架件由卖家在本人挂单页重新上架或撤回。停用前在售的代管件显示为下架，卖家可直接撤回，重新启用后也可在本人挂单页直接重新上架恢复销售；Admin 的运营止售与解除仍可使用，但不是恢复销售的必经步骤。登记事务要求 Worker 有效心跳和 Public 本地封装、重放比较能力；配置了数据库且寄售激活时，Public 与 Admin 缺少当前 Credential 数据密钥即拒绝启动；未配置数据库的骨架模式不要求，v2 能力返回不可用。Worker 在存在需要邮件能力的寄售存量时缺 MoogleMail 读取器/传输或 Credential 数据密钥即启动失败。应以登记就绪状态确认准入。配置及预览限制见[寄售服务配置](config/README.md#寄售服务)。密钥更换见[装备数据密钥轮换](#装备数据密钥轮换)。

Admin 的邮件隔离详情页为 `/consignment/deposits/{quarantine_id}`，提供隔离观察、重检、解除隔离与交给原 owner 的入口；运营止售与解除在挂单详情。

隔离解除只接受最新一条观察。仍停在初始版本的隔离要有一次已完成的重检才能解除：列入滞留清单 `rechecked_quarantine_still_active` 的隔离已经具备，没有排队或执行中的重检时可直接解除，不必再发起重检（再排一次反而要等它完成）；从未完成过重检、或重检被取消的初始版本隔离，先在详情页发起重检并等它完成。最近一次重检被取消的隔离（即使更早完成过重检）同样须重新发起重检并等它完成，更早的完成不再算数。重读的清单或认证身份与已存观察不一致时，重检不会结束、隔离不可解除：重检保持待处理并按退避重读（5 秒起、上限 300 秒），原信恢复一致后同一条重检自行完成，见滞留清单 `quarantine_recheck_unconfirmed`。没有已完成的重检、或仍有排队/执行中的重检时，解除返回“证据未证明”，等重检结束后重试即可。解除为接受另要求原信 Credits 与 COD 均为 0、可领取且 Take 能力就绪，不满足时同样返回“证据未证明”，改按退回或交还原 owner 解除。

寄售处置（Take / Return）的冻结主题取自所引观察行持久的主题摘要，写前重读按它精确比对；此前写入的是占位主题 `consign`，主题不是全小写 `consign` 的寄件原信与隔离解除的处置会在写前被拒并转人工核对（`manifest_changed`）。这项主题修复本身不改任何持久数据、不带迁移；同一版本另含 `breaking` 的迁移 `000177`，回退按下文“寄售退件的人工解除接管”末尾的说明执行。升级后的行为变化：

- 清单可冻结（只含装备附件、没有未判标记）的这类处置开始正常执行。存量里仍可领取（投递 `prepared` 或过租的 `claimed`）的工作会在升级后按原决定执行，其中 Return 会把资产寄还发件人，执行时间可能与决定相隔很久；已转 `manual_reconcile` 的不会自动重排，仍由人工处理。
- 寄售 Take 遇原信 COD 不为 0（或读不出）一律不领取：普通处置转人工核对（原因 `action_unavailable`）；退件接管的 Take 页面读得出 COD 不为 0 时同样转人工核对，读不出时按长退避重试，见下文“寄售退件的人工解除接管”。系统退件（发件人 `MoogleMail`）不执行 Return：此前已决定为 Return 的存量工作在 POST 之前被拒并转人工核对，隔离解除则直接拒绝把系统退件解除为退回或接受（见下文）。
- 含 Credits 附件的 Return 不受这项修复影响：清单不可冻结，写前重读恒为清单不符，仍转人工核对（遗留问题）。
- 真实的寄售退件不会被自动领回：收件轮询的首次决定一律隔离，资产留在 Bot 收件箱。装备腿的退件可由管理员解除隔离为接管并领回，现金腿的退件仍只隔离，见下文“寄售退件的人工解除接管”。翻转寄售收件门控前应知晓这一点。

升级前在只读事务里做三项清点（清点 A 在升级后同样可用，用来看等待领取与退避中的退件 Take）：

```sql
-- A. 未起写、未消费的退件接管 Take。首次升级到含迁移 000177 的版本之前预计为空；非空先比对 external_mid 与
--    sent_mid：两者不同的是旧判定写入的行，查清来源再升级。升级之后非空是正常的：已解除为接管、等待领取或
--    退避中的工作（status 为 prepared 且投递载荷带 retry_at 的在退避中）。cod 不为 0 的行不会被领进库存：
--    页面读得出时零 POST 并转人工核对，读不出时按长退避重试；cod 为 0 的装备行会被领进 Bot 库存。
SELECT i.id AS intake_id, i.world_id, i.external_mid, i.sent_mid, i.leg,
       o.credits, o.cod, d.status, d.attempt_count, d.created_at
FROM public.consignment_return_intakes AS i
JOIN public.mail_disposition_work AS w ON w.id = i.take_work_id
JOIN public.deliveries AS d ON d.id = w.delivery_id
JOIN public.mail_envelope_observations AS o
  ON o.bot_uid = w.bot_uid AND o.world_id = w.world_id
 AND o.external_mid = w.external_mid AND o.id = w.expected_observation_id
WHERE d.status IN ('prepared', 'claimed')
  AND NOT EXISTS (SELECT 1 FROM public.mail_disposition_write_starts AS s WHERE s.work_id = w.id)
  AND NOT EXISTS (SELECT 1 FROM public.consignment_return_consumptions AS c WHERE c.intake_id = i.id);

-- B. 主题不是全小写 consign 的普通处置：prepared / claimed 的升级后会执行，manual_reconcile 的不会。
--    action 为 return 且 system_rts 为 true 的行升级后在 POST 之前被拒，先人工核对；
--    credits 大于 0 的行仍会转人工核对。
SELECT w.id AS work_id, w.action, w.world_id, w.external_mid, o.credits, o.cod,
       o.derived_facts ->> 'system_rts' AS system_rts,
       d.status, d.attempt_count, d.created_at
FROM public.mail_disposition_work AS w
JOIN public.deliveries AS d ON d.id = w.delivery_id
JOIN public.mail_envelope_observations AS o
  ON o.bot_uid = w.bot_uid AND o.world_id = w.world_id
 AND o.external_mid = w.external_mid AND o.id = w.expected_observation_id
WHERE d.origin_kind = 'consignment_disposition'
  AND d.status IN ('prepared', 'claimed', 'manual_reconcile')
  AND o.subject_digest <> sha256('consign'::bytea)
  AND NOT EXISTS (SELECT 1 FROM public.consignment_return_intakes AS i WHERE i.take_work_id = w.id);

-- C. 仍在隔离、尚未解除的寄售系统退件数；只为掌握规模，逐封候选见下文“寄售退件的人工解除接管”的清点。
SELECT count(DISTINCT o.quarantine_id)
FROM public.mail_envelope_observations AS o
WHERE o.quarantine_id IS NOT NULL
  AND (o.derived_facts ->> 'system_rts')::boolean
  AND o.derived_facts ->> 'legacy_auction_owner' IS NULL
  AND NOT EXISTS (SELECT 1 FROM public.mail_quarantine_releases AS r
                  WHERE r.quarantine_id = o.quarantine_id);
```

清点 B 里有仍可领取的 Return 而想先逐笔确认时，升级窗口内用[主动暂停外部访问](#主动暂停外部访问)挡住，确认后再放开。

**寄售退件的人工解除接管。** 系统退件沿用原邮件 MID、COD 为 0。带迁移 `000177` 的版本把接管判定改为“同一 MID 的正向证明”：退件的 MID 必须就是原发送绑定的 Sent MID，并逐项证明正文末行的派发引用指向该轮、退回方是该轮冻结的收件人、原正文摘要与主题摘要（`[RTS] ` 加原主题）相符、收件人是当前会话的 Bot、观察可领取且没有未判附件；带回的装备集合等于原发送且非空、Credits 相等、COD 为 0。全部成立才建立接管与一份冻结 COD 为 0 的 Take 工作，否则继续隔离。MID 不同的来信永不接管。

- 只有**装备腿**（main 装备 COD、isekai 原件交割、撤回寄还）可以接管。收件轮询的首次决定仍一律隔离（责任码 `suspected_system_rts`）；管理员在隔离详情页等系统重检完成后，以“接管寄售退件”（`acquire_return`，下文称解除为接管）解除。解除返回“证据未证明”表示上面某一项没有成立，隔离保持不变。解除成功后该隔离的详情页仍可读：状态为已解除，最终决定列出接管记录、原轮、Take 工作与 Take 投递四个标识（与解除回执一致），原观察照常列出；之后的进展看下文“接管后跟踪”清点。最新观察是系统退件（发件人 `MoogleMail`）的隔离只有三类解除决定可用：装备腿的寄售退件解除为接管；确定没有资产的用“空信归档”；旧拍卖归属的用“交给原拍卖退件案件”或“交给原拍卖恢复记录”。“原样退回”对系统退件一律被拒为“证据未证明”，“接受整封邮件”同样被拒；两者都不改隔离（保持 active）、不产生任何处置工作，被拒之后仍可解除为接管。
- **现金腿**（买方退款、卖款、isekai 付款载体）的退件仍只隔离：不建立接管、Take 工作或 attempt，也不出现在 `open_cash_return_blocks` 里，在隔离详情页逐封核对后于游戏内人工处理。
- 解除后 Take 由 Worker 的退件 Take 循环执行。写前准备失败时：暂时性失败按 5–300 秒退避自动重试（日志码 `return_take_retry`）；读不出可判定的页面（协议漂移、页面的世界声明读不出、动作区或清单解析不出、身份证据没证明出来；仍有附件却不可领取、带清单外资产的退件也被动作区解析拒绝，归在这一类）按 15 分钟–6 小时长退避重试、永不自动终局（`return_take_unreadable`，持续出现时人工打开该信核对）；页面读得出来并给出否定结论（清单变了——含附件已被人工领走后的页面、收件人不是 Bot、COD 不为 0）转人工核对（`return_take_reconciled`，投递进入 `manual_reconcile`，不再自动领取）。
- **首次使用只解除一封。** 首次在线上使用时只解除一封，用下文的“接管后跟踪”清点跟到它走完全程再解除下一封：`write_started` 与 `consumed` 都为真、Take 投递的 `status` 为 `succeeded`，`position_state` 回到应有状态（成交合同的原件为 `committed`，撤回寄还为 `in_custody`）。真实寄售退件的 Take 回执形状没有线上样本：`write_started` 为真而 `consumed` 一直为假（Worker 日志 `take_write_unknown`、“退件 Take 证明未获证，保留核对”或 `take_consume_unconfirmed`）时，附件可能已经离开收件箱，这份工作不会再被领取，订单复核（`recheck`）也只按已有的证据收口、不重读不重领。此时不要重试、不要在游戏内重复操作，也不要再解除其他退件；保留该信与 Bot 库存的页面证据，登记给维护者。
- **解除为接管会登记拒收，可能导致买家被拉黑。** 接管与拒收事实在同一事务写入：main 装备 COD 的未付款退件记为一次合格拒收，计入该合同的拒收次数；同一合同在买家当前拒收周期内的合格拒收达到成交时冻结的 `cod_return_limit`（配置默认 3，范围 2–10）时，同一事务形成处罚，处罚待执行期间买家不能新购，Worker 的处罚执行循环随后自动拉黑该买家。isekai 原件交割与撤回寄还的接管不登记拒收。Admin 页面不显示拒收计数与上限，解除前用下文“解除前清点”的 `buyer_user_id`、`cod_return_limit`、`counted_refusals` 与 `cycle_sanctioned` 四列预判：main 合同的原件腿、买家尚未付款时，`counted_refusals + 1` 达到 `cod_return_limit` 且 `cycle_sanctioned` 为假，这次解除预计形成处罚并拉黑（`counted_refusals` 数的是该合同在买家当前 open 周期内、尚未被处罚占用的合格拒收；`cycle_sanctioned` 为真表示该周期已有处罚，不再形成第二项；周期按退回时刻归属，退回早于买家最近一次解禁的归旧周期，以解除后的实际结果为准）。接管记录与拒收事实只追加，解除之后没有撤回接管的入口，拉黑只能事后由 Admin 解禁（规则见[拒收与处罚](../docs/business-rules.md#寄售市场)）。
- 没有出口的情形（保持隔离或长退避，只能人工核对）：首次观察时页面不可领取、收件人或正文读不出、带未判附件的退件（重检只确认内容不变，不会用新观察替换首次观察）；退件正文被截断或被改写导致派发引用、原正文摘要对不上；同一投递有多个或没有 Sent 绑定；系统退件“有附件但不可领取”或带清单外资产的 Take 工作（动作区解析不出，长退避、不转人工核对）。附件已被人工领走的退件不在此列：页面读得出来，其 Take 转人工核对（`return_take_reconciled`）。另有四种接管之后没有出口的情形：
  - 已起写而没有消费的 Take（见上文“首次使用只解除一封”）：投递停在 `claimed`，不再被领取。
  - 已转人工核对的退件 Take（`manual_reconcile`，未起写）：Admin“投递队列”的释放、重试与三种对账动作一律拒绝来源为 `consignment_disposition` 的投递，季末收口也不处理它，系统内目前没有任何动作能改这一行；它一直计入 `delivery_manual_reconcile` 告警与滞留清单。在游戏内核对该信后把结论登记给维护者。
  - position 已季末终结（`season_ended`）的 isekai 装备腿退件（原件交割与撤回寄还）：接管仍会成立，Take 也会执行（装备进入 Bot 库存），但消费只接受 `in_transit` 的 position、整笔被拒——Worker 以同一份证明重试后记 `take_consume_unconfirmed`，不留消费事实与证明，Take 投递停在 `claimed`，没有自动出口。原件交割的接管记录此时只用于满足季末退款（`refund_season`）对原件的核对（见[寄售滞留清单](#寄售滞留清单)的 `funded_sale_past_season`）；撤回寄还没有退款，季末终结后解除为接管没有任何用处，不要解除，保持隔离并登记给维护者。是否在接管处拦截这类退件留给维护者决定。
  - 赛季结束后仍在长退避的 isekai 退件 Take：季末关闭只收口寄件入库的 Take（position 为 `awaiting_take`），不处理退件接管的 Take。因“读不出可判定的页面”处于长退避的工作在赛季结束后仍按 6 小时封顶继续只读重试（零 POST），投递停在 `prepared`，系统没有出口；用“接管后跟踪”清点里 `season_over` 为真、`write_started` 为假、`status` 为 `prepared` 的行识别，是否由季末关闭一并收口留给维护者决定。
- 对停在隔离、长退避或已转人工核对的退件按“丢失”处理（确认损失、退款等）之前，先在游戏内打开 Bot 收件箱确认该信与附件的实际状态：信还在、附件还在时资产并没有丢；附件是被人工领走的，装备在 Bot 库存里，同样没有丢。

解除前用下面的只读清点预判哪些隔离是候选（在只读事务里执行）：`mid_is_bound_sent_mid` 为真、`cod = 0`、`reference_matches` 为真、`leg = 'original'`、`sent_bindings = 1` 且 `existing_intake` 为空的行可尝试解除为接管；末尾四列用于预判这次解除是否触发拒收处罚（读法见上文“解除为接管会登记拒收”，撤回寄还没有成交记录，四列为空或 0）；它同时是检验“寄售退件沿用原 MID”这条推断的第一手数据。第二条语句数存量里 MID 不同的接管行（新约束 `NOT VALID` 不校验它们，预期为 0；非 0 时先查清来源再升级）。

```sql
BEGIN READ ONLY;
WITH latest AS (
    SELECT DISTINCT ON (o.bot_uid, o.world_id, o.external_mid)
           o.bot_uid, o.world_id, o.external_mid, o.id AS observation_id, o.observed_at,
           o.sender, o.takeable, o.credits, o.cod, o.raw_count,
           o.derived_facts->>'dispatch_reference' AS dispatch_reference,
           o.derived_facts->>'returned_from'      AS returned_from,
           jsonb_array_length(o.manifest)         AS item_count
    FROM public.mail_envelope_observations AS o
    ORDER BY o.bot_uid, o.world_id, o.external_mid, o.observed_at DESC
)
SELECT q.id AS quarantine_id, q.world_id, q.external_mid, q.version, q.created_at,
       l.observed_at, l.takeable, l.credits, l.cod, l.item_count,
       l.dispatch_reference, l.returned_from,
       b.delivery_id IS NOT NULL                    AS mid_is_bound_sent_mid,
       r.contract_id, r.obligation_id, r.round,
       (r.round_id::text = l.dispatch_reference)    AS reference_matches,
       a.leg,
       (SELECT count(*) FROM public.delivery_sent_bindings AS b2
         WHERE b2.delivery_id = r.delivery_id AND b2.world_id = q.world_id) AS sent_bindings,
       i.id AS existing_intake,
       sale.buyer_user_id, sale.cod_return_limit,
       (SELECT count(*) FROM public.consignment_refusals AS f
          JOIN public.consignment_refusal_cycles AS y ON y.id = f.cycle_id
         WHERE f.contract_id = r.contract_id AND f.kind = 'main_cod_return'
           AND y.state = 'open'
           AND NOT EXISTS (SELECT 1 FROM public.consignment_sanction_members AS m
                            WHERE m.return_fact_id = f.return_fact_id)) AS counted_refusals,
       EXISTS (SELECT 1 FROM public.consignment_sanctions AS x
                 JOIN public.consignment_refusal_cycles AS y ON y.id = x.cycle_id
                WHERE x.buyer_user_id = sale.buyer_user_id
                  AND y.state = 'open')              AS cycle_sanctioned
FROM public.mail_quarantines AS q
JOIN latest AS l USING (bot_uid, world_id, external_mid)
LEFT JOIN public.delivery_sent_bindings AS b
       ON b.world_id = q.world_id AND b.external_mail_id = q.external_mid
LEFT JOIN public.consignment_dispatch_rounds AS r ON r.delivery_id = b.delivery_id
LEFT JOIN public.consignment_dispatch_attempts AS a
       ON a.delivery_id = b.delivery_id AND a.fence = b.fencing_version
LEFT JOIN public.consignment_return_intakes AS i
       ON i.contract_id = r.contract_id AND i.obligation_id = r.obligation_id
      AND i.original_round = r.round
LEFT JOIN public.consignment_sales AS sale ON sale.contract_id = r.contract_id
WHERE q.state = 'active' AND q.responsibility_code = 'suspected_system_rts'
ORDER BY q.created_at;

SELECT count(*) FROM public.consignment_return_intakes WHERE external_mid <> sent_mid;
ROLLBACK;
```

解除之后用“接管后跟踪”清点看每条接管走到哪一步（只读事务）；`contract_id`、`obligation_id`、`original_round` 与 `canonical_eid` 用来对应订单与装备，回退前也靠这几列留存逐行记录：

```sql
BEGIN READ ONLY;
SELECT i.id AS intake_id, i.world_id, i.external_mid, i.leg, i.created_at AS acquired_at,
       i.contract_id, i.obligation_id, i.original_round, p.canonical_eid,
       d.id AS take_delivery_id, d.status, d.attempt_count,
       d.payload->>'retry_at'                       AS retry_at,
       (s.work_id IS NOT NULL)                      AS write_started,
       (c.id IS NOT NULL)                           AS consumed,
       p.state                                      AS position_state,
       COALESCE(n.end_utc <= now(), false)          AS season_over
FROM public.consignment_return_intakes AS i
JOIN public.deliveries AS d ON d.id = i.take_delivery_id
JOIN public.consignment_contracts AS k ON k.contract_id = i.contract_id
JOIN public.consignment_custody_positions AS p ON p.id = k.position_id
LEFT JOIN public.consignment_season_windows AS n ON n.id = k.season_window_id
LEFT JOIN public.mail_disposition_write_starts AS s ON s.work_id = i.take_work_id
LEFT JOIN public.consignment_return_consumptions AS c ON c.intake_id = i.id
ORDER BY i.created_at DESC;
ROLLBACK;
```

| `status` | `write_started` / `consumed` | 含义与处理 |
| --- | --- | --- |
| `prepared` | 假 / 假 | 等待领取；`retry_at` 非空表示写前失败后在退避中，到该时刻之前不会被领取。`attempt_count` 持续增长而始终不起写时对照 Worker 日志 `return_take_retry` / `return_take_unreadable`，后者持续出现即人工打开该信核对 |
| `claimed` | 假 / 假 | Worker 正在执行写前准备，或租约到期后等待重领 |
| `manual_reconcile` | 假 / 假 | 页面给出否定结论，已转人工核对（`return_take_reconciled`），零 POST，邮件仍在 Bot 收件箱（附件被人工领走的除外）；不再自动领取，在游戏内打开该信核对；系统内没有出口（见上文“没有出口的情形”），核对后登记给维护者 |
| `succeeded` | 真 / 真 | 已领回并消费：消费事务同时把投递记为 `succeeded`（`completed_at` 写入、租约清空、追加一条 `delivery.succeed` 审计） |
| `claimed` | 真 / 假 | 已起写而没有消费：结果未知、证明未获证或消费被拒，属上文“没有出口的情形”，按原 attempt 人工核对，绝不重领 |

未消费的接管，其 Take 投递在 `prepared` / `claimed` 期间计入投递积压告警（`delivery_pending`、`queue_latency`）与寄售邮件存量（寄售关闭后 Worker 仍因此要求邮件能力）；消费成功后投递为 `succeeded`，随即退出两者。转人工核对的计入 `delivery_manual_reconcile` 与滞留清单 `manual_reconcile_disposition_work`（`action` 为 `take`、`write_started` 为 `false`），但不挡资金预览，见 [Bot 资金账户解冻前清点](#bot-资金账户解冻前清点)。没有出口的 `claimed` / `prepared` 残留会让 `delivery_pending`、`queue_latency` 与邮件存量长期不归零，转人工核对的那一行会让 `delivery_manual_reconcile` 长期不归零，核对时按本清点区分，不要当作普通积压处理。

迁移 `000177` 是 `breaking`：升级后不能就地换回旧程序，回退只能恢复升级前备份（见[程序回退](deploy/RECOVERY.md#程序回退)）。恢复前先按[寄售 000136 回退前的只读核对](deploy/RECOVERY.md#寄售-000136-回退前的只读核对)第 3 项清点未消费的接管与已起写的 Take；该项只有分组计数，恢复后认不出是哪封信，因此另执行上文“接管后跟踪”清点并保存全部输出（含 `consumed` 为真的行）。`write_started` 为真的每一行（不论是否已消费）都可能已把装备领进 Bot 库存，而升级前的备份里没有接管、起写与消费事实，恢复后按保存的 `external_mid`、`contract_id` 与 `canonical_eid` 对照 Bot 收件箱与库存逐件核对，并按[外部历史核对与启动](deploy/RECOVERY.md#6-外部历史核对与启动)人工核对。旧程序的就绪判定会拒绝这个库，但 Worker 在就绪失败之前可能已经处理任务；旧程序若被强行运行在 `000177` 之后的库上：同 MID 的退件仍停在隔离（旧判定要求两个 MID 不同）；MID 不同而被旧判定放行的接管写入被 `c6_intake_mail_same_ck` 拒绝，该封来信的寄售事务每轮失败、不落任何决定，所在邮箱的收件停在这一封；v0.1.16 及更早版本执行不了新程序建立的退件 Take——它们把冻结主题固定为占位值 `consign`，写前重读与 `[RTS] ` 开头的真实主题恒不一致，准备恒失败，零外写，但租约每到期一次就重领一次、没有上限。纯现金 Take 证明的验证器 `mooglemail-consignment-cash-take-v1` 尚未签收，是后续放开这类形状时的安全边界：未签收的证明在消费时被拒绝，系统不会据此自动收口。

跨过迁移 `000134` 回退前，先按[寄售 000134 回退前的只读核对](deploy/RECOVERY.md#寄售-000134-回退前的只读核对)核对预约、隔离、起写未证明、季通知、季窗与 position 存量。

异常旧数据中，若卖家已拉黑但缺少登记后的拉黑流水，挂单在读取时仍有效关闭，补扫缺少可验证的证据，运营可在 Admin 下架收口。

已有寄售拒收周期的用户解禁时，解禁事务会取该买家的寄售锁（锁等待上限 1 秒）；处罚执行器恰好持有这把锁超过 1 秒时，这次解禁失败（存储错误，不写入任何行），Admin 重试即可。没有寄售周期的用户解禁不受影响。业务规则见[拒收与处罚](../docs/business-rules.md#寄售市场)。

处罚执行的持久事实自相矛盾时 Worker 失败关闭：即使寄售已关闭，Worker 也会启动寄售任务并常驻退避（最长 30 秒），持续记录 error 日志“寄售处罚账号工作的持久事实自相矛盾，已失败关闭，需人工对账”，直到人工对账处理，见[Worker 装配](../apps/auction-worker/README.md#寄售市场)。

凭据域数据密钥轮换后，轮换前签发、仍在 10 分钟有效期内的权利挑战会验证失败（挑战 MAC 使用当前凭据数据钥），持有人重新申请即可。凭据域的 `keys reencrypt --domain credential` 同时重封权利通知 outbox 中仍带密文的行（已发出或结果未知的通知同样重封，不会因此重发），`keys status` 把这些行计入旧钥引用，见[凭据域密钥轮换](keys/README.md)。

权利找回的验证码额度是每个世界的每个角色 10 分钟一封，按角色名找回与按定位符发码共用，不区分发起方（规则见[寄售市场](../docs/business-rules.md#寄售市场)的“权利找回的验证码额度”）。角色名是公开的，第三方可以抢先占掉窗口，权利人在该窗口内的请求得到同样的受理响应但不发信。排查玩家反馈“收不到验证码”时看 Public 的日志码 `right_notice_throttled`（info，只带 `world`，不含角色名、挑战与浏览器信息）：它只在目标权利真实存在而额度已被占用时记录。零星出现是权利人自己重复提交；某个世界连续多个 10 分钟窗口都出现、同时有玩家反馈收不到邮件，说明可能有人被持续占位。日志不指明是哪个角色（日志在事务提交前写出，冲突重试时可能多记，只用来看频次），系统也不提供解除入口：请玩家登录后在本人页办理，无法登录的由运营人工核实身份后处理，并把时间段登记给维护者。

挂单转为非活跃态时同一事务取消它的待决砍价；含本项修复的版本起，季末关闭、灭失确认与清退失效的旧占用挂单三处也是如此。升级前这三条路径留下的待决砍价不回填，到期（至多 72 小时）后按期限失效，不需要人工处理。同一版本起灭失确认不再写入权利通知 outbox 的 `loss_receipt` 行（这类行从来没有投递方），卖家经本人页的损失案件查看结果；已有的历史行原样保留、永不发送。

寄售派发与补寄只用数据库里 active 的持久邮件凭据起写。只配置敏感 TOML `mooglemail_cookie` 的会话没有持久凭据绑定，派发在准备阶段就不起写（日志 `dispatch_credential_unbound`），释放领取并按 15 秒起、封顶 15 分钟退避重试，零 POST；录入并启用凭据后自动继续。开启寄售前须在 Admin“Cookie 池”页录入并启用对应世界的 `mail_cookie` 凭据。

冻结身份带 Credits 的现金轮（isekai 付款载体 1 Credit + COD P+1、卖款 S、退款 P）与原件轮走同一派发路径。发信前三道门都在许可与 POST 之前：同一 MoogleMail 会话取得新鲜现金观察（绑定本次尝试与投递租约）、发信会话的认证 UID 必须等于成交冻结的资金 UID、余额在起写事务的账户锁下由拍卖通用现金门核对。现金缺口与拍卖同口径：账户转为冻结、不发许可、零 POST、不写起写回执，按既有流程补足并解冻后同一命令可重试。Sent 中剩余 Credits 与冻结值一致才算发出，不一致或无法证明按结果未知转人工、绝不重发。同一资金 UID 只要有一笔现金占用处于在途或结果未知，全部现金外发（含拍卖）都会暂停，直到核清。装备交割等非现金派发不受影响，起写前的失败项按 15 秒起、封顶 15 分钟退避。

卖款、退款与 isekai 原件交割没有购买事务可随之建轮，由 Worker 的下游首轮循环建立首轮：isekai 原件交割在实收认证时放行；卖款在实收认证且买家确领原件（`prove_handoff`）之后放行；退款在退款转换的同一事务里激活。循环只为已放行、尚未建轮的义务备好首轮投递并授权，起写与 POST 仍只经派发 executor；起写前再核义务已放行（交割腿另须尚未转退款），不就绪即确定拒绝、零 POST。原件确领、载体付款与现金确领验证器（`consignment_dispatch_collected_v2`）已签收：收款确领推进循环按 300 秒周期只读观察 Sent 详情并在领取成立后自动推进付款认证、确领原件、放行卖款与标记 `claimed`；遇到未领取、未签收旧观察或证据不足时继续等待或人工核对。main 订单的 COD 实收即买家已领原件，认证后买方权利已结束，此后若转出退款，派发会在收件人授权处保留、不寄出，P 留在退款用途，转人工处置。

Admin 订单复核（`recheck`）只核对该订单已起写、无终局证据的派发尝试与已起写未证的 Take，绝不重发：派发项按原 attempt 冻结的 Send 身份只读查 Sent，查到即经既有证据写口补记 Sent 绑定；Take 项按既有尝试证据与系统证明收口（复核本身不读、不 Take），仍未证的 Take 需按原 attempt 人工核对。结果由存储推导：每项都有终局证据为 `bound`，仍有查不到的为 `still_unknown`，没有待核对项为 `nothing_to_check`。表结构见[数据库契约](../docs/contracts/database.md#寄售共享替换段迁移-000137)。

### 寄售派发结果未知的收口

寄售派发轮（原件交割、isekai 付款载体、卖款、退款）起写之后结果无法证明时，投递停在 `sending`、订单显示未知派发，系统绝不重发。含迁移 `000172` 的版本起有三条系统路径，细则见[Worker 装配](../apps/auction-worker/README.md#寄售市场)与[邮箱维护](../docs/guide/mail-flows.md#邮箱维护)，表结构见[数据库契约](../docs/contracts/database.md#寄售市场)的“派发作废”：

- **零写作废（只限原件腿）**：发信传输能证明本次许可没有发出任何写信页请求（许可或凭据不符、达到截止、写信页预检未通过、请求没有越过发出边界、装备准备阶段失败）时，executor 作废这次起写（依据 `executor_no_write`），投递回到待领取，至少 120 秒后以新 fence 重新起写同一封信；超时不算证明。
- **残留草稿丢弃**：邮箱维护丢弃写到一半留下的草稿，原件腿随之作废重发（依据 `compose_discarded`），见[写信页残留草稿](#写信页残留草稿)。
- **自动只读补证**：订单复核循环在没有待领取的复核工作时（空闲约 30 秒一轮），按起写时刻轮转“投递 `sending`、租约已过、未作废、无 Sent 绑定”的当前尝试，每轮取 16 条、至多 4 次远端读取；同一尝试首次立即读，之后从 5 分钟起翻倍、封顶 1 小时。读取按原 attempt 冻结的 Send 身份只读查 Sent，查到即补记 Sent 绑定（现金腿的资金占用随之由在途记为已支出），查不到的原样停在未知。游标与节拍只在 Worker 内存里，重启后从头再读一遍。

自动补证与 Admin 订单复核（`recheck`）共用一条独立的只读 Sent 枚举：从最新页读到早于该尝试起写所在分钟的行或真实末页，不读取也不推进邮箱维护的 Sent 扫描水位与每日完整校验，同账号之后的发信与巡检不影响它能否查到。`[worker.mooglemail]` 的 `maximum_pages` 页或 `fetch_timeout_seconds` 时间预算内没有读到起写所在分钟之前、或列表顺序与分页异常时，本次读取按“无法确定”处理，不补记、不重发，自动补证按上面的节拍重读；起写很早、在 Sent 列表里已排到页数上限之后的尝试每次都无法确定，只能在游戏内人工核对。两者都只要求当前会话是起写时同一凭据的同一版本，Worker 重启后照常可用；凭据已换成另一条或另一版本时不读 Sent，保持待确认。

**修复后仍没有系统出口的情形**（都停在原状，等待维护者决定；不要直接改数据库，也不要在游戏内重寄）：

1. 现金腿（载体本金、卖款、退款，轮 Credits 大于 0）除 Sent 得证外没有任何出口，包括 executor 已确定零写、以及维护已确认丢弃其草稿的情形；该资金 UID 的全部现金外发（含拍卖）继续暂停，直到人工处理。
2. 原件腿的下列情形停在 `sending`，只有补证“已发出”一个出口：起写事务已提交、首个写请求发出前进程崩溃；executor 判定零写后作废提交在有界重试内始终失败（零写证明只在进程内存里，随之丢失）；暂存或发送请求已发出而结果丢失，且写信页没有可匹配的草稿；丢弃草稿的请求自身结果未知；丢弃已确认但记录在有界重试内始终失败。
3. 原件腿被作废后重试始终失败（如装备不在库）：同一投递累计第 5 次作废时履约转 `manual_reconcile`（失败码 `consignment_dispatch_void_limit`），不再自动重试。此后以及任何“已作废、尚未重发成功”的时刻，该实物的重新上架、撤回、灭失路由与 Admin 订单处置仍按“存在未知派发”拒绝。
4. 含迁移 `000172` 的版本上线前已停在 `sending` 的存量寄售轮不参加自动补证与草稿丢弃（补证查到 Sent 会改变资金占用状态，丢弃草稿是真实外写且之后会重发，都不对存量行自动执行）。

Worker 日志码（都不含收件人、角色名、装备与链接）：

| 日志码 | 级别 | 含义与处理 |
| --- | --- | --- |
| `dispatch_attempt_voided` | warn | 一次起写被零写作废（`basis_code` 为原因）；`escalated=true` 表示这是该投递累计第 5 次，已转人工 |
| `dispatch_void_unconfirmed` | error | 零写作废在有界重试（同一命令至多 5 次）内没有得到结论，按结果未知收口：属于上面第 2 类，等自动补证或人工核对 |
| `dispatch_void_cash_leg` | warn | 现金腿已确定零写、或其残留草稿已确认丢弃，但现金腿不作废：属于上面第 1 类，按订单逐笔人工核对 |
| `dispatch_sent_after_void` | error | 已作废的尝试收到迟到证据（作废与“已发出”互相矛盾）：证据不绑定，投递尚未重新起写时履约转 `manual_reconcile`（`consignment_dispatch_sent_after_void`）；立即登记给维护者，核对游戏内 Sent 与收件人实际收到的邮件 |
| `dispatch_legacy_unbound` | info | Worker 启动后首个空闲轮报告一次：早于迁移 `000172` 登记时刻起写、不参加自动补证的存量尝试条数（`count`）；非零时按下面的清单处理 |
| `compose_discard_deferred`、`compose_discard_voided`、`compose_discard_record_rejected`、`compose_discard_record_failed` | info / info / warn / error | 见[写信页残留草稿](#写信页残留草稿) |

停在 `sending`、没有 Sent 绑定的寄售派发尝试清单（只读；`legacy` 为真的是上面第 4 类存量，`voided` 是同一投递累计作废次数）。升级到含迁移 `000172` 的版本后执行一次并记录，开放寄售前预期为空：

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '5s';
SET LOCAL lock_timeout = '1s';
SELECT attempt.attempt_id, attempt.contract_id, attempt.leg, attempt.started_at,
       delivery.id AS delivery_id, delivery.payload_world, delivery.fencing_version,
       delivery.lease_expires_at,
       (attempt.started_at < (SELECT recorded_at FROM public.schema_migration_compatibility
                              WHERE version = 172)) AS legacy,
       (SELECT count(*) FROM public.consignment_dispatch_voids AS void
        WHERE void.delivery_id = delivery.id) AS voided
FROM public.consignment_dispatch_attempts AS attempt
JOIN public.deliveries AS delivery ON delivery.id = attempt.delivery_id
WHERE delivery.status = 'sending' AND delivery.fencing_version = attempt.fence
  AND NOT EXISTS (SELECT 1 FROM public.delivery_sent_bindings AS sent
                  WHERE sent.delivery_id = attempt.delivery_id
                    AND sent.fencing_version = attempt.fence)
ORDER BY attempt.started_at;
ROLLBACK;
```

清单里的订单由维护者逐单核对后，在 Admin 发起订单复核（`POST /admin/consignment/orders/{contract_id}/recheck`，人工触发，只读查 Sent、查到才补记，绝不重发）；存量行只有这一条路径。某一投递的作废记录用下面的只读查询查看（表只追加，`basis` 为 `executor_no_write` 或 `compose_discarded`）：

```sql
SELECT void.attempt_id, void.fence, void.basis, void.basis_code, void.voided_at
FROM public.consignment_dispatch_voids AS void
WHERE void.delivery_id = '<投递 UUID>'
ORDER BY void.fence;
```

### 写信页残留草稿

发信在写信页暂存资产之后中断（超时、崩溃、远端拒绝）会把草稿留在该世界账号的写信页。此后该账号的每一次发送都在起写之前的预检处停下：通用投递记失败码 `compose_not_clean`（确定未写、稍后重试，诊断只带暂存的 Credits、COD 与附件计数），寄售派发不起写、释放领取并按 15 秒起、封顶 15 分钟退避后重试。影响面是这个世界账号的全部外发（拍卖结算、通知与寄售），直到草稿被清掉；不重发、不丢资产。

邮箱维护自动清理的条件与步骤见[邮箱维护](../docs/guide/mail-flows.md#邮箱维护)。对寄售派发轮，只在下列条件同时成立时丢弃一次草稿：

- 投递停在 `sending` 且租约已过期 420 秒以上（旧写请求最长在途 300 秒，另留余量；`[worker.mooglemail].request_timeout_seconds` 的校验上限是 300，但它必须小于同为上限 300 的 `fetch_timeout_seconds` 与 `item_timeout_seconds`，实际能配出的最大值是 299）；
- 当前 fence 没有 Sent 绑定、未作废，起写不早于迁移 `000172` 的登记时刻（存量轮不自动处理）；
- 草稿与起写冻结的身份唯一匹配：凭据 ID 与版本、收件人、主题、正文摘要相等，已暂存的资产是冻结身份按暂存顺序的非空前缀，附件条数吻合，全库没有同身份的其他未绑定、未作废尝试；
- 每个 fence 只授权一次丢弃，授权在丢弃请求之前持久提交，之后的超时、取消或崩溃都不重新授权。

只有本次请求确认丢弃才记录结果：原件腿同一事务作废这次起写，至少 120 秒后以新 fence 自动重发（info 日志 `compose_discard_voided`，累计第 5 次作废转人工）；**现金腿只清草稿**（warn 日志 `dispatch_void_cash_leg`），该轮仍停在 `sending`、资金占用仍在途，只有 Sent 得证一个出口，属于[寄售派发结果未知的收口](#寄售派发结果未知的收口)的第 1 类。相关日志：

| 日志码 | 级别 | 含义与处理 |
| --- | --- | --- |
| `compose_discard_deferred` | info | 本轮维护的剩余时间不足总预算（`fetch_timeout_seconds`）的三分之一，不读取寄售候选（或读完写信页后发现不足）、不取授权，留给下一轮（只带 `world`）。偶发属正常；长期出现说明 Sent 扫描与恢复占满了维护预算，寄售草稿持续被推迟、该世界账号持续被 `compose_not_clean` 挡住，应调大 `fetch_timeout_seconds` 或排查 Sent 读取为何变慢 |
| `compose_discard_record_rejected` | warn | 丢弃已确认，但一次记录尝试没有写入（`reason` 为存储给出的原因，带投递 ID 与 fence）；进程内按下一行的次数原样重试，单独出现而没有下一行的日志时说明后续重试已成功 |
| `compose_discard_record_failed` | error | 草稿（通用投递或寄售派发轮）已确认丢弃，但“已丢弃”的记录没有写成（带投递 ID 与 fence）：记录在进程内原样重试至多 5 次（间隔 200 毫秒、1 秒、2 秒、4 秒）后耗尽，或记录任务在得出结论前被中断。记录是独立任务，不随本轮维护的截止时间取消；Worker 停机时在关键段预算（`critical_write_timeout_seconds`）内等它结束，即使 Worker 主任务已先结束。中断只发生在关键段预算耗尽、第二次终止信号、该预算设为 0 时的停机、Worker 主任务未经停机流程自行结束，或进程被杀。此后草稿已清、投递停在原状态，本 fence 不会再丢弃、也不会重发：寄售派发轮属于上节第 2 类，等自动补证或人工核对；通用投递缺少丢弃记录时按结果未知人工核对 |

自动清理不了时（无可匹配草稿、匹配不唯一、存量轮、丢弃请求结果未知、围栏已消费）账号会一直被挡住，按下面的步骤人工处理：

1. 用上节的清单找出该世界停在 `sending` 的寄售轮，连同“投递队列”里 `manual_reconcile` 的投递，作为草稿可能的归属。
2. 在游戏内打开该 Bot 账号的写信页，核对草稿的收件人、主题与附件确实属于其中某一条；对不上归属时不要清空，登记给维护者。
3. 确认归属后在游戏内清空草稿，并核对草稿里的资产已回到 Bot 账号。之后该账号的其他发送自行恢复。
4. 被清掉草稿的那一轮仍停在 `sending`：系统没有“人工证明未寄出”的入口，它只有补证“已发出”一个出口，不能人工重发，按上节第 1、2 类登记等待维护者决定。

### 寄售滞留清单

`auction-cli consignment stuck-exits` 只读列出寄售状态出口上没有自动出口的存量，不改任何状态，可在服务运行时执行；输出格式见[寄售滞留清单命令](../apps/auction-cli/README.md#寄售滞留清单)。开放寄售前与每次升级后执行一次，逐项核对：

| 统计项 `check` | 含义 | 期望与处理 |
| --- | --- | --- |
| `refund_closed_sale_pending` | 退款已封闭而挂单仍停在 `sale_pending`，按 position 状态与退款动作分组 | position 为 `season_ended` 的由季末残留收口自动关闭；其余等待对应出口，持续不降时人工核对 |
| `carrier_hold_dispositions` | 已写入的载体腿 HOLD 处置 | 只作记录，逐案核对买家权利 |
| `funded_sale_past_season` | 买家已付款未退款、position 已季末终结的成交，按挂单状态与收款处置分组：挂单仍 `sale_pending`（付款先于季末收口认证），或已是 `closed`（挂单被季末收口关闭之后付款才认证） | 系统不自动退款，也不产生告警。先看订单证据里的原件轮次：原件从未起写、每次寄出都有退件接管记录，或每次起写都已被系统作废且没有任何寄出、领取或迟到证据痕迹的，由 Admin 在订单上执行季末退款（`refund_season`），退款后 `sale_pending` 的挂单由季末残留收口关闭；已寄出而无退件接管、已有领取观察，或寄出结果未知（仍有未作废的起写、作废后收到过迟到证据、投递或履约因其他原因转人工）的，`refund_season` 被拒为 `evidence_unproven` / `evidence_conflict`（判据见下文“退款类处置与挂单出口的对应”）。其中“已寄出而无退件接管”的：若该轮原件的系统退件正停在 `suspected_system_rts` 隔离，先按[寄售退件的人工解除接管](#寄售市场的停用与恢复)核对并解除为接管，再以新命令 ID 重试退款（退款只要求接管记录存在，不要求已消费）；position 已季末终结时这次领回无法消费，Take 投递会停在 `claimed`，属该节“没有出口的情形”，解除前先知晓。没有退件来信、解除返回“证据未证明”，以及其余被拒情形目前没有系统出口，逐案登记给维护者 |
| `manual_reconcile_disposition_work` | 转人工对账的处置工作，按动作与是否已起写分组 | 未起写的 isekai 寄件入库 Take 由季末残留收口关闭；已起写的按原 attempt 人工核对，不重发。退件接管的 Take（写前核对转人工、未起写）不由季末收口关闭，也不再自动领取：在游戏内打开该信核对，见[寄售退件的人工解除接管](#寄售市场的停用与恢复) |
| `open_cash_return_blocks` | 仍打开的现金退件阻断，附最早打开时间 | 按订单人工处置 |
| `returned_withdrawal_in_custody` | 撤回寄还被退回过、装备仍在 Bot 的撤回合同 | 系统不自动再寄，联系卖家后逐案处理；isekai 到季末自动终结 |
| `active_reservation_on_closed_listing` | 非待寄挂单上仍有效的寄件预约（装备占用不会自行释放） | **开放寄售前必须为 0**（输出的 `reservation_gate_clear` 为 `true`）；非零是旧版本季末关闭留下的存量，系统不自愈，须先由维护者决定清理办法 |
| `rechecked_quarantine_still_active` | 仍停在初始版本、现在就能解除的隔离：最近一次结束的重检是已完成，且没有排队或执行中的重检（完成之后又被取消的不计入） | 在 Admin 隔离详情页解除或交还原 owner |
| `quarantine_recheck_unconfirmed` | 重检没有给出确认的 active 隔离，按 `recheck` 分组。`retrying`：重检已被领取 7 次以上仍未得到结论（退避已到 300 秒上限），原因不在清单里区分；`cancelled`：停在初始版本、没有排队或执行中的重检，且最近一次重检被取消 | `cancelled`：在隔离详情页重新发起重检；重排后仍被取消即停止重试，对照隔离详情页的观察人工核对（发件人不在白名单、解析器版本已变更等情形重排多少次都会再被取消；取消原因目前不写入日志）。`retrying`：先查 Worker 日志与该世界的邮件 Cookie / 读取状态（会话失效、限流、账号忙、未配置网关、原信已不在收件列表都会让重检一直重试）；只有日志出现“隔离重检的重读未被采信”（warn，`code=evidence_conflict`）时才是原信的清单或认证身份与已存观察不一致，系统不解除，核对原信后由维护者在游戏内人工处理或等它恢复一致；日志为“隔离自动交接失败，保留隔离并退避”时是交还旧 owner 一直失败，登记给维护者，不要在游戏内处理——这条日志是 debug 级，默认日志级别下看不到，须临时调高 Worker 日志级别确认 |

`quarantine_recheck_unconfirmed` 的补充说明：长期重试的重检每封每 300 秒重读一轮，每轮包含收件列表、详情页与认证身份读取（多个只读请求），并占用该世界的邮件会话；这类隔离积累较多时会挤占收件与派发的会话时间，系统目前不设重试次数上限。读不出收件人、或同名换了 UID 的来信每次重读都必然不一致，属于确定会长期重试的一类。维护者在游戏内人工处理原信之后，隔离仍是 active、重检仍按 300 秒重试，该项计数不会归零（隔离的人工结案状态尚未提供，留给维护者决定），不代表处理没有生效。隔离已被解除而仍有排队重检时，重检在重读成功且读到未曾入账的内容时收口为取消；原信已从收件列表消失的，重检会一直按暂时不可用重试，且因隔离已不是 active 而不出现在本清单里；重读到已入账内容的以完成收口，个别在交还旧 owner 一步持续失败的同样长期重试。这两类残留只能从 Worker 日志与 `mail_quarantine_rechecks` 表看到。变更寄售解析器版本常量之前须先处理隔离追加观察命令的请求摘要，否则已重读过的隔离此后的重检全部被取消、初始版本的隔离无法解除。

撤回寄还件由 Worker 在卖家领取后自动收口（挂单 `closed / withdrawn_delivered`），没有人工确认入口。观察要求当前邮件会话与寄出时是同一凭据的同一版本：寄出后换过 Cookie 的寄还件、以及游戏内已读不到 Sent 详情的寄还件会一直停在 `withdrawal_pending`；isekai 季末前未及读到领取结果的随季末收口关闭，订单仍显示撤回中。

季末关闭在到达冻结季末后按残留集合反复执行，直到残留为空（规则见[寄售市场](../docs/business-rules.md#寄售市场)的“季末残留收口”）。Worker 日志 `season_close_residual`（warn，同一季窗限频）表示一轮季末关闭没有让残留集合发生任何变化：同一残留不再重复执行，直到集合变化或 Worker 重启。此时按残留集合排查：旧季仍未终态的挂单、仍停在代管类状态的 position、未起写的 Take，以及 position 已季末终结而未付款的 `sale_pending` 挂单，对照 Worker 同期的“寄售季末关闭失败”日志核对哪一行没有被关闭。已起写而结果未证的 Take 与已收款未退款的成交不在残留集合内，**不会**触发该告警，没有告警不代表没有这两类存量：它们只能用滞留清单查看（`manual_reconcile_disposition_work` 中 `write_started` 为 `true` 的 Take、`funded_sale_past_season`），前者按原 attempt 核对后经订单或隔离复核收口，后者按滞留清单 `funded_sale_past_season` 一行处理：原件腿查得清的由 Admin 执行季末退款，查不清的 `refund_season` 会被拒，逐案登记。

退款类处置与挂单出口的对应（规则见[寄售市场](../docs/business-rules.md#寄售市场)的“退款后的挂单去向”与“退款前的原件核对”）：`refund_returned` 成功即把挂单转为 `held_off_market / paid_returned`，不需要后续操作；`refund_season` 之后挂单由季末残留收口关闭；`refund_lost` 之后还须在该 position 上执行灭失确认，挂单才关闭为 `closed / loss_confirmed`，在此之前它列在 `refund_closed_sale_pending`。灭失确认只在原件确实收不回时通过：原件从未寄出（没有建过原件交割轮，或交割轮已建而投递仍停在 `prepared` / `pending`、没有起写——`refund_lost` 之后这条投递不会再被领取），或原件腿退件接管的 Take 未起写且投递已终止（`failed` / `manual_reconcile`）。原件交割投递在退款之前已被执行器领取（`claimed`）而尚未起写的，灭失确认仍被拒为 `evidence_conflict` 并留一条核对记录：不要重试，isekai 等季末残留收口关闭挂单（`season_closed`，不建立灭失事实）。该 Take 仍可被 Worker 领取、执行中，或已起写而未消费时，灭失确认被拒为 `evidence_conflict` 并留一条核对记录，等 Take 有结论后以新命令重试；因此原件已被退回并接管的订单，先等退件 Take 有结论再决定按 `refund_returned` 还是 `refund_lost` 退款。原件腿已有退件消费且 position 为 `committed`（原件已领回在库）时一律用 `refund_returned`：此时 `refund_lost` 被拒为 `action_not_allowed`，资金不动；装备之后若在库内灭失，再对已下架的挂单执行灭失确认。若 `refund_lost` 之后原件仍被取回（position 回到 `committed`），灭失确认一律被拒，装备在 Bot 代管而挂单停在 `sale_pending`：这类订单目前没有自动出口，留在 `refund_closed_sale_pending`，由维护者逐案决定。Take 已起写而没有消费证明的订单同样如此：`refund_lost` 之后灭失确认一直被拒，没有自动出口，列在 `refund_closed_sale_pending`。退款被拒为 `evidence_conflict` 或 `evidence_unproven` 而退款证据本身无误时，先看订单证据里原件腿的寄出：已有领取观察、寄出结果未知或已寄出而没有退件接管记录的订单不退款，逐案核对原件去向。已寄出而没有退件接管记录的，若该轮原件的系统退件正停在 `suspected_system_rts` 隔离，先按[寄售退件的人工解除接管](#寄售市场的停用与恢复)核对并解除为接管，再以新命令 ID 重试退款；没有退件来信、或解除返回“证据未证明”的才逐案登记。三种退款的原件核对都只要求接管记录存在；`refund_returned` 另要求退件已消费、原件回到 `committed`，position 已季末终结时领回无法消费（见该节“没有出口的情形”），只能走 `refund_season`。寄出结果未知只有一种例外，且只对 `refund_season`：position 已季末终结，原件交割的每次起写都已被系统证明未写信并作废（依据 `executor_no_write` 或 `compose_discarded`；含累计 5 次作废、履约因 `consignment_dispatch_void_limit` 转人工的），没有任何 Sent 绑定、证据行、退件接管记录与指向这些尝试的证据命令时，视为从未寄出，可以退款。季末未到、仍有未作废的起写、作废后收到过迟到证据（履约为 `consignment_dispatch_sent_after_void`，或只在命令账本里留下被拒的证据命令）、投递或履约因其他原因转人工的照旧被拒为 `evidence_unproven`，`refund_lost` 与 `refund_returned` 不适用这一例外；这些订单目前没有系统出口，逐案登记给维护者。此前被拒的命令 ID 重放仍返回原拒绝，条件满足后须提交新命令。已建原件交割轮而未寄出就退款的订单（含上述例外），退款成功后原件交割的履约行不会被收口（投递停在 `prepared` / `pending` / `claimed`，履约为未终结或 `manual_reconcile`），订单态因此长期显示为 `reconcile`，买家领取退款后也不会变为 `cancelled`：是否办结以退款腿的阶段为准。修复之前已按 `refund_returned` 退款而挂单仍是 `sale_pending` 的存量不会被自动改走，同样列在 `refund_closed_sale_pending`，由人工核对。isekai 未付载体的退件在不能定论时不落处置：Worker 每轮（空闲时约 30 秒一轮）重判，日志为 `kind=resolve_return`、`code=evidence_unproven`：同一退件、同一拒绝码首次被拒时记一条 warn（“恢复处置被确定拒绝，等待事实补齐”），之后每 30 分钟至多一条 warn，其间的重判只记 debug（Worker 重启后重新从 warn 开始），不触发运维告警信号；到季末后按“只了结载体腿”处置，挂单随残留收口关闭。

寄件处置（Take / RTS）工作项被领取后先按持久事实裁决，再决定是否外写：尚未起写的照常准备、起写、执行；起写没有确认提交时（存储暂不可用、提交结果未知，或 isekai 的 Take 季窗已结束）把工作放回待执行并按持久化的退避时刻重试，不转人工，起写行仍保证外写至多一次；季窗已结束的 Take 不会再起写，由季末残留收口终结这份未起写的工作（季窗判据只管寄件入库的 Take，退件接管的 Take 起写不看季窗，见下文“寄售退件的人工解除接管”里没有出口的情形）；已有结论性证明而收口前中断的，租约过期后重新领取时直接收口为成功，不再准备、不再外写；已起写而没有证明的转 `manual_reconcile`（失败码 `already_committed`），按原 attempt 人工核对，绝不重发。证明应用遇到暂时性失败时在本轮内以同一份证明有界重试（最多 3 次，间隔 1 秒、2 秒，不越过本轮截止），仍失败则保留租约、等过期后按上述规则重新裁决。退件接管的 Take 同理：Take 已证明而消费遇到暂时性失败时，Worker 以同一份证明有界重试（日志码 `take_consume_retry`），重试耗尽记 `take_consume_unconfirmed`（带接管、工作、投递、attempt 与 fence，不含凭据），该笔按原 attempt 人工核对；消费因持久事实不成立而被拒（如 position 已不在 `in_transit`）时走同一条路径，整笔回滚、投递仍停在 `claimed`。消费成功的同一事务把这条 Take 投递由 `claimed` 记为 `succeeded`，它随即退出投递积压告警与寄售邮件存量；Take 只执行一次，现金腿阻断只随消费提交解除，Take 结果未知时保持打开。

### 装备数据密钥轮换

1. 停止旧写入角色，把新钥设为当前写入钥，保留原钥供解密。按[密钥配置与保留期](keys/README.md#轮换步骤)更新角色配置并取可恢复的停机备份。
2. 先运行 `auction-cli keys reencrypt --domain equipment` 演练，再加 `--apply --actor <操作者> --receipt <绝对路径>` 离线重封。确认回执完成全域扫描，分别检查拍卖装备、活动寄售登记、逻辑重放比较钥的计数。已经退休的登记信封跳过，旧的逻辑比较钥仍服务既有账本。
3. 执行 `auction-cli keys status --require-current-equipment`。旧引用必须为零，且三处来源的全部活动信封都必须能仅用当前钥开封。收到部分回执或核对失败时，保留原钥并修复后重跑。
4. 在隔离库恢复备份，按该恢复点所需的历史密钥配置复核开封、登记命令原样重放及改 key 冲突，并检查恢复后的运行角色 ACL。确认历史备份、PITR 和诊断归档所需的旧钥均已安排受控保管。全域扫描、零旧引用、仅用新钥开封和恢复副本验证均通过，且满足[旧密钥保留期](keys/README.md#旧密钥保留期)后，才可从在线密钥环移除原钥。

### 结算退件处理

被拒收或过期退回的卖方货款、买家退款与流拍/撤拍寄回，每封系统退件一个案件，规则见[docs/guide/mail-flows.md#结算退件](../docs/guide/mail-flows.md#结算退件)。在 Admin “结算退件”页列表中缺省只看未结案案件，进入详情先看“资产位置”：已寄出不等于已领取，退件停在 Bot 收件箱时资产尚未领回，领回证明成立后才算已领回；代管是替原权利人保管，权益保留，不是 Bot 自有资金。

| 案件 | 做法 |
| --- | --- |
| 已绑定、待决定，退回资产与原派发一致 | 原收件人仍应收到时选“领回并补寄”（补寄只寄原冻结收件人，金额与附件不变，每案最多 3 次、不含首寄，次数由建案时冻结；收件人账号改过名时补寄不会寄出，履约停在 `pending`、失败码 `recipient_unavailable` 并按退避重试，改回原名后自动继续）；暂不寄出时选“领回后代管”（以后可从代管补寄）。两者都只在本地提交持久 Take，由 Worker 激活、投递 Worker 执行，案件先进入“领回中” |
| 已绑定、资产不一致或义务已不可补寄 | 详情的阻断原因会写明；只能“领回后代管”（资产一致时）或“留箱结案”。留箱是明确例外：资产留在 Bot 收件箱记为退回待领取，原权利人的权益保留。例外：恢复记录已确认收回装备（`equipment_recovered`）且尚未完成时，它的买方退款退件不能留箱（阻断原因同为 `obligation_ineligible`），只能领回；此时若退回资产又与原派发不一致，领回与留箱都被拒，案件没有可用动作，保持待决定并上报维护者，不要在游戏内手工领取 |
| 已绑定、阻断原因“原发送未核实”（`send_unresolved`） | 原派发写出结果未知后被退回，资金占用仍是未知：先收口原发送再处理。货款可按“投递长时间停在 `manual_reconcile`”一行用 `auction-cli settlement confirm-sent` 提交人工 Sent 证明（资金账户已冻结时同样可用，租约过期的结果未知同样适用）；退款不支持人工 Sent，等待邮箱维护自动 Sent 恢复。收口后案件自动变为可领回，履约仍归案件，不会被改回等待领取。不要“留箱”或在游戏内手工领取 |
| `untrusted` 隔离 | 来源未证明，只能“标记已核对”结案，不授予领取、补寄或资金动作 |
| `unbound` 隔离 | “重新核验”交给 Worker 只读读取收件箱中的原退件，能证明系统来源、资产与唯一原派发时改为待决定；读不到或仍不成立时保持隔离，可“标记已核对”结案。不要人工指定义务或在游戏内领取 |
| 已代管 | 需要再寄时选“从代管补寄”，同样只寄原冻结收件人并受冻结上限约束 |

命令带 `command_id` 与案件版本。页面提示结果未知（超时、断网、5xx）时，只在页面“未决命令”区按原命令重试，不要另起新命令；返回 409（版本已变、状态或资格不符等）表示案件已不同于页面所见，页面会重读，看过最新状态再决定。

Take 结果未知（`take_unknown`）时案件停在人工核对：不要在游戏内手工领取，也不要在投递台对该 Take 投递重试或声明结果（投递台会拒绝）。系统只认可验证的领取证明：邮箱维护在原 Take 会话里复核原退件，详情页的收件人等于执行 Take 的凭据所属账号的预期玩家名（凭据未登记预期名称时不能自动收口），发件人、主题、原退件正文与逐条 `Removed attachment:` 领取回执都与领取前一致时按领回证明收口（资金返还一次，再按计划补寄或代管），原资产完整仍在即重新排队执行 Take（每条最多 2 次）；自动重排用满后，若原完整资产仍在且可领取，详情出现“再次领回”，它只重新排队同一 Take、不消耗也不重置自动重排预算，并使用新的 fence；这次执行冻结的是执行当时的数据库凭据身份（凭据在观察之后换过时即当前凭据），执行前预检仍在该会话里按原退件 MID 逐项核对发件人、可领取与冻结资产，对不上就不写出、案件回到结果未知。原 Take 冻结的凭据已停用、失效或换了版本、而案件最近一次事件又不是原会话的观察时（原因 `session_changed`），邮箱维护无法再以原会话复核：凭据版本只增不减，重新启用也回不到原版本，案件不会自动继续，按本节末尾的做法核对后上报维护者。上述都会在案件事件里留下记录（`take_proven` 的 `proof=action_recovered_inbox_v1`、`take_activated` 的 `requeued=true`、观察 `take_observed` 或再次领回 `take_retry_requested`）。附件已为空但没有对应回执、Take 在准备期就被确定拒绝（结果记录未开始写出）时系统自动以新 fence 重新执行，最多两次（事件 `take_activated` 的 `reason=take_not_started`）；激活前的同邮件冲突在另一意图确定从未执行后自动交接（事件 `take_requested` 的 `handover=true`），此后投递台会拒绝重试那条原意图。邮件整体缺失、资产不全、自动重排用满后仍不可领取、回执不成立或同邮件冲突仍未解除（案件事件 `take_unknown`；详情 `take_unknown_reason` 与 `settlement_return_take_unknown` 告警按原因分作用域，动作保持 pending）时案件保持打开，`settlement_return_take_unknown` 告警持续活动并继续计入导航待办，但不计入 `settlement_return_quarantined` 隔离告警（可在告警台静默重复通知）；结算退件 Take 投递归案件所有，不计入投递人工对账、积压与失败告警。仍无法收口的案件在游戏内核对 Bot 收件箱中原退件是否仍在，记录结论后上报维护者，不要人工改库。

待重新核验（`recheck_pending`）的案件需要 Worker 能只读读取该世界的 MoogleMail：未启用邮件、该世界未配置、Worker 已停止（最近一次心跳为 `stopping`）或最近一次心跳过期超过一个 TTL（30 秒）时，详情显示“核验能力不可用”，案件保持待核验并继续计入隔离告警，恢复能力（启用 MoogleMail 并重启 Worker）后自动继续，不需要重新提交。

结算退件 Take 只以数据库邮件凭据（持久凭据 ID 与版本）执行，结果未知时才能在原会话巡检收口。Worker 只配置了 Cookie（敏感 TOML 的 `mooglemail_cookie`，没有数据库凭据）、未启用邮件，或数据库凭据在运行中失效时，已提交的领回不激活、已激活的 Take 投递不被领取，案件停在待领回（`take_pending`），详情显示“领回能力不可用”（判定口径与核验能力相同，键为心跳详情的 `settlement_return_take_worlds`，Worker 每次发布心跳时按当前凭据重新声明）；在 Admin“Cookie 池”页录入并启用该世界的邮件凭据、重启 Worker 后自动继续，不要在游戏内手工领取。

### 结算退件代管查询

只读核对代管与留箱结案的资产（在只读事务中执行，不修改任何行）：

```sql
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY;
-- 代管中：原权利人、代管 Credits 与装备 EID、领回证明时刻
SELECT c.return_mail_id, c.world_id, o.obligation_kind, d.recipient AS beneficiary,
       t.credits, t.attachment_ids, t.proven_at
FROM public.settlement_return_cases AS c
JOIN public.settlement_return_takes AS t ON t.return_mail_id = c.return_mail_id
JOIN public.deliveries AS d ON d.id = t.original_delivery_id
LEFT JOIN public.settlement_obligations AS o ON o.id = c.obligation_id
WHERE c.status = 'held'
ORDER BY t.proven_at;
-- 留箱结案：资产仍在 Bot 收件箱（退回待领取），按退件 MID 在游戏内核对
SELECT c.return_mail_id, c.world_id, i.external_mail_id, d.recipient AS beneficiary, c.closed_at
FROM public.settlement_return_cases AS c
JOIN public.inbound_mail AS i ON i.id = c.return_mail_id
LEFT JOIN public.deliveries AS d ON d.id = c.delivery_id
WHERE c.status = 'inbox_closed'
ORDER BY c.closed_at;
-- 未结案案件按状态计数（与导航待办和三类退件告警同一口径）
SELECT status, count(*) FROM public.settlement_return_cases
WHERE closed_at IS NULL GROUP BY status ORDER BY status;
ROLLBACK;
```

代管现金在偿付报告中计为代管负债、与待付二选一只计一次；装备按 `custody_<义务种类>` 原因计入应持，留箱的按 `returned_in_inbox_<义务种类>` 计为待核对。余额观察早于最近一次现金领回证明时偿付结论为 `unknown`，等下一次余额观察。

## 备份与恢复

例行备份用 `auction-cli backup scheduled` 配合独立 systemd timer，包含磁盘门禁、本地保留与不可变回执；可选 `[backup.scope]` 把运行配置、加密诊断证据与部署回执打包为 age 密文，并用 `backup scope-extract` 校验。启用与故障处理见[定时备份](deploy/RECOVERY.md#定时备份)；升级前恢复点继续用手动 `backup create/verify`；恢复、重建与演练见[ops/deploy/RECOVERY.md](deploy/RECOVERY.md)。

WAL：`archive_command` 调用 `wal archive` 压缩、age 加密并 fsync 到本机暂存；`auction-base-backup.timer` 每周运行 `wal base-backup`，`auction-wal-upload.timer` 每 5 分钟运行 `wal upload` 上传 R2 的 `<prefix>/wal/` 与 `<prefix>/base/`，校验后删本地 WAL、基础备份保留最近 3 份。`archive_mode` 默认 `off`，开启须重启 PostgreSQL 并受[停机时段保护](#停机时段保护)约束；顺序与回退见[WAL 归档与时间点恢复](deploy/RECOVERY.md#wal-归档与时间点恢复)。

## 故障排查

| 现象 | 排查 |
| --- | --- |
| 进程不就绪，日志提示 schema 版本不符 | 停服后执行 `auction-cli db migrate --owner-secrets <owner 文件>`（分体部署用 `service restart --owner-secrets <owner 文件>`） |
| 预检报“服务数据库账号 … 不是迁移 081 授权的运行账号” | 三角色 `secrets.toml` 的 `[database].username` 改为 `auction_runtime`，库 owner 保持迁移 owner；`common.toml` 的 `[database_roles] owner` 填迁移 owner 名 |
| 迁移报“运行时角色 auction_runtime 不存在” | 先按首次部署步骤创建该 LOGIN 角色，再重跑迁移；不要用 owner 账号顶替服务账号 |
| `service start` 卡在 Worker readiness | 确认 `[worker.control]` 已启用、`allowed_peer_uids` 含 0、`/run/hv-auction/worker` 存在且权限正确 |
| Admin 启动报 runtime 文件与启动配置不一致 | runtime 文件已被更新但进程尚未用新配置重启：用 `auction-cli service restart` 整体重启 |
| 论坛出价被跳过，日志出现“论坛显示名已被其他用户占用” | 人工确认占名记录后先 `auction-cli user rename-preview` 再 `user rename` 释放名字，见[apps/auction-cli/README.md#论坛撞名后释放旧名](../apps/auction-cli/README.md#论坛撞名后释放旧名)；对象有未完结结算义务时按该节的拒绝条件处理 |
| Worker 启动失败：凭据所有权已被占用 | 另一个 Worker（或正在执行的 `auction-cli funds`）持有邮件/论坛 Cookie 所有权；确认只运行一个 Worker |
| Public 启动失败：realtime consumer 已被占用 | 两个 Public 实例使用了相同的 `realtime.consumer_key` |
| 数据库重启或会话被终止后 Public 短暂未就绪，日志出现“重新取得所有权” | 自动恢复，无需重启 Public；持续“重取所有权失败”且为已被占用，说明另一实例使用相同 `realtime.consumer_key` 或旧会话尚未被数据库释放 |
| 浏览器写请求返回 `origin_forbidden` | `allowed_origins` 与浏览器访问的 origin 不完全一致（协议、主机、端口） |
| 所有客户端被同一地址限流 | 反向代理地址未加入 `trusted_proxy_cidrs`，服务端把代理当作客户端 |
| 页面返回 503 | 程序不是内嵌页面构建（`web-embed`），或内嵌资源缺失 |
| 投递长时间停在 `manual_reconcile` | 结果未知，需在“投递队列”人工对账；不要直接改数据库。来源为 `consignment_disposition` 的投递（寄售处置与退件接管的 Take）例外：投递队列的全部动作都拒绝它，按[寄售退件的人工解除接管](#寄售市场的停用与恢复)与[寄售滞留清单](#寄售滞留清单)的 `manual_reconcile_disposition_work` 处理。对账返回 `delivery_sent_sighted` 时说明 Sent 已有该结算义务的邮件，改用 `auction-cli settlement confirm-sent`（失败码 `write_unknown` 与发送租约过期的 `lease_expired_outcome_unknown` 都接受；资金账户处于 `frozen` 时也可确认，确认只把未知占用记为已支出、不解冻，之后做一次零额 `funds reconcile` 复核；租约过期的确认要求数据库已迁移到 `000174`，否则被拒且不写任何行）；被外部恢复核对凭 Sent 匹配隔离的投递（失败码 `external_recovery_sent_match`、`external_recovery_payload_match`）也返回该码，但 `confirm-sent` 不接受它们，保持人工核对状态并按[ops/deploy/RECOVERY.md#6-外部历史核对与启动](deploy/RECOVERY.md#6-外部历史核对与启动)步骤 4 列入清单；重试或释放返回 `settlement_obligation_ineligible` 时说明成交已撤销、该投递已不是义务的当前派发，或恢复流程已接管它被退回的邮件（重寄只归恢复流程），不要再尝试重新激活，按“结算恢复”页的结论核对 |
| 货款或退款投递 `failed`，“投递队列”的重试、释放与对账都返回 `funded_delivery` | 投递已占用资金分配，Admin 动作不处理。用 `auction-cli settlement release-unsent <DELIVERY_UUID>` 预览：`eligible=true` 说明系统已记录这次发送没有开始外写，按预览给出的版本与确认短语执行后占用恢复、旧投递退役，义务由 Worker 换新投递重寄（`strict_cash` 下同账户被延期的其他现金外发随之恢复）。预览列出阻断码时不要绕过：`requires_system_unsent_proof` 表示结果未知或缺少未外写记录，按上一行等待 Sent 恢复或提交人工 Sent 证明；确未寄出且 Sent 里没有邮件的这类投递目前没有出口，记录后交维护者决定。退件案件授权的补寄同样可以释放：案件保持待补寄，等换号重寄的派发寄出并取得 Sent 证明后自动结束。不要直接改数据库 |
| `deploy` 报“仍有 N 笔已越过 sending 围栏的投递在途” | 门禁只拒绝部署，不改队列或租约。等待这些 delivery/PM 完成（或在 Admin 核对后处置），必要时调大 `--send-gate-timeout-seconds`；不得用停机打断外部写入 |
| `deploy` 报“制品内嵌 schema 版本低于数据库” | 这是回退方向：不要用 `deploy` 覆盖新版库；按[程序回退](deploy/RECOVERY.md#程序回退)核对 `(E,D]` 区间，含 `breaking` 时恢复升级前备份 |
| `deploy` 报“迁移演练回执核对失败” | 逐项核对回执：7 天内、提交/包名/CLI 摘要与本次制品一致、备份 schema 等于当前库、迁移区间恰好为当前→候选、readiness 全 200 且 `consistency_check.work_item=W11.4`、`conclusion=passed`、无 `anomalies`、停机时间线落在演练起止之内且停机恢复就绪时刻不早于最近一次 readiness 探测、窗口不低于三倍实测；不符就重做演练，不改回执 |
| `service restart` 报“数据库连接预算”相关错误 | 按[数据库连接预算与启用顺序](#数据库连接预算与启用顺序)核对三角色 `[database_pool]`、并行 CLI 与外部预留，不要只调大单角色池 |
| `rollback` 报“已开启一口价挂单，本次 rollback 在停机前拒绝” | 没有停止任何服务。开启寄售的主机没有就地回退，按[升级](#升级)“回退”一段的三条出路处理 |
| 某个世界的投递反复以 `compose_not_clean` 延后，寄售派发一直不起写 | 该账号写信页有残留草稿，见[写信页残留草稿](#写信页残留草稿) |
| 寄售订单长时间显示未知派发，投递停在 `sending` | 见[寄售派发结果未知的收口](#寄售派发结果未知的收口)；不要重寄 |

### Panic 排障

release 开启整数溢出检查，原生保留 `panic = "unwind"`；溢出会失败关闭并进入已有 panic 边界，但**不证明业务已回滚**，尤其不能据此重发外部写入。先按 `auction::panic` target 定位线程与源码 `file`、`line`、`column`；`payload` 只显示静态字符串，格式化 String 或其他类型均为固定占位，顶层 join 日志只显示 `panic`、`cancelled` 或 `other`。不要求采集完整 payload、凭据或外部响应来排障。再查看 `auction_worker_task_panics_total{loop,owner}` 的增量，关联 `auction::diagnostics` 的 `phase=item_panic`、`safe_kind=task_panic`；该指标按闭集循环预置零值，进程重启归零，只覆盖工作项子任务的 join 收口，不是工作项尝试次数。

| 工作项 | panic 后的现状 |
| --- | --- |
| 生命周期 | 首次 panic 写 fenced terminal，后续自动领取排除；人工按 owner 路径处理 |
| 结算 | 首次 panic 写 terminal 并追加审计，后续自动领取排除 |
| 履约、恢复 action | 首次 panic 转 `manual_reconcile`，不自动重试 |
| delivery | claimed 可重领并计次；sending 到期加 grace 后转人工 |
| 邮箱轮询 | panic 不增加连续失败数；重启后可重领，成功清零 |
| 论坛 | 发布领取计次但无封顶；过期 claim 按未知写入对账 |
| PM | 发送前可重领；sending 到期转人工，只读对账不重寄 |
| 告警批次 | 已有三次上限，耗尽进入 failed/retry_exhausted |

慢速代理与直接关键循环仍失败关闭；邮件、论坛、PM、告警叶子直接执行，panic 会退出常驻任务并触发 Worker 排空并非零退出（分体 Worker 由 `Restart=on-failure` 拉起，Public/Admin 不连带停止）。普通 Public/Admin handler panic 由 HTTP 边界捕获并返回 500，不等同于整个角色退出。系统不提供新的通用人工恢复 CLI：先核对持久状态和原命令结果，再决定人工操作；未知外写绝不自动重发。

### SQL 失败诊断

先按既有命令、拍卖、lot 或投递标识关联失败日志。带安全上下文的错误在原中文原因后附加方括号字段：`sqlx_kind` 区分数据库错误与连接池、传输、解码等失败；`sqlstate_class` 为两位类别，`sqlstate` 为五位代码；`constraint`、`table` 可定位迁移中的约束、索引或表。字段规则的唯一说明见[crates/auction-storage/README.md#sql-错误安全上下文](../crates/auction-storage/README.md#sql-错误安全上下文)。

`none` 表示驱动未提供该字段，`invalid` 表示诊断字段格式异常；部分触发器错误没有约束名或表名，不能据此认定没有约束拒绝。结合制品/迁移版本、原业务上下文和持久状态排查，不收集驱动 message/detail/hint、SQL、绑定值、连接串或凭据。仅记录 `safe_kind` 的日志仍只有分类，并非每个失败入口都输出增强文本。SQLSTATE 和错误文本用于定位原因，不能据此自动重试、重发邮件或认定提交已回滚；继续遵循原事务 owner 的类型化判定与未知结果对账流程。安全上下文没有配置开关，日志过滤器也不能撤销已经写入日志或失败安全详情的增强文本。

## 运行时开关

开关名称、消费角色、TOML 基线、覆盖优先级与刷新语义见[ops/config/README.md#数据库运行时开关](config/README.md#数据库运行时开关)。通过 `auction-cli switch list` 读取 revision，再用稳定命令 ID、期望版本、actor 与原因 set/clear，参数见[运行时开关](../apps/auction-cli/README.md#运行时开关)。切 classified 前须审阅[影子样本](#审计就绪影子观察)，系统不自动推进。

`disposition_read_mode` 缺省 `shadow` 继续显示旧口径裁决值，只把分类差异写进 `auction::shadow` 与 `auction_shadow_mismatch_total{owner="disposition_reads"}`；`classified` 才把统一处置事实变成可见口径（须先观察差异并经用户批准）；`legacy` 是回退，只改读谓词、不删处置事实。两条口径由同一语句级快照配对读取。`metrics_reject_forwarded_requests` 是安全策略，只允许在线收紧：`set true` 和 `clear` 成功，`set false` 固定拒绝并以退出码 5 失败；放宽须改 common 的 `[metrics] reject_forwarded_requests` 并重启。

clear 或到期只回到 TOML 基线（不一定是 legacy/false）。无期限覆盖需 `--no-expiry`，跨重启保留；改 TOML 不会清除它。Admin `/config` 卡片显示数据库意图、版本、期限、操作者、原因与 Admin 自身实际值，不能替 Public/Worker 确认。通过各角色受限指标入口核对 `auction_runtime_switch_refresh_successes_total`、`..._failures_total`、`..._snapshot_age_seconds`、`..._applied_revision` 与 `..._effective_value`；年龄 -1 表示未成功，明显超过两个刷新周期按 stale 处理。审计分类累计不因切换清零；程序回退须使用已登记兼容且显式启用兼容模式的旧程序，按[程序回退](deploy/RECOVERY.md#程序回退)核对超前区间。

<a id="主动暂停外部访问w19"></a>

### 主动暂停外部访问

人工使用账号、事故处置或恢复后安全启动时，用带到期时间的暂停标记阻止**全部**新外部请求。可在 Admin `/config` 的运行时开关卡片中两阶段确认后暂停或恢复（期限最长 7 天，结果未知时按“原样重试”提交同一命令），也可用 CLI：

```bash
auction-cli --config-dir /etc/auction switch set external_access_paused true \
  --expires-at 2026-11-04T12:00:00Z \
  --command-id <稳定UUID> --expected-revision <list中的版本> \
  --actor <操作者说明> --reason <非接触发账号的操作>
```

- Worker 在每个循环边界判定：MoogleMail 收件与维护、delivery 发送、结算履约、恢复、资产对账、论坛同步与回帖导入，以及被超提醒的论坛私信（发送与只读核对）都不开始新轮次或新批次；Admin 手工装备读取与 CLI `mail inspect-sent` 因经 Worker control 执行而同样被拦截（`409 paused` / CLI 明确报“外部访问已暂停”）。
- 与按世界暂停收件并存：按世界暂停只停该世界的业务收件，全局暂停停全部外部访问；两者同时生效时以全局暂停为准。
- 暂停只阻止发起新请求，不撤销已进入 sending 围栏或已领取的写入；这些写入按自身 lease 与预算完成，不会重发。
- 到期由数据库事实自动回落（`expire` 收口由 Worker 追加），不需要手工 clear；需要立即恢复时执行 `switch clear external_access_paused`。核对方式与其它开关相同：Admin `/config` 卡片 + `auction_runtime_switch_effective_value{switch="external_access_paused"}`。
