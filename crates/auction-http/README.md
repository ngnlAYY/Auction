# auction-http

[docs/README.md](../../docs/README.md) · [docs/contracts/routes.md](../../docs/contracts/routes.md) · [docs/contracts/realtime.md](../../docs/contracts/realtime.md)

Public 与 Admin 两个 HTTP 表面的适配器：路由表、请求边界、会话 Cookie 与 CSRF、origin allowlist、进程内限流、浏览器安全头、DTO 映射、WebSocket 实时 Hub、内嵌或静态挂载浏览器资源与 SPA 路由、健康探针与 Prometheus 端点，以及 TCP/Unix listener 的连接服务。业务能力全部通过应用端口注入（`PublicApiState`、`AdminApiState`），端口缺失时返回明确的能力不可用错误。

## 对外入口

| 入口 | 用途 |
| --- | --- |
| `public_router_with_pages(version, boundary, anonymous_read_gate, pages)` / `admin_router_with_pages(version, boundary, pages)` | 构建两个表面的 axum `Router`，并由装配根传入构造好的 `SurfacePages`（纯内嵌或带 `[web].mount_root` 静态挂载）；安全头的 surface 默认策略与构建号报告均取自 `pages`，匿名读闸门句柄取自 `PublicApiState::anonymous_read_gate` |
| `SurfacePages` / `WebMountError` | 页面构建集合与静态挂载加载错误；支持纯内嵌（`SurfacePages::embedded`）及磁盘静态挂载（`SurfacePages::with_public_mount`/`SurfacePages::with_admin_mount`），挂载校验失败由装配根终止启动 |
| `WebScriptPolicy::{Dioxus, Solid}` | 闭集脚本策略：Solid 为 `script-src 'self'`；Dioxus 只服务回切到的已发布旧页面（v0.1.0–v0.1.8），为 `script-src 'self' 'unsafe-eval' 'wasm-unsafe-eval'`；两者都保留 `style-src 'self' 'unsafe-inline'` |
| `PublicApiState` / `AdminApiState` | 端口集合（`Option<Arc<dyn …>>`）：`new` 接收命名字段的 `PublicPorts` / `AdminPorts`（未给出的端口为 `None`），再以 builder 追加可选能力（含 Public `with_command_receipts`、Admin `with_order_writes` 等） |
| `PublicHttpSecurity` / `AdminHttpSecurity` | origin、Cookie、限流、可信代理与请求超时策略，启动时校验 |
| `HttpListener` / `serve_http` / `UnixHttpListener` | TCP/Unix 已绑定 listener 与连接服务（5 秒请求头读取超时、优雅关闭）；Unix 变体只在 Linux 编译。Worker control socket 也用 `UnixHttpListener` 绑定，实例锁与 peer 过滤、路由见[crates/auction-jobs/README.md](../auction-jobs/README.md) |
| `spawn_metrics_listener` | 三角色附加指标出口；只持有同一 `ProcessMetrics` 与 `RuntimeSwitches`，绑定/服务失败只降级采集 |
| `RealtimeHub` | Public 进程内 WebSocket 广播 Hub，每连接有界缓冲，慢连接被淘汰 |
| `serve_admin_setup_asset` | 首次设置页面复用 Admin 内嵌资源（不经挂载）；CSP、入口 `Link` 与静态资源回退随 Admin 页面使用的脚本策略，全部响应禁止缓存 |

监听器归属、`TaskGuard` 生命周期与关闭顺序由装配根决定；`serve_http` 不解析配置、不做认证或限流。

## 请求边界

- **请求 ID 与来源**：读取或生成 `x-request-id` 并始终回传，非法或重复输入拒绝；只有来自 `trusted_proxy_cidrs` 的 TCP 对端或启用 `trusted_unix_proxy` 的 Unix 上游才采信 `X-Forwarded-For`，限流按真实客户端地址计数。
- **origin 与限流**：启用 allowlist 时状态变更请求可省略 `Origin`，一旦提供必须唯一且精确匹配；WebSocket 升级必须且只能携带一个可信 Origin。固定窗口按地址计数，登录、状态变更、realtime 尝试、匿名公开读取与浏览器错误信标使用独立账本（会话读取 `GET /api/v1/session` 与其余身份读取在认证成功时不计入任何账本；带会话 Cookie 却认证失败的请求按来源计入独立的会话失败账本，窗口沿用 `rate_limit_window_seconds`，上限取 `session_failure_rate_limit`（省略时等于 mutation 上限），超限后该来源带 Cookie 的 `/api/` 请求在查库前返回 `429 rate_limited`，登录除外，账本只是内存态提前拒绝，不决定会话有效性），超限返回 `429 rate_limited` 与 `Retry-After`；匿名公开读取另有进程内并发上限，无许可时立即返回 `429 read_busy`（同样带 `Retry-After`）。
- **严格解析**：JSON 写接口拒绝未知字段与非 JSON 类型；方法严格匹配，JSON GET 不隐式接受 HEAD；普通请求与升级前握手受 `request_timeout_seconds` 限制，不限制升级后的连接寿命。
- **安全头**：`X-Frame-Options: DENY`、禁止类型嗅探、来源策略与 CSP（同源脚本、表单只提交同源；Solid 页面只允许同源脚本，回切的旧 Dioxus 页面另放行 `unsafe-eval`/`wasm-unsafe-eval`；两者都保留内联样式例外，理由见[docs/architecture.md#安全边界](../../docs/architecture.md#安全边界)）。策略由装配根按 surface 显式选择，合并服务里 Public 与 Admin 可以不同。HSTS 只在确认浏览器经 HTTPS 访问时发送，代理后只采信可信上游的 `X-Forwarded-Proto`。
- **指标**：全局边界按路由模板记录响应量、状态码与生成耗时；`route` 来自 `MatchedPath`，缺少模板固定 `__unmatched__`，不把原始路径、query、用户、IP 或 Cookie 放进 label。口径见[crates/auction-observability/README.md#http-与连接口径](../auction-observability/README.md#http-与连接口径)。

逐项状态码、头与顺序的完整契约见[docs/contracts/routes.md](../../docs/contracts/routes.md)。

## 会话

| 表面 | Cookie | 说明 |
| --- | --- | --- |
| Public | `auction_public_session` | 登录 key 换取不透明 token，HttpOnly；时长由账号偏好决定 |
| Admin | `auction_admin_session` + `auction_admin_csrf` | 写操作须在 `x-csrf-token` 头回传 CSRF token |

`cookie_secure = true` 时 Cookie 带 `Secure`，生产 HTTPS 必须开启。Admin 写守卫先检查限流、Origin 与 CSRF，再读取权威会话；已核对的 CSRF 值在同一请求中复用。WebSocket 每连接发送队列有界，队列满时 Hub 淘汰发送端并以 `1013` 关闭。

## 浏览器资源与健康

`web-embed` 构建的资源来自 `web/` 的 Vite 产物（`target/web/<surface>/public`，含默认语言之外、带内容指纹的 FTL 译文）。配置了 `[web].mount_root` 时，`crates/auction-http/src/assets/mount/` 在启动阶段读取并逐文件校验 `<mount_root>/<surface>/ENTRY.v1` 与 `<build_id>/MANIFEST.v1`（摘要、文件集合、路径安全与大小上限），任一项失败返回 `WebMountError` 并由装配根拒绝启动，绝不静默退回内嵌页面。

独立入口策略（`crates/auction-http/src/assets/independent.rs`）：`/consignment` 及 `/consignment/*` 下批准的浏览器路由属于 `EntryClass::Independent`，始终由挂载的 Solid 独立入口提供；其余页面属于 `EntryClass::Default`，按入口指针提供当前 Solid 页面或冷回切时的旧 Dioxus 壳（已发布旧包物化而来）。静态资源层按对应入口的 `WebScriptPolicy` 判定指纹命名与不可变缓存，不按文件名猜测。旧 Dioxus 壳使用 `-dxh<8–16 位十六进制>` 命名；Solid 对 `assets/` 下每个文件（含子目录）的最后一级文件名匹配 `名字-8位指纹.扩展名`。Solid 产物须产出唯一的 `assets/favicon-*.svg` 供 `/favicon.ico` 映射。可压缩资源带构建期 brotli 副本，按 `Accept-Encoding` 协商并声明 `Vary`，`.br` 路径不对外提供。API-only 构建使用固定空资源目录。除精确静态资源外，只有[crates/auction-http/src/assets/routes.rs](src/assets/routes.rs)登记的参数路径返回 `index.html`，未知路径 404，资源缺失时页面路由 503；入口回退的 `Link` 中，旧 Dioxus 壳保持旧的 `<link>` 逐条 `rel=preload` 转写，Solid 另识别 `modulepreload` 与入口模块脚本，精确 `/index.html` 不添加。新增或删除页面时同步前端路由表、该清单与[docs/contracts/routes.md](../../docs/contracts/routes.md)。

| 路径 | 含义 |
| --- | --- |
| `/health/live`、`/health/ready` | 进程存活；Public 为数据库与 realtime relay 新鲜，Admin 为数据库就绪 |
| `/health`、`/api/v1/health` | 服务名、状态与运行进程版本 |
| `/metrics` | 直连 GET/HEAD 的 Prometheus 文本；默认拒绝任何转发头（优先于 request-id 400），loopback/Unix 限制与 Caddy 404 规则见[ops/README.md#指标](../../ops/README.md#指标) |

`HttpReadinessProbe` 默认只缓存最终布尔值一秒并合并并发，正负都缓存、过期不返回旧成功；关闭缓存恢复逐次检查。策略语义见[docs/contracts/routes.md#健康与指标publicadmin](../../docs/contracts/routes.md#健康与指标publicadmin)与[ops/config/README.md#就绪策略](../../ops/config/README.md#就绪策略)。`RealtimeHub` 经 `RealtimeRecorder` 记录 push/relay 观测，关闭 metrics 时 no-op，线协议见[docs/contracts/realtime.md#推送观测边界](../../docs/contracts/realtime.md#推送观测边界)。

## 安全错误记录

HTTP 层错误投影覆盖类型化错误映射、5xx helper、请求 panic/超时、listener/连接与 WebSocket；在原错误折叠时先投影再返回原响应。诊断字段为固定 owner `kind`、语义 `phase`、闭集 `safe_kind` 与业务 UUID，`route` 只来自 `MatchedPath`。500/不变量/panic 用 ERROR，依赖/超时/未确认结果用 WARN，正常 4xx 不记 ERROR。完整规则见[crates/auction-observability/README.md#未持久化错误](../auction-observability/README.md#未持久化错误)与[ops/README.md#安全错误与未持久化指标](../../ops/README.md#安全错误与未持久化指标)。

## 源码结构

| 路径 | 内容 |
| --- | --- |
| `crates/auction-http/src/server/` | 监听与连接服务、Unix listener、健康、readiness、构建号、指标出口与路由表（`crates/auction-http/src/server/surfaces.rs`） |
| `crates/auction-http/src/middleware/` | 请求边界：origin/限流/安全头（`crates/auction-http/src/middleware/security/`）、转发来源拒绝、严格 JSON、方法严格性、读闸与响应缓存 |
| `crates/auction-http/src/admin/` · `crates/auction-http/src/public/` | 两个 surface 的 handler、路由装配与只有单一调用方的 DTO 映射（如 `crates/auction-http/src/admin/reports/`、`crates/auction-http/src/public/account.rs`、`crates/auction-http/src/public/competition/mapping.rs`） |
| `crates/auction-http/src/public/consignment/` · `crates/auction-http/src/admin/consignment/` | 寄售市场的参数、DTO 映射、处理器与路由组。Public 经 `with_consignment`/`with_deposit`/`with_purchase`/`with_orders`/`with_recovery`/`with_command_receipts`/`with_rights` 注入：`crates/auction-http/src/public/consignment/deposit/` 提供 v2 状态、本人寄件指引、预约签发与代管件撤回，`crates/auction-http/src/public/consignment/purchase.rs` 与 `orders.rs` 提供公开 v2 目录、购买与本人订单，`crates/auction-http/src/public/consignment/recovery/` 提供卖家重列与本人损失回执，`crates/auction-http/src/public/consignment/command_receipts/` 提供本人 v2 命令回执查询，`crates/auction-http/src/public/consignment/rights/` 提供受限权利六条路由。Admin 经 `with_consignment`/`with_deposit`/`with_orders`/`with_order_writes`/`with_loss`/`with_loss_confirmation` 注入：`crates/auction-http/src/admin/consignment/quarantine/` 提供隔离详情、重检、解除隔离、运营止售与解除，`crates/auction-http/src/admin/consignment/orders/` 与 `loss/` 提供订单读取/复核/处置、损失案件与灭失确认。Solid 专属页面地址与路由见[docs/contracts/routes.md#浏览器入口](../../docs/contracts/routes.md#浏览器入口)与[docs/contracts/routes.md#寄售市场](../../docs/contracts/routes.md#寄售市场) |
| `crates/auction-http/src/errors/` · `crates/auction-http/src/query/` · `crates/auction-http/src/mapping/` | 跨 handler 共用的稳定错误外壳；查询白名单、正整数（含 `page_size` 上限）、页码偏移与规范 UUID 解析；Admin/Public 时间戳格式、五种 keyset 游标编解码，以及 `crates/auction-http/src/mapping/listing_v2.rs`（本人与 Admin 共用 v2 挂单投影 `owned_v2`、`equipment_view`、`equipment_level`、`wire_code`）。handler 从定义处导入，`admin/`、`public/` 门面不转出 |
| `crates/auction-http/src/session/` · `crates/auction-http/src/state/` · `crates/auction-http/src/reads/` · `crates/auction-http/src/realtime_hub/` | Cookie/CSRF/守卫；API state（`PublicApiState`、`AdminApiState`）；Public 只读处理器及其 DTO 映射（`crates/auction-http/src/reads/mapping.rs`）；WebSocket Hub |
| `crates/auction-http/src/assets/` · `crates/auction-http/src/diagnostics/` | 内嵌资源、`crates/auction-http/src/assets/mount/` 静态挂载、`crates/auction-http/src/assets/independent.rs` 独立入口策略与[crates/auction-http/src/assets/routes.rs](src/assets/routes.rs)浏览器路由清单；诊断上下文与安全投影 |

`auction-http` 的模块树与目录层级一致，不使用 `#[path]` 重排文件位置。
