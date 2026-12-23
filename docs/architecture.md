# 架构

[docs/README.md](README.md) · [docs/business-rules.md](business-rules.md) · [docs/development.md](development.md) · [ops/README.md](../ops/README.md)

HV Auction 是 HentaiVerse 装备拍卖服务：玩家通过网站与论坛出价，通过游戏内 MoogleMail 寄售装备、付款与收货。系统由一个 Rust 工作区构成（语言版次 edition 2024，是版次编号而不是年份），后端为三个可独立部署的进程（Public、Admin、Worker）加一个运维 CLI，前端为 `web/` 下 Public 与 Admin 两个 TypeScript + SolidJS 单页应用。唯一的业务数据库是 PostgreSQL 18。原始邮件诊断证据另以加密文件保存，运行配置与备份回执也位于文件系统。

## 进程模型

```text
                 浏览器（玩家）                     浏览器（运营）
                      │ HTTPS                           │ HTTPS
                反向代理（Caddy 等）              反向代理 / SSH 隧道
                      │                                 │
        ┌─────────────▼─────────────┐     ┌─────────────▼─────────────┐
        │ auction-public-api        │     │ auction-admin-api         │
        │ 公开 API + WebSocket       │     │ 管理 API + 首次设置        │
        │ realtime relay            │     │ runtime 配置写者           │
        └─────────────┬─────────────┘     └──────┬──────────────┬─────┘
                      │                          │ Unix socket  │
                      │                          │（Worker control）
                      │                    ┌─────▼──────────────▼─────┐
                      │                    │ auction-worker           │
                      │                    │ 生命周期/结算/履约/投递/  │──► MoogleMail（HentaiVerse）
                      │                    │ 邮件/论坛/恢复/告警        │──► E-Hentai 论坛
                      │                    └─────────────┬────────────┘
                      └───────────────┬──────────────────┘
                               PostgreSQL 18（唯一事实来源）
```

| 进程 | 职责 |
| --- | --- |
| [apps/auction-public-api/README.md](../apps/auction-public-api/README.md) | 玩家读接口、竞价/代理/标记命令、登录会话、WebSocket 推送；内嵌 Public 页面 |
| [apps/auction-admin-api/README.md](../apps/auction-admin-api/README.md) | 管理接口与 Admin 页面；runtime 配置文件的唯一写者；分体部署的首次设置 |
| [apps/auction-worker/README.md](../apps/auction-worker/README.md) | 所有后台循环与外部集成；本机 control socket |
| [apps/auction-server/README.md](../apps/auction-server/README.md) | 可选：单一可执行文件，以子进程监管上述三者 |
| [apps/auction-cli/README.md](../apps/auction-cli/README.md) | 运维：配置检查、分体部署编排、迁移、备份恢复、业务运维 |

进程之间不直接调用业务接口：它们通过数据库共享事实。唯一的进程间通道是 Worker control（Unix socket，peer 凭据授权），承载就绪探测、状态读取，以及交给 Worker 代为执行的邮件轮询触发、外部只读读取（装备页、Sent、恢复核对）与 Admin 邮件 Cookie 在线校验；路径与方法见[docs/contracts/routes.md#worker-controlunix-socket](contracts/routes.md#worker-controlunix-socket)。

## 分层

```text
apps/*（装配根）
   │  读取配置、连接数据库、选择适配器、启动运行时
   ▼
适配器：auction-http · auction-storage · auction-integrations · auction-jobs · auction-setup
   │  实现端口
   ▼
auction-application（端口 + 用例）
   ▼
auction-domain（纯领域规则）
```

| crate | 层 | 说明 |
| --- | --- | --- |
| [crates/auction-domain/README.md](../crates/auction-domain/README.md) | 领域 | 拍卖状态机、竞价/代理规划、结算计算、义务与资金规则、装备词典；无 I/O |
| [crates/auction-application/README.md](../crates/auction-application/README.md) | 应用 | 端口（trait）、命令、安全投影与用例编排；不依赖具体数据库或网络实现 |
| [crates/auction-storage/README.md](../crates/auction-storage/README.md) | 适配器 | PostgreSQL 实现、迁移执行、运维数据库能力 |
| [crates/auction-integrations/README.md](../crates/auction-integrations/README.md) | 适配器 | MoogleMail 与 E-Hentai 客户端、论坛渲染/解析、装备来源、加密信封、Worker control 客户端 |
| [crates/auction-http/README.md](../crates/auction-http/README.md) | 适配器 | 两个 HTTP 表面、安全边界、会话、WebSocket Hub、内嵌资源 |
| [crates/auction-jobs/README.md](../crates/auction-jobs/README.md) | 适配器 | Worker 调度运行时与 control 服务端 |
| [crates/auction-setup/README.md](../crates/auction-setup/README.md) | 适配器 | 首次部署设置服务 |
| [crates/auction-config/README.md](../crates/auction-config/README.md) | 基础设施 | TOML 配置加载、合并与校验，runtime 文件存储 |
| [crates/auction-observability/README.md](../crates/auction-observability/README.md) | 基础设施 | 日志、指标、tracing、心跳 |
| [crates/auction-process/README.md](../crates/auction-process/README.md) | 基础设施 | 信号订阅、有界排空、任务守卫、本机 readiness 探针 |
| [crates/auction-contracts/README.md](../crates/auction-contracts/README.md) | 契约 | 后端各层共用的 HTTP/WebSocket DTO（`web/contracts` 为其浏览器镜像） |
| [crates/auction-time/README.md](../crates/auction-time/README.md) | 基础类型 | 各层共用的 UTC 时刻、时长、文本格式与本地墙上时间换算 |
| [web/README.md](../web/README.md) | 前端 | Public 与 Admin 页面（TypeScript 7 + SolidJS 2.0，纯客户端渲染） |
| [crates/auction-test-support/README.md](../crates/auction-test-support/README.md) | 测试 | 只进 `dev-dependencies` 的 MoogleMail 与论坛回环替身，回放脱敏的真实页面 |

### 寄售市场

`auction-domain::consignment` 定义挂单状态、定价、资格、收件与代管规则。`auction-application::consignment` 拥有命令、读模型、解析、整封收件、处置与补扫用例。PostgreSQL 适配器由 `auction-storage` 的 `consignment`（挂单、解析工作与许可）与 `consignment/deposit`（预约、整封接受、实物占用、代管 position、处置与交接）拥有，`mail/originals` 拥有原信 K、观察与派生事实、隔离与重检、终局槽、起写与证明；既有拍卖 lot 的提交事实用于碰撞与实物准入判断。`auction-integrations` 提供固定装备来源、开封器、寄售原信读取与 Take/Return 回执解析。Public 与 Admin 经 HTTP 适配器访问各自的读写端口。见[数据库契约](contracts/database.md#寄售市场)和[HTTP 路由契约](contracts/routes.md#寄售市场)。

Public、Admin 与 Worker 三个装配根都装配 `DepositRepository` 与 `DepositCommandService`：用 Credential 域密钥环构造预约码加解密，按 `[consignment]` 的费率、预约有效期（`reservation_ttl_hours`）与每人开放额度构造 `DepositSettings`。配置了数据库且寄售激活时，Public 与 Admin 缺少当前 Credential 数据密钥即拒绝启动；未配置数据库的骨架模式不要求，v2 能力返回不可用。Worker 仅在同时具备 MoogleMail 读取器与 Credential 数据密钥时装配收件与处置服务；有需要邮件能力的寄售存量而缺任一项即启动失败。未激活时保留空端口。Public 提供 v2 状态、本人寄件指引、预约签发与代管件撤回；Admin 提供隔离详情、重检、解除隔离、运营止售与解除；Worker 提供收件、处置、重检与就绪心跳。见[寄售服务配置](../ops/config/README.md#寄售服务)。

结算义务的来源是拍卖或寄售合同，二者恰一（数据库约束保证）；合同种类由 `auction-domain` 的 `ConsignmentContractKind`（`Sale` / `Withdrawal`）表达。寄售合同与义务图的构造和校验归 `auction-domain::consignment::contract`，图写入归 `auction-storage` 的 `consignment/contracts`，寄售专用领取归同 crate 的 `consignment/dispatch`；通用拍卖领取、案件识别与对账只认拍卖来源，寄售来源失败关闭或被排除。列与约束见[数据库契约](contracts/database.md#寄售市场)。

Worker 在启动时先同步停用代次。任务调度分为受暂停和持久许可约束的解析循环、在本地重新取证并清退的维护循环，以及两条寄售循环：处置维护（Take/Return）与隔离重检。寄售关闭但仍有存量时两条循环照常启动；是否启动、`has_consignment_work` 的检查范围与收件就绪心跳的节拍和续期见[Worker 装配](../apps/auction-worker/README.md#寄售市场)。

寄售新增的端口：`ConsignmentFundingStore`（寄售资金写端）与 `SanctionWorkStore`（处罚账号工作）由 `DatabaseStore` 实现，`RightsStore` 与 `RightNoticeWorkStore`（受限权利与权利通知 outbox）分别由 `auction-storage` 的 `PgRightsStore`、`PgRightNoticeStore` 实现。Worker 另有两条寄售循环：处罚执行只依赖数据库，寄售关闭但仍有待执行处罚时也运行；权利通知只在 MoogleMail 与凭据域密钥环都已装配时接入，受外部访问暂停约束。权利通知是零资产纯文本邮件，不进 `deliveries`，经 `auction-integrations` 的 `MoogleMailDeliveryTransport::send_plain_notice` 发出：与 delivery Send 共用凭据独占会话、compose 预检与发后 Sent 差异证明，入口本身不重试，写入已开始而结果无法证明时返回 `Unknown`，调用方记未知、不重发。两条循环的启用条件与失败表现见[Worker 装配](../apps/auction-worker/README.md#寄售市场)。

Worker 另接入五条寄售循环。恢复循环（退回处置、自动重列与付款提醒）只写数据库，经 `RecoveryRuntime` 在任何邮件依赖检查之前接入；派发、补寄、退件 Take 三个 executor 与订单复核消费端在 MoogleMail 与凭据域密钥环检查之后接入，共用 Worker 已装配的同一个 `MoogleMailDeliveryTransport` 与 gateway（凭据独占锁与发送器状态只有一份），外部访问暂停时不领取。`auction-jobs` 只定义窄接口：`DispatchWorkSource` / `DispatchTransport`、`RedispatchWorkSource`、`ReturnTakeWorkSource` / `ReturnTakeTransport` 与 `DispatchSentReader`；Worker 装配根把它们适配到应用层端口 `DispatchWorkStore`（`auction-storage` 的 `DispatchWorkRepository` 实现）、`OrderRecheckWorkStore` 与退件 Take 的领取 / 重读口。起写许可只由应用层用例铸造，以值移入传输。`auction-integrations` 的寄售发信入口是 `MoogleMailDeliveryTransport::prepare_consignment_dispatch`（只读准备：内容校验、独占会话、compose 预检与写前 Sent 基线；会话没有持久凭据绑定时不可起写）与 `execute_consignment_dispatch`（凭一次性许可写一次并读发后 Sent 证明，结论有三种：“已证明”；“零写已证明”，即本次许可没有任何写信页请求越过发出边界，或失败在写信页暂存之前的装备准备阶段，原件腿据此作废这次起写；以及“未知”。作废与重派见[Worker 装配](../apps/auction-worker/README.md#寄售市场)）；订单复核用只读入口 `recheck_consignment_dispatch` 按原 attempt 冻结的 Send 身份查 Sent，绝不写入。派发正文只有一份渲染实现：`render_first_dispatch`、`render_withdrawal_dispatch` 与发信前复核用的 `render_frozen_dispatch`，Public 购买、三个装配根的撤回与 Worker 补寄都调用它；存储事务取冻结内容经应用层端口 `FirstDispatchContentSource` / `DownstreamDispatchContentSource`，三个装配根注入的都是 `auction-integrations` 的同一实现 `FrozenFirstDispatchContent`。收款与确领推进循环（`CollectionRuntime`）经只读端口 `CollectionObserver`（Worker 适配到 `auction-integrations` 的 `observe_consignment_collection`，只读 Sent 详情）与持久待办 `CollectionSource`（`auction-storage` 的 `CollectedRoundRepository`）运行，推进只经 `record_evidence`、`certify_cod` 与 `prove_handoff` 写口，验证器签收前零读取。各循环何时运行见[Worker 装配](../apps/auction-worker/README.md#寄售市场)。

### 共享 helper 归属

跨装配根重复的机制按下表收敛到 owner，调用方只做配置解析、绑定与生命周期，不在 `apps/*` 复制实现或在其上叠加业务规则：

| helper | owner | 调用方与边界 |
| --- | --- | --- |
| `HttpListener`（TCP/Unix）、`serve_http`、`UnixHttpListener` | `auction-http` | Public/Admin 的 `bootstrap/listener` 只解析监听配置并绑定；连接服务、Unix socket 实例锁与 `serve` 描述共用同一实现。Worker 的 `bootstrap/control` 同样用 `UnixHttpListener` 绑定 control socket，`auction-jobs` 只在其上叠加 peer allowlist 与控制路由 |
| `public_router_with_pages` / `admin_router_with_pages`（`SurfacePages`） | `auction-http` | 两个 HTTP 表面的路由装配入口；Public 与 Admin 装配根各自传入构造好的 `SurfacePages`（纯内嵌或带静态挂载），安全头脚本策略与构建号报告均取自 `pages` |
| `start_heartbeat_publishing` | `auction-jobs`（周期唤醒） | 三个装配根传入 `HeartbeatPublisher` 与只进日志文本的角色名，句柄挂在自己的 `TaskGuard` 下；心跳内容与发布语义归 `auction-observability` |
| `spawn_metrics_listener` | `auction-http` | 三个装配根把附加指标出口挂在自己的 `TaskGuard` 下；只持有同一个 `ProcessMetrics` 与 `RuntimeSwitches`，不引入业务 state、control 或资源路由，绑定/服务失败只降级采集 |
| `TerminationShield` | `auction-process` | `auction-cli` 的 `deploy`/`rollback` 与 `service restart` 在停机前启用、持有到回执写出之后，窗口内的 SIGHUP/SIGINT/SIGTERM 只提示不终止；`auction-cli` 不另写信号订阅 |
| `probe_ready`、`ReadinessTarget` | `auction-process` | `auction-cli` 的服务编排与 `auction-server` 的子进程监管各自从配置推导端点与路径，状态行判定只有一份；探针不读配置，也不以 PID 存活代替就绪 |
| `start_mail_template_refresh`、`LiveMailTemplates` | `auction-jobs`（周期唤醒）、`auction-application`（快照与叠加规则） | 三个装配根各启动一个刷新任务并挂在自己的 `TaskGuard` 下，句柄取自 `DatabaseStore::live_mail_templates`；创建被超提醒的事务与 Worker 的发送路径只读取这份快照，不各自读配置或数据库 |
| `MailNotificationTemplate::binding` | `auction-application` | 出站通知模板约束（来源、结果码闭集、登录 key 引用、冻结正文、固定世界）的唯一表：普通投递的寄出经下一行的 `MailDeliveryShape` 查这张表，`auction-storage` 与 `auction-integrations` 不各自维护模板或结果码清单 |
| `MailDeliveryShape` | `auction-application` | 普通（非结算）投递载荷的统一判定：来源 × 操作组合闭集、规范 UUID、附件装备 ID、`external_mail_id` 与 `origin_id` 来源身份，寄出再按上一行的模板表核对。`auction-storage` 的入队校验（`mail/delivery/validation`）与内部履约的资产冲突排除（`conflicts/payload`、`conflicts/intake`）、`auction-integrations` 的 MoogleMail 发送前解码（`transport/payload/mail`）三处只调用它，不各自维护载荷形状规则；口径见[docs/guide/mail-flows.md#普通投递载荷口径](guide/mail-flows.md#普通投递载荷口径) |
| `auction_application::mail::zeroize_bytes` | `auction-application` | 敏感字节缓冲清零（volatile 写法），供 `auction-application`、`auction-integrations` 与 `apps/auction-worker` 共用，避免普通 `fill(0)` 被编译器优化 |
| `World` | `auction-domain`（`src/world/`） | 世界闭集与世界代码的唯一定义：端口校验、指标标签与寄售查询筛选都用它判定或解析，各层不另建同构枚举，也不手写 `"main" \| "isekai"`。保留的边界类型：`auction-integrations` 的 `MoogleMailWorld`（协议路径）、含 `shared` 的 `ForumWorld` 与凭据世界、`auction-contracts` 的 `ListingWorld`（浏览器 DTO） |
| `closed_enum!`、`redacted_debug!` | `auction-domain`（`src/macros/`） | 闭集枚举（变体与稳定名只写一遍，生成名称访问器（默认 `as_str`，可指定 `label`、`code`），可选 `ALL` 与反向解析）与脱敏 `Debug`（只列允许出现在日志里的字段）的声明宏，跨 crate 共用，不手写同构实现 |
| `RowField`、`SqlContext` | `auction-storage`（`database/sql_context.rs`，storage 内部） | `PgRow` 列读取与 `sqlx` 错误映射（`row.field(列, 上下文)`、`.sql_context(上下文)`）统一经 `storage_error_from`，驱动原文不进入应用错误；状态等闭集文本列用 `row.named(列, 枚举::from_name, 上下文)`（`sqlx::Error` 上下文里用 `row.try_named`）解析，闭集外的值失败关闭；不是跨 crate 公共 API |
| `fenced_transaction` | `auction-storage`（storage 内部） | 带 claim fence 的 owner 事务壳：Serializable 整事务重试、证据事务预算与事务内错误分类；固定错误文案与指标归属由调用方给出 |
| `commands::journal`、`consignment::trail`、`audit_record`、`runner::run_policy_attempts`、`TrackedPool::begin_serializable` | `auction-storage`（storage 内部） | 命令账本 `consignment_commands` 的读写与回执形状、挂单版本事件的追加、审计行的追加、事务端口 runner 的有界尝试循环与 Serializable 事务开启；操作者、目标、取值与锁序仍由各功能 owner 决定。口径见[crates/auction-storage/README.md#实现约定](../crates/auction-storage/README.md#实现约定) |
| `consignment::eligibility::claims`、`commands::split_rejection` | `auction-storage`（storage 内部） | 实物强占用与单条预约退休的写步骤、v2 账本拒绝回执解码；锁序与不变量代码由各功能 owner 决定。口径见[crates/auction-storage/README.md#实现约定](../crates/auction-storage/README.md#实现约定) |
| `publicly_listed!` | `auction-storage`（`consignment::reads::catalog`，storage 内部） | v2 目录与留言公开判定共用的挂单状态与有效态 SQL 谓词；当前快照确属本挂单由调用方另行保证 |
| `worker/loop_control.rs`（`run_wake_loop`、`round_outcome`） | `auction-jobs` | 寄售与隔离维护 Worker 共用的内存唤醒、有界退避与排空循环原语；到期时间、租约与围栏仍由数据库持久化决定 |
| `process_build_id`、`is_valid_build_id` | `auction-observability` | 构建号算法的唯一实现：`auction-http` 的 `build_identity` 只转发它；Public、Admin、Worker、`auction-server` 与 CLI 的装配根把本进程构建号传给寄售启用校验 `process_consignment_activation`，`auction-config` 不保存算法 |
| `shutdown_tracing` | `auction-observability` | 三个装配根须先完成业务排空再调用；第二个终止信号直接结束进程，避免可选 exporter 拖延 systemd 停止 |
| `support/files`、`support/digest`、`support/process` | `auction-cli`（应用内私有） | 备份、部署与数据库命令共用的私有文件/锁文件/一次性证据边界、以目录描述符固定的 `PrivateDirectory`（定时备份状态与部署回执共用的无覆盖发布与按身份删除）与文件系统容量读取，SHA-256 摘要与十六进制判定，以及有界 stderr 的子进程捕获与临时文件清理；不是跨 crate 公共 API |
| `Timestamp`、`Duration`、`LocalTime`、`parse_clock`/`parse_date`/`parse_minute_datetime` | `auction-time` | 时刻与时长的文本格式（序列化、RFC 3339 各变体、`Display`）逐字节固定，摘要与已入库 JSON 都依赖它；排期与 cron 解析墙上时间只经 `LocalTime::resolve`，配置、回执与外部页面的日期钟点文本只经这组解析函数，各 crate 不自带第二套格式化或解析 |
| `@auction/web-shared/{text,net/transport,reactive/selector}`、`formatLocalizedTimeForLanguage` | `web/shared` | Solid 两端共用的文本原语（`utf8ByteLength` 与 `compareText`）、同源传输边界、按需键选择器（`createKeySelector`）与本地化时间格式化；业务键名与业务校验仍归各 surface |

每项细节由对应模块 README 拥有：见[crates/auction-http/README.md](../crates/auction-http/README.md)、[crates/auction-application/README.md](../crates/auction-application/README.md)、[crates/auction-jobs/README.md](../crates/auction-jobs/README.md)、[crates/auction-observability/README.md](../crates/auction-observability/README.md)、[crates/auction-process/README.md](../crates/auction-process/README.md)、[apps/auction-cli/README.md](../apps/auction-cli/README.md)、[crates/auction-time/README.md](../crates/auction-time/README.md)与[web/README.md](../web/README.md)。

依赖规则：

- 内部依赖向内：适配器依赖 application/domain，application 的内部依赖只有 domain；domain 不依赖其他内部 crate。各层仍可使用符合职责的第三方基础库。
- `auction-time` 是例外的基础类型 crate：不含业务规则、不依赖任何内部 crate，上述各层都可以直接依赖它。
- Public 二进制不包含 Admin 前端，Admin 不包含 Public 前端，Worker 不包含任何前端；`auction-server` 不依赖 `auction-cli`。发布脚本用 `cargo tree` 检查这些边界。
- 能力缺失（未配置数据库、密钥或外部凭据）时端口为空，接口明确返回“能力不可用”，不伪造成功或空数据。

## 一致性模型

### 命令与幂等

需要命令账本的业务写入使用稳定 `command_id`：同一 ID 同一请求重放原结果，不同请求返回冲突。竞价与关键生命周期在一个 **Serializable 事务**内完成查重、锁定快照、领域规划以及事实、结果、审计和事件写入，序列化冲突与死锁有界重试。会话登录/退出、配置校验等接口不套用统一的 `command_id` 协议；其他存储写入按各自端口选择事务与锁，不能把 Serializable 概括为全库默认。未知结果的业务命令只允许原样重试。

### 追加式事实

接受的出价、代理转换、结算结果、补偿流水与冲正、审计与发送尝试证明等采用追加式事实；具体受触发器保护的表见[docs/contracts/database.md](contracts/database.md)。当前状态（lot 当前价、领先者等）由同一事务维护；撤销时间、租约与状态投影按各自契约更新，不属于整表不可修改的保证。

### Worker 的工作项

需要跨进程续办的调度、投递等工作持久化在数据库中，通过租约及 fencing 版本防止过期任务写回；内存计时器只负责唤醒。进程崩溃后的可重领条件由各类工作状态决定，不能把“租约到期”视为外部动作未发生。涉及外部写入（发邮件、发帖、发私信）的步骤先持久化请求身份与发送状态，再调用远端；结果未知时进入核对流程，未取得对应动作证明不得重发。

### 运行时独占

- 每个外部 Cookie（邮件、论坛）同一时刻只能被一个进程使用：Worker 以 PostgreSQL session advisory lock 取得运行时所有权，连接断开即失去，失去后进程排空并退出重启。远端请求前的所有权复核在独立任务中执行、上限 1 秒：复核自身超时或失败才撤销所有权，调用方的外层预算到期只停止等待，不撤销。
- 每个 Public 实例以自己的 `consumer_key` 独占 realtime 消费游标。

### 时间

领域规划不读取系统时钟，时间作为参数传入；竞价用例在锁定后从事务端口读取数据库时间。排期按冻结的 IANA 时区与本地钟点换算，不从当前配置反推历史。

同一条 SQL 的多个墙钟调用共用一次读数，避免求值顺序使时间列偶发违反先后约束。写法见[存储实现约定](../crates/auction-storage/README.md#实现约定)。

## 关键数据流

### 出价

```text
浏览器 POST /api/v1/lots/{id}/bids {command_id, amount}
  → auction-http：会话、origin、限流、严格 JSON
  → CompetitionService：Serializable 事务
       锁定 lot → AuctionRules + LotBidState → CompetitionPlan（出价 + 代理反超 + 软截止）
       → 写 bids / 代理转换 / lot 投影 / 审计 / lot.bid_accepted 事件
  → 响应：领先状态与当前价
Public relay 轮询事件 → WebSocket 推送 → 各浏览器重读受影响的资源
```

Public relay 的消费只在持有 `realtime.consumer_key` advisory lock 的专用会话上进行。该会话断开（数据库重启、主备切换、会话被终止）后，relay 在新的专用会话上重新取锁自愈，不需要重启进程：锁被别的实例占用或重取失败时按有上限退避重试（会话仍可用的普通失败不叠加退避），期间失败关闭；readiness 在重取后一次成功批次前保持未就绪。这与 Worker 凭据所有权“失去后退出”不同，因为 relay 的游标与失败记录都在库中，重取后从持久游标续读（至少一次投递，见[docs/contracts/realtime.md](contracts/realtime.md)）。

### 投稿到结算

```text
玩家 MoogleMail（主题 auction）→ Worker 邮件轮询 → 读取装备 → 校验/过滤
  → 加入接收投稿的场次 + 加密装备 key → outbox：收取附件
排期：Draft → Preview → Live → Final（Worker 或 Admin）
所有 lot 截止 → Worker 结算：金额 + 义务
履约：义务 → outbox 邮件（COD / 交付 / 货款）→ Sent 证据 → 满足 → 解除后续义务
恢复：付款超时提醒、退件重寄、上限后退回卖家并拉黑
```

### 寄售来信

```text
MoogleMail 收件轮询 → 候选先跑既有拍卖路由（投稿/账号/结算退件）
  → 旧路由全部无法归属后才交给寄售收件
  → 寄售自己的 deposit 事务：写观察/派生事实、首次决定、预约消费、逐件 item、
    实物占用与 position，推进游标并释放租约
```

寄售候选不占用旧入站批次事务。批次在候选之前还有旧信时先按原路径提交旧批次，候选留到下一轮；候选失败时游标停在候选之前。既有拍卖的直达处理不以原信 K 映射成功为前提，行为不变。见[docs/guide/mail-flows.md#寄售寄件来信](guide/mail-flows.md#寄售寄件来信)。

候选分流还要通过收件就绪门控：寄售已激活、该世界的 `consignment_mail_readiness.detail_ready=true`、`valid_until` 未过，且引用的 `mail_evidence_sessions` 仍存在。门控读取失败按关闭处理，候选不交给寄售，旧路径照常运行。

## 配置模型

每个角色一个 TOML 角色文件，引用共用的 `common.toml`（日志、指标、拍卖策略）、敏感文件 `secrets.toml`（数据库、Cookie、密钥，仅 owner 可读）与可选的 runtime 文件 `runtime/admin.toml`。运行期间由 Admin 编辑 runtime；Public、Admin、Worker 分别加载自己负责的投影。启动前校验配置，后续运行时更新另有校验与幂等门禁。详见[ops/config/README.md](../ops/config/README.md)。

## 安全边界

- Public 与 Admin 分别监听，建议只在 loopback 或 Unix socket 上监听并由反向代理终止 TLS；Admin 不应暴露到公网。
- Public/Admin 会话 Cookie 为 HttpOnly；Admin CSRF Cookie 可由脚本读取，前端通过会话 DTO 取得 CSRF token。受保护的 Admin 写请求要求 CSRF token；状态变更请求按路由校验 Origin allowlist；登录、写请求与实时连接按客户端地址限流。
- 敏感数据静态加密：外部 Cookie、装备 key、用户登录 key 各用独立的数据密钥（信封加密）保存，MoogleMail 诊断归档使用第四个独立密钥域；每个域是“当前写入密钥 + 保留解密的旧密钥”的密钥环，按信封 key ID 在本域解析，未知 ID 失败关闭。日志、指标与错误响应只包含安全分类与标识，不包含秘密或邮件正文。轮换流程见[ops/keys/README.md](../ops/keys/README.md)。
- 浏览器 CSP 的脚本来源限制为同源；当前 Solid 页面只允许同源脚本（`WebScriptPolicy::Solid`），回切到已发布旧页面（Dioxus）时才使用另放行 `unsafe-eval` 和 `wasm-unsafe-eval` 的 `WebScriptPolicy::Dioxus`。内联样式通过 `style-src 'unsafe-inline'` 放行，不加载第三方资源；表单只能提交到同源（`form-action 'self'`），页面仍不能嵌入或被嵌入。
- 上述两项 `eval` 放宽只针对回切时的旧 Dioxus 页面，且是安全复核后的有意接受，不是遗漏：Dioxus 0.7 的 CSR 启动必须能编译 WASM，运行时解释器要用 `new Function` 执行事件处理，去掉任一项旧页面都无法加载；Solid 不需要这两项。剩余风险由“只加载同源脚本、不引入内联脚本或第三方资源”收窄——`eval` 只能执行同源资源中已有的代码，利用它需要先取得同源脚本执行权，而那本身已是更严重的缺陷。内联样式无法执行脚本，风险限于视觉伪装，且页面只使用自身样式。旧页面从回切能力中退役时一并移除这两项。
- HSTS 只在浏览器确实经 HTTPS 访问时发送，代理后只采信可信上游的 `X-Forwarded-Proto`；当前值不含 `includeSubDomains` 与 `preload`，因为本站可能只是共享父域的子域，递归强制兄弟子域 HTTPS 超出本服务的控制范围。判定顺序与逐项响应头见[docs/contracts/routes.md#响应外壳](contracts/routes.md#响应外壳)与[crates/auction-http/README.md#请求边界](../crates/auction-http/README.md#请求边界)。

## 部署形态

| 形态 | 说明 |
| --- | --- |
| 分体部署 | 三个 systemd unit，由同机的 `auction-cli service`（或 `auction-stack.service`）按 Worker → Admin → Public 顺序编排；支持按角色独立重启 |
| 合并部署 | 一个 `auction-server` unit，以子进程运行三个角色；首次设置经网页明确确认后初始化专用空库 |

两种形态使用相同的配置目录布局与同一个 `auction-cli`。详见[ops/README.md](../ops/README.md)。
