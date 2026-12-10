# auction-config

[docs/README.md](../../docs/README.md) · [ops/config/README.md](../../ops/config/README.md) · [ops/config/examples](../../ops/config/examples)

TOML 配置的加载、合并与校验：角色文件、公共文件、敏感文件、Admin runtime 文件与维护凭据，以及首次部署的配置生成。角色运行配置在启动前校验，CLI 专用备份参数由 CLI 显式校验；错误只给出路径与字段提示，绝不回显秘密值。

## 公开接口

| 接口 | 用途 |
| --- | --- |
| `AppConfig::load(role)` | 读取 `AUCTION_CONFIG_FILE`；未设置时尝试运行目录下的 `ops/config/<role>.toml`（不是仓库模板）；不存在时使用内置默认值。Admin 的 `auction-config/admin.toml` 发现与首次设置由 Admin 装配根另行处理 |
| `AppConfig::load_from_path(role, path)` | 从显式路径加载（`auction-server`、`auction-cli` 使用） |
| `BackupConfig`、`BackupOffsiteConfig`、`AppConfig::validate_backup()` | CLI 专用本地策略、age 公钥/R2 目的地及成对敏感凭据和 HTTPS 打卡地址校验；不改变常驻角色的运行行为 |
| `AppConfig` 字段 | 已合并、已校验的非敏感配置：listener、metrics、tracing、realtime、auction、worker、http_security、session、路径、`web`（`WebConfig`）、`admin_runtime`、装备规则与 `bot_players` 投影 |
| `AppConfig` getter | 敏感值只经显式 getter 暴露：`database_url()`、`admin_actor()/admin_secret()`、四组数据密钥与 `data_key_current(domain)`/`data_key_previous(domain)` 及其组合 `data_key_inputs(domain)`、Cookie、`tracing_headers()`；`Debug` 输出已脱敏 |
| `AppConfig::consignment`、`ConsignmentConfig` | 三角色共用的已校验寄售配置，含 `reservation_ttl_hours`、`isekai_preclose_days` 等字段；关闭时仍校验，字段与范围见[ops/config/README.md#寄售服务](../../ops/config/README.md#寄售服务) |
| `WebConfig`、`WEB_STACK_RECEIPT_FILE`、`process_consignment_activation`、`WebStackBinary`、`WebStackFacts`、`validate_web_stack`、`consignment_activation`、`CONSIGNMENT_COMPLETE` | 解析 `[web].mount_root` 与 `RECEIPT.v1` 路径；由装配根与 CLI 传入本进程构建号（`auction-observability`）与编译期事实，按页面栈回执与二进制摘要统一裁决寄售开启与否 |
| `backup_heartbeat_success_url()/backup_heartbeat_failure_url()` | 只供 CLI 交给备份传输适配器的可选地址；省略或空字符串均表示未配置，不可写入日志或回执 |
| `backup_r2_access_key_id()/backup_r2_secret_access_key()` | Worker 敏感文件中的 bucket 对象读写令牌，只交给备份适配器；无环境、实例元数据、age 私钥或口令入口 |
| `TomlRuntimeFileStore`、`RuntimeFileStamp`、`load_worker_hot_config`、`worker_hot_config` | Admin runtime 文件的读取与原子替换（临时文件 + rename + 目录同步 + 独立锁文件），以及 Worker 30 秒热读取所需的增量代次检查与热字段快照加载 |
| `load_postgres_maintenance_secrets` / `load_postgres_owner_secrets` | 读取建库/重建维护凭据与迁移 owner 凭据（仅 `auction-cli` 使用） |
| `load_mooglemail_keyenv` | 读取本地联调用的 `.keyenv`（`hv-ck-key1` 为 Bot 号，`hv-ck-key2` 为测试号） |
| `StandardCronSchedule` | 保留旧版五字段 cron 输入语法，支持描述符、`@every` 与 `TZ=`/`CRON_TZ=` 前缀；日历触发由本模块按墙上时间计算；日/星期字段为 `*`、`?`、`*/1` 时是通配（只看另一字段），`*/N`（N>1）是受限字段，两字段都受限时取并集 |
| `FirstRunConfig` | 首次设置表单到三角色配置目录的原子物化 |
| `managed_runtime_directory` | 合并部署配置目录对应的同级运行目录 `.<目录名>.server` |

## 加载流程

1. 固定角色文件的绝对路径，按角色解析（Public 的 `[session]` 只接受 `max_public_sessions`，旧的时长字段被拒绝）。
2. 以角色文件所在目录解析 `common_file`、`secrets_file`、`runtime_config_file`、`worker_config_file`（仅 Admin）等相对路径，读取公共文件（闭集，拒绝角色字段混入；各区块必须是 TOML 表）。
3. 读取敏感文件：`[database]` 五字段或兼容的 `database_url`（二者互斥）、Cookie、OTLP headers、Admin 凭据、四组数据密钥（标识与材料必须成对）与各域 `*_previous_data_keys` 旧密钥数组（旧密钥材料不得与当前或其他旧密钥重复，处置证明签名密钥与数据密钥也不得共用标识或材料；`retired_at` 为 RFC 3339 且不得在未来；`retain_until` 固定为 `retired_at + 12 个月`）。
4. 读取并完整校验 runtime 文件：Admin/Worker 应用 `[operations.*]` 中 `managed = true` 的分组覆盖；Worker 再投影邮件世界、过滤与论坛标色（通知模板不在配置里，保存在数据库）。Public 只保留 `bot_players` 名单与装备规则；Worker 投影完成后也不保留完整 Admin runtime 文档。
5. 解析 listener（Admin runtime 的 listener、安全、会话、metrics、tracing 优先于角色文件），按角色校验全部区块与跨字段约束（预算关系、超时与租约、启用条件等）。

角色、公共与普通敏感文件统一限 4 MiB，在同一文件描述符上检查普通文件类型（FIFO 不会阻塞）。runtime 文件也限 4 MiB，额外要求父目录非符号链接且禁止 group/other 写入、文件精确 `0640`；维护凭据限 64 KiB，要求规范化绝对路径、单硬链接、当前账号所有且仅 owner 可读。

## 主要约束

- **就绪策略与 `[web]`**：三角色从 common 加载 `readiness`（默认均为 shadow，缓存开启），非法模式拒绝，不受 Admin runtime 覆盖，修改须重启；字段、枚举语义与回退见[ops/config/README.md#就绪策略](../../ops/config/README.md#就绪策略)。`[web].mount_root` 只接受不含 `..` 的规范绝对路径；开启寄售时由 `process_consignment_activation` 以 `O_NOFOLLOW | O_NONBLOCK` 读取 `RECEIPT.v1` 并核对双端独立 Solid 入口与本进程 `/proc/self/exe` 摘要（仅本地调试预览构建豁免）。
- **数据库**：`[database]` 五字段要求显式主机、非零端口、账号、口令与库名，账号口令按原文填写，由 loader 负责 URL 编码；兼容的 `database_url` 必须显式指定主机（或 socket）与库名，省略端口时固定为 5432，不继承 `PGPORT` 等环境变量；路径库名与 `dbname`、授权段端口与 `port` 查询参数同时出现且取值不同时拒绝，登录名按驱动口径取 `user` 查询参数优先于 userinfo。
- **备份**：`common.toml [backup]` 与 `[backup.offsite]` 三角色仅解析保留，由 CLI `config check` 与 `scheduled` 显式校验；R2 凭据用 `SecretString` 保存且成对、非空、无控制字符，endpoint 原文须以 `https://` 开头，错误只有字段名与固定原因。字段、范围与启用依赖见[ops/config/README.md#定时备份策略](../../ops/config/README.md#定时备份策略)。
- **tracing**：启用时须有 endpoint 与非零采样率；进程环境中存在 `OTEL_EXPORTER_OTLP_HEADERS` 或 `OTEL_EXPORTER_OTLP_TRACES_HEADERS` 时拒绝启动，导出头只能来自敏感文件。
- **Worker**：启用 MoogleMail 时必须有凭据来源（数据库凭据所需的 `credential_data_key`、`.keyenv` 或 `mooglemail_cookie`）以及 `user_login_data_key`；启用论坛时必须有 `ehentai_cookie` 或 `credential_data_key`；两者还需要 `equipment_data_key`，但 loader 不检查这一项，缺失时由 Worker 启动失败；启用告警邮件（`notify_enabled`，旧 `enabled` 别名同时置位）时须配置收件人、告警 world 必须在已启用的 MoogleMail 世界内，且 Worker 运行时要求 MoogleMail 投递可用；告警邮件与 Webhook 都要求扫描（`scan_enabled`）开启。
- **HTTP**：origin allowlist 启用时不能为空（TCP 模式可从 listener 推导，端口 0 无法推导必须显式配置）；`trusted_unix_proxy` 只能用于 Unix listener；Unix listener 的路径须规范、不以 `/` 结尾，socket 路径另限 100 字节；Public/Admin 启用 metrics 时 listener 必须是 loopback TCP 或 Unix socket（`/metrics` 与业务共用 listener，不能直接暴露到公网）。
- **`log_filter`**：用与 tracing 初始化相同的语法（`auction_application::log_filter`：逗号分隔的 `级别` 或 `target=级别`）预先校验，首次设置表单同样适用。
- **cron 时区**：省略前缀时使用进程本地时区。首尾空白先统一去除；日历表达式先展开字段，再按墙上时间匹配（`*`、`?` 与 `*/步长` 都算通配；日与星期都受限时取并集）：时、分各只有一个取值的固定时刻，在夏令时跳过该时刻时选择缺失区间后的首个真实时刻（缺口超过两小时的当天不触发），回拨时只取较早的一次；其他表达式跳过不存在的时刻、保留回拨中的两次匹配。搜索范围为 8 年，日历上不存在的日期（如 2 月 31 日）视为永不触发并被配置校验拒绝。`@every` 使用 UTC 时长，与夏令时无关。语法兼容不表示与其他 cron 实现的夏令时策略相同。

## 运行时行为覆盖

TOML 仍由本 crate 解析为启动基线；数据库运行时开关是明确的行为覆盖例外，不进入 `AdminRuntimeDocument`，也不引入环境变量覆盖。审计模式和 HTTP 就绪缓存由运行进程共享快照覆盖；迁移兼容模式仍需重启。Worker runtime 热字段另由 `crates/auction-config/src/runtime/hot.rs` 配合 Worker 每 30 秒热读取一次并原子替换（与启动期仅重启字段冲突的组保留旧值并告警，须重启生效）。优先级与失败语义见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)。

## 数据库连接配置

角色文件解析 `[database_pool]`，公共文件解析 `[database_profiles]`、维护档与预算；跨角色预算由 CLI 联合检查，单角色 loader 不猜测其他实例。字段、默认值与上线条件由[ops/config/README.md#数据库连接分档](../../ops/config/README.md#数据库连接分档)拥有。

## 首次设置与排空

首次设置直接以 `ops/config/examples/` 中的示例为模板（编译期 `include_str!`），因此示例文件同时是生成器的输入：修改示例时须保证首次设置生成的配置仍能通过三角色 loader 校验。示例中每个赋值字段前必须紧邻含“可选/必填”的中文注释（`ci/checks/check.sh config` 检查）。首次设置发布目录前要求其直接父目录已存在、为非符号链接目录、归当前账号或 root 所有且禁止 group/other 写入；私有临时目录中的口令与 Admin 凭据不能依赖可被其他账号替换的同级名称，目标已存在仍一律拒绝覆盖。

角色 TOML 的 `[shutdown]` 在启动时解析和校验，不受 common 或 runtime 覆盖。普通预算默认 10 秒；Worker 关键段默认 60 秒，Public/Admin 只接受 0。字段、范围、unit 配套及需重启的完整回退见[ops/config/README.md#排空与停止预算](../../ops/config/README.md#排空与停止预算)。

## 源码结构

| 路径 | 内容 |
| --- | --- |
| `crates/auction-config/src/settings/app/` | `AppConfig` 模型、加载、最终构建、冷配置摘要与 getter |
| `crates/auction-config/src/settings/web.rs` | `WebConfig` 与 `WEB_STACK_RECEIPT_FILE`（`[web].mount_root` 与 `RECEIPT.v1` 路径校验） |
| `crates/auction-config/src/settings/consignment/` | 寄售公共配置的默认值、范围校验、制品能力判定（`activation.rs` 的 `process_consignment_activation`）与页面栈回执校验（`web_stack.rs` 的 `WebStackBinary`/`WebStackFacts`/`validate_web_stack`） |
| `crates/auction-config/src/settings/backup/` | CLI 专用本地默认值、异机副本启用依赖、公钥/目的地/凭据与打卡 URL 校验 |
| `crates/auction-config/src/settings/database/` | `[database]`/`[database_pool]`/`[database_profiles]` 模型与校验、连接参数规范化 |
| `crates/auction-config/src/settings/shutdown.rs` | 角色 `[shutdown]` 普通预算与关键段预算的范围/unit 校验 |
| `crates/auction-config/src/settings/auction/` | 拍卖策略/排期/早鸟、HTTP listener、可观测性、角色默认值 |
| `crates/auction-config/src/settings/worker/` | Worker 主循环、投递、履约、恢复、control、论坛、MoogleMail、运维告警 |
| `crates/auction-config/src/settings/worker_validation/` · `crates/auction-config/src/settings/validation/` | 各区块的范围与跨字段校验 |
| `crates/auction-config/src/settings/secrets/` | 敏感模型、数据库连接字段、维护凭据、`.keyenv`、runtime 投影 |
| `crates/auction-config/src/settings/operations.rs` | runtime `[operations.*]` 接管覆盖 |
| `crates/auction-config/src/reader/` | 角色、公共与敏感 TOML 的有界读取 |
| `crates/auction-config/src/runtime/` | runtime 文件存储与校验（含 `crates/auction-config/src/runtime/hot.rs` 的 `RuntimeFileStamp`/`load_worker_hot_config`/`worker_hot_config`） |
| `crates/auction-config/src/scheduling/` | 标准 cron |
| `crates/auction-config/src/setup/` | 首次部署配置生成与合并部署运行目录 |
