# auction-public-api

[docs/README.md](../../docs/README.md) · [docs/contracts/routes.md](../../docs/contracts/routes.md) · [docs/contracts/realtime.md](../../docs/contracts/realtime.md) · [ops/config/README.md](../../ops/config/README.md)

公开站点的 HTTP 进程：提供玩家读接口、竞价/代理/标记命令、登录会话、WebSocket 实时推送，并在启用内嵌 feature 的构建中同源提供 Public 浏览器页面（`web-embed`）。本 crate 只做装配——读取配置、连接数据库、把存储适配器注入 `auction-http` 的 `PublicApiState`，业务规则在应用层与领域层。

## feature

| feature | 作用 |
| --- | --- |
| （都不启用） | 只提供 API；不读取产物目录，页面路由返回 503 |
| `web-embed` | 内嵌 Solid 版 `target/web/public/public` 的页面产物；未构建时页面路由返回 503 |
| `consignment-dev-preview` | 只用于本地调试构建跳过 `RECEIPT.v1` 页面栈回执开启寄售；发布构建即使误带也拒绝开启 |

本地生成产物：先运行 `mise run web-prepare` 安装依赖，再运行 `mise run web-build`；Public 产物写入 `target/web/public/public`，由 `web-embed` 内嵌。

## 启动

```bash
AUCTION_CONFIG_FILE=/etc/auction/public.toml auction-public-api
cargo run --locked -p auction-public-api --features web-embed   # 需先准备默认运行配置 ops/config/public.toml
mise run run-public                                             # 等价的 mise 入口，注入页面构建号
```

1. 按 `AUCTION_CONFIG_FILE` 或 `ops/config/public.toml` 加载并校验配置（见[crates/auction-config/README.md](../../crates/auction-config/README.md)）；后者是相对工作目录的默认运行配置位置，仓库模板在[ops/config/examples](../../ops/config/examples)，不会自动生成该文件。`apps/auction-server` 以显式路径调用 `run_from_path`。两条入口都在监听前经 `process_consignment_activation`（使用 `auction-observability` 的本进程构建号与程序摘要）校验寄售制品能力，开启寄售时还核对 `[web].mount_root` 下的页面栈回执 `RECEIPT.v1`（同时启用 `consignment-dev-preview` 与调试断言的本地构建除外）。
2. 初始化 JSON 日志、可选 OTLP tracing 与 Prometheus 注册表，订阅 SIGINT/SIGTERM。若配置了 `[web].mount_root`，通过 `SurfacePages` 一次性加载并核对 `<mount_root>/public` 静态挂载页面，任何不一致即拒绝启动、不退回内嵌页面；未配置时仅使用内嵌资源。
3. 经 `auction-http` 的 `HttpListener` 绑定 listener：TCP（默认 `127.0.0.1:8090`）或 Linux Unix socket（受信运行目录 + 实例锁 `.public-api-listener.lock`）；连接服务、请求头超时与排空由 `serve_http` 统一处理。
4. 有数据库时：连接池、心跳发布（10 秒一次，TTL 30 秒）、按 `realtime.consumer_key` 取得 realtime consumer 所有权（PostgreSQL session advisory lock，重复 key 的第二个实例启动失败），装配读端口、竞价命令、会话、标记与 realtime Hub；装备真实链接解析仅在配置 `equipment_data_key` 时装配，缺少该能力时涉及装备链接的非空目录/详情返回 503。没有数据库时数据库业务端口为空；健康、内嵌页面及配置注入的注册 Bot 名单仍可提供，readiness 为未就绪。
5. 有数据库时启动 realtime relay：每 `poll_interval_millis`（默认 250ms）扫描 `auction:` 前缀的事件流，转发给本进程的 WebSocket 连接并持久化消费游标。持锁会话断开后，relay 经 `RealtimeConsumerOwnership::recover` 先探测、会话确实不可用才在新的专用会话上重新取锁（与启动取锁同一步骤，锁被占用或重取失败时失败关闭，并按最长 30 秒的指数退避重试；一段连续失败里首次重取成功立即重试，再次重取成功才按退避等待；会话仍可用的普通失败不叠加退避，在下一个轮询间隔重试；批次失败、重取失败与重取成功的日志各自每 30 秒至多一条）；无需重启进程。

有数据库时，Public 装配完整寄售端口：v1 挂单（登记就绪与原命令回执读取、`RegisterListingService`、`ManageListingService`，登记使用本地 URL 校验和装备数据密钥环，后台解析由 Worker 执行）与 v2 寄售（`apps/auction-public-api/src/bootstrap/consignment_v2.rs` 与 `apps/auction-public-api/src/bootstrap/state.rs`：`DepositRepository`、`DepositCommandService`、`PurchaseCommandService`、`PurchaseRepository`、`ActiveBotFundingPreflight`、`FrozenFirstDispatchContent`、`ManualRelistService`、`OwnedCommandReadV2` 与 `RightsService` / `PgRightsStore` / `ConsignmentRightChallengeCrypto`）。`DepositSettings` 按 `[consignment]` 费率、`reservation_ttl_hours` 与每人开放额度构造；寄售激活时用 `Credential` 域密钥环加解密预约码与权利挑战码，缺少当前密钥即拒绝启动。停用后仍可读历史、重放原命令与续办旧权利。端口与状态见[docs/architecture.md#寄售市场](../../docs/architecture.md#寄售市场)与[docs/contracts/database.md#寄售市场](../../docs/contracts/database.md#寄售市场)。无数据库的状态接口仍报告配置的有效开关和费率，登记与 v2 读写不可用。免回执本地调试构建见[docs/development.md#本地寄售市场预览](../../docs/development.md#本地寄售市场预览)。

## 就绪与退出

- `/health/ready` 要求完整迁移历史匹配、审计模式门禁通过，且 realtime relay 在最近 `max(4 × poll_interval_millis, 5 秒)` 内扫描成功；持锁会话断开后重取成功并不立即恢复就绪，须等到下一次成功扫描。HTTP 判定缓存 1 秒并合并并发；就绪策略、影子模式与时限见[ops/config/README.md#就绪策略](../../ops/config/README.md#就绪策略)、[crates/auction-storage/README.md#审计失败与就绪](../../crates/auction-storage/README.md#审计失败与就绪)与[docs/contracts/routes.md#健康与指标publicadmin](../../docs/contracts/routes.md#健康与指标publicadmin)。心跳不复用缓存。
- 收到第一次终止信号后：停止接受新连接、关闭已升级的 WebSocket、发布 stopping 心跳，按 `[shutdown].drain_timeout_seconds`（默认 10 秒）排空；超时或第二次信号时强制中止并以非零状态退出。

## 多实例

可以运行多个 Public 实例（例如在负载均衡之后），但每个实例必须使用不同的 `realtime.consumer_key`；WebSocket Hub 是进程内的，每个实例独立消费事件流。登录与写请求的速率限制同样是进程内计数，附加指标出口地址也必须按实例区分。

## 部署

附加指标出口由 `common.toml [metrics] public_loopback_listen_address` 选择（示例 `127.0.0.1:19100`），业务 listener 为 Unix socket 时可供 Prometheus 直接抓取。行为见[docs/contracts/routes.md#三角色附加指标出口loopback-tcp](../../docs/contracts/routes.md#三角色附加指标出口loopback-tcp)，字段校验见[ops/config/README.md#commontoml](../../ops/config/README.md#commontoml)，采集与安装见[ops/README.md#指标](../../ops/README.md#指标)。

分体部署的 unit 示例见[ops/deploy/systemd/auction-public-api.service.example](../../ops/deploy/systemd/auction-public-api.service.example)，启动顺序与运维流程见[ops/README.md](../../ops/README.md)。本角色关键段预算只接受 0；示例 unit 保持 45 秒，配置与外层公式见[ops/config/README.md#排空与停止预算](../../ops/config/README.md#排空与停止预算)。

## 数据库运行时开关与模板刷新

启动装配注入 TOML 就绪基线与指标转发拒绝基线并启动开关刷新任务（`start_runtime_switch_refresh`），同时启动通知模板刷新任务（`start_mail_template_refresh`，供竞价事务取 `LiveMailTemplates` 快照冻结被超提醒正文），任务随进程生命周期收口。开关闭集与刷新语义见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)、[docs/contracts/database.md#出站通知模板](../../docs/contracts/database.md#出站通知模板)，核对与回退见[ops/README.md#运行时开关](../../ops/README.md#运行时开关)。

## 数据库连接档位

profiled 模式使用 `auction-public`；`[database_pool]` 默认物理上限 16，本角色长期预留 1（realtime consumer 所有权，会话断开后重取时先归还旧名额再申请新连接），另为 readiness 探针保留 1，扣除后至少剩 1 个普通工作连接，因此上限不得小于 3。服务超时的启用条件、修改方式与 legacy 回退见[ops/config/README.md#数据库连接分档](../../ops/config/README.md#数据库连接分档)。
