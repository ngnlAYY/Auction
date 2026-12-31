# HTTP 路由契约

[docs/README.md](../README.md) · [docs/contracts/realtime.md](realtime.md) · [docs/contracts/database.md](database.md) · [crates/auction-http/README.md](../../crates/auction-http/README.md) · [crates/auction-contracts/README.md](../../crates/auction-contracts/README.md)

本页列出各进程对外提供的全部 HTTP 路径。路由表的权威来源是[crates/auction-http/src/server/surfaces.rs](../../crates/auction-http/src/server/surfaces.rs)（API）与[crates/auction-http/src/assets/routes.rs](../../crates/auction-http/src/assets/routes.rs)（浏览器页面）；增删路径时三处必须同步修改。

## 通用约定

### 响应外壳

```json
{"code": "ok", "message": "…", "data": { … }}
{"code": "bid_too_low", "message": "…", "data": null, "request_id": "…"}
```

- `code` 是稳定的机器可读值，客户端只依据 HTTP 状态与 `code` 分支，不解析 `message`（中文提示，可能调整）。通常成功为 HTTP 200 / `ok`；创建拍卖、用户、手工录入 lot、寄售预约签发与 v2 寄售购买为 201 / `created`；凭据录入与首次发布规则为 201 / `ok`；触发邮件轮询为 202 / `accepted`；创建代理仍为 200 / `ok`。
- Public/Admin 响应头始终回传 `x-request-id`（合法输入沿用，缺失时生成，非法或重复输入返回 400；指标转发拒绝优先返回 404 并回传安全生成的标识）；错误 JSON 含 `request_id` 字段，但 handler 的常规错误可能为 null，排查以响应头为准。
- Public/Admin 的每个不可被共享缓存重放的 HTTP 响应（会话、就绪、进行中场次的读取、命令结果、错误与 WebSocket 升级响应，即 CDN 专用头为 `no-store` 的全部响应）都回传 `x-auction-build`；允许共享缓存保存的响应（带指纹的静态资源、入口文档、世界目录与已结算/历史类读取）不带，因为重放的副本只能说明生成它的那个进程，部署后会让新页面误判版本过期。该头的值是当前进程构建号，1–64 位 `[A-Za-z0-9._-]`，由发布构建的 `AUCTION_BUILD_ID` 注入，未注入时为包版本。浏览器只把它与自身构建号比较，并且只采信 `Cache-Control` 含 `no-store` 的响应上的值：可缓存的响应可能是旧版本留在浏览器或 CDN 缓存里的副本，再验证的 304 只能覆盖、不能删除已存副本的响应头，所以旧版本留下的构建号不能当作当前进程的声明。不一致时提示刷新，不自动重载页面，也不改变响应正文、缓存策略或状态码。该头不参与鉴权、幂等与缓存决定。
- 配置了页面静态挂载（见[ops/README.md](../../ops/README.md)）时，每个带 `x-auction-build` 的响应同时带 `x-auction-build-independent`：前者是入口指针所指页面的构建号，后者是独立入口（`/consignment` 前缀下的 Solid 页面）的构建号，字符集与取值规则相同。页面响应的 CSP 与脚本策略按所服务的 build 绑定，独立入口始终是 Solid；未配置挂载时只带 `x-auction-build`，响应字节不变。两个头都不参与鉴权、幂等与缓存决定，实时首帧的 `independent_build` 取值见[docs/contracts/realtime.md](realtime.md)。
- 安全响应头随每个响应回传：CSP（同源脚本与样式源，`form-action 'self'`、`frame-ancestors 'none'`；Solid 页面只允许同源脚本（回切的旧 Dioxus 页面另放行 `unsafe-eval`/`wasm-unsafe-eval`），内联样式仍为例外，理由见[docs/architecture.md#安全边界](../architecture.md#安全边界)）、`X-Frame-Options: DENY`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer` 与 Permissions-Policy。`Strict-Transport-Security: max-age=31536000` 只在浏览器经 HTTPS 访问时出现：代理后仅采信可信上游的 `X-Forwarded-Proto`，明文请求与开发环境不发送；不含 `includeSubDomains` 与 `preload`。这些头不参与缓存、鉴权与幂等决定，客户端不应据其改变业务行为。
- 时间为 RFC 3339 字符串；金额为整数 Credits；标识为小写 UUID 字符串。

### 通用错误码

| HTTP | code | 场景 |
| --- | --- | --- |
| 400 | `invalid_query`、`invalid_json`、`unexpected_body`、`invalid_*` | 查询参数不在白名单或格式错误；请求体不是合法 JSON、含未知字段或字段非法；仅接受空正文的接口收到请求体 |
| 401 | `unauthenticated` | 会话缺失或过期 |
| 403 | `origin_forbidden`、`bidder_ineligible` 等 | origin 不在 allowlist；无竞价资格 |
| 404 | `not_found` | 资源不存在或对当前调用者不可见 |
| 409 | `command_conflict` 及各业务冲突码 | 同一 `command_id` 携带不同请求；版本不匹配；业务规则拒绝 |
| 405 | `method_not_allowed`（带 `Allow`） | 路径存在但方法不受支持 |
| 413 / 415 | `body_too_large` / `unsupported_media_type` | 请求体超过路由上限；写接口非 JSON 内容类型 |
| 429 | `rate_limited`（带 `Retry-After`）、`read_busy`（带 `Retry-After`）、`realtime_busy` | 速率或连接数超限；Public 的 `/api/` 请求带会话 Cookie 却认证失败（401，或 `GET /api/v1/session` 的 `data: null`）的次数超过每来源窗口上限（上限为 `[http_security] session_failure_rate_limit`，省略时等于 `mutation_rate_limit`，窗口同 `rate_limit_window_seconds`，见[ops/config/README.md](../../ops/config/README.md)；独立账本，IPv6 按 /64）后，该来源后续带会话 Cookie 的 `/api/` 请求（含被封来源携带过期 Cookie 的匿名读）在查库之前返回 `rate_limited`（带 `Retry-After`）；认证成功、不带 Cookie 的请求与 `POST /api/v1/session` 登录不受影响，会话失败 429 计入 `auction_http_rate_limit_rejections_total{kind="session_failure"}`；匿名读的来源窗口或进程内并发已达上限（[公开目录读取合并在途计算](#公开目录在途合并)时，并发许可只由实际计算者占用；两类拒绝分别计入 `auction_http_rate_limit_rejections_total{kind="anonymous_read"}` 与 `auction_http_read_gate_busy_total`，口径见[crates/auction-observability/README.md#http-与连接口径](../../crates/auction-observability/README.md#http-与连接口径)） |
| 501 | `feature_not_supported` | 部分可选端口未装配（如 Admin 缺少 `credential_data_key` 时的凭据管理；用户管理是例外，见其路由行）；无数据库的 Public 读取/会话常用 503 |
| 503 | `storage_unavailable`、`temporarily_unavailable`、`realtime_unavailable` | 依赖或实时 Hub 暂不可用 |
| 422 | `invalid_watch`、`invalid_watch_preference`、`invalid_session_preference`、`pm_channel_unavailable`、`not_acknowledgeable`、`invalid_feedback` | 标记或账号偏好输入不满足约束；PM 渠道不可用；投递没有确认处置资格；反馈内容或处置参数不满足约束 |
| 500 / 504 | `internal_error` / `timeout` | 内部处理失败 / 普通 HTTP 请求或 WebSocket 握手超时 |

带过滤器的读取按各路由白名单解析查询参数，未声明的参数返回 `invalid_query`；不接受查询参数的业务命令由对应 handler 拒绝。JSON 写接口拒绝未知字段；登录、退出、会话 Cookie 同步与校验类接口按各自协议处理。Public/Admin 业务路由严格匹配方法，除倒计时明确支持 HEAD 外，JSON GET 不隐式接受 HEAD；健康、指标、静态资源与首次设置由各自 owner 定义方法边界。

### 写命令

持久化业务命令通常带客户端生成的 `command_id`（UUID）。服务端以“命令种类 + 聚合 + 请求摘要”记账：同一 ID 同一请求重放原结果；同一 ID 不同请求返回 `409 command_conflict`（部分 owner 使用专属冲突码）。客户端在结果不确定（超时、断网）时必须用**同一 ID 与同一请求体**重试。多数业务命令还要求携带服务端投影给出的期望版本（`expected_version`、`expected_state_version`、`expected_fencing_version`），版本不匹配时返回 409，需重新读取后再决定。登录、退出、Admin 人工活动续期、空 PUT 会话同步、规则/关于/runtime 候选校验、人工 Sent 证明预览、凭据在线校验与首次设置不使用该命令外壳；realtime 重放兼容省略 ID，由服务端按请求确定生成稳定 ID。

浏览器解除“结果未知”必须依据该路由可识别的确定响应，不能只依据 HTTP 409。标记、提醒渠道偏好与登录时长偏好的确定冲突分别为 `409 watch_conflict`、`409 watch_preference_conflict`、`409 session_preference_conflict`；无法解码或不符合该路由契约的 409 不解除此前累计的未知状态，仍须保留原命令与请求重试。

### 缓存头

公开目录类读取（拍卖列表、当前拍卖、批次列表、批次详情、竞价日志，以及匿名公开的寄售服务状态与公开挂单列表/详情）在成功时（拍卖路由限进行中场次）返回 `Cache-Control: private, max-age=2, stale-while-revalidate=5`：只有浏览器自己可以保存 2 秒（过期后 5 秒内允许先用旧副本再后台再验证），共享缓存与 CDN 不得保存。这些内容与身份无关，`private` 表达的是新鲜度：竞价事件之后客户端立即带 `If-None-Match` 再验证，共享缓存里哪怕 2 秒的旧副本也会把它答成 304，页面停在事件之前的价格与领先者上。补偿池汇总带共用补偿池的当前余额，履约进度随寄出、领取、付款、退回与撤销持续变化，两者都为 `no-cache`（可保存，每次使用前必须再验证）；世界目录、规则、关于、黑名单与注册说明属于低频变化内容，使用下文的低频档。成功正文（上限 2 MiB）附带由 SHA-256 内容摘要生成的强 `ETag`；请求 `If-None-Match` 精确匹配、弱比较匹配或为 `*` 时返回 304，保留 `Cache-Control` 与 `ETag`，不带正文与 `Content-Length`。`no-store` 响应绝不缓冲、绝不附加 ETag，缓存中间件也不放宽处理器已有的禁止存储策略；错误响应保持 `no-store`。倒计时 SVG 在仍倒数或尚未排期时为 `Cache-Control: public, max-age=5`，计时目标已过去（图片固定为结束态）时改用低频档；含会话或命令结果的响应以及全部 Admin 接口返回 `no-store`。批次列表与详情响应中的完整游戏装备 URL 含公开访问 key，进行中场次按上述目录短缓存策略只由浏览器保存最多 2 秒（`stale-while-revalidate` 另至多 5 秒），该 URL 不进入日志或调试输出。

#### 公开目录在途合并

非寄售的公开目录 GET（世界目录、注册与反馈受理说明、规则与关于、黑名单、补偿池、拍卖列表与当前拍卖、场次摘要、批次列表与详情、竞价日志、履约清单、价格历史）对同一路径与查询串的并发请求合并计算：跟随者排队等待，只复用在它到达之后才开始的计算结果，因此读到的数据不早于自行查询。只共享大小不超过 2 MiB 的成功响应，错误各自计算；领头请求被客户端断开时跟随者自行计算。匿名读并发许可只由实际计算者占用，许可耗尽时计算者得到 `429 read_busy`，排队者不占许可、等待时间受请求超时约束。来源频率限制与 ETag 再验证仍逐请求处理。

已结算与低频变化的内容使用更长缓存，并允许共享缓存与 CDN 保存，按内容多久变一次分两档：

| 档位 | `Cache-Control` | 内容 | 何时变化 |
| --- | --- | --- | --- |
| 低频 | `public, max-age=300, s-maxage=300, stale-while-revalidate=3600` | 世界目录、规则、关于、黑名单、注册说明、反馈受理说明；已结算拍卖列表、价格历史、补偿池流水与逐件明细 | 运营在管理端修改或重启生效；场次结算、成交撤销冲正时追加 |
| 已结算 | `public, max-age=86400, s-maxage=86400, stale-while-revalidate=604800` | 已结算场次摘要（`/api/v1/auctions/{auction_id}/summary`）、已结算批次的 lots、lot 详情与竞价日志 | 状态、金额与来源事实不再变化；领先者与出价人显示账号当前用户名，随改名更新 |

低频档 5 分钟内直接使用缓存；之后一小时内缓存先回旧副本并在后台刷新，下一次请求拿到新内容；超过一小时无人访问则同步回源。运营修改或新结算最迟在“5 分钟后的第二次访问”可见，单次访问看到的内容最多旧约 65 分钟；需要立即生效时清除对应 URL 的 CDN 缓存（见[ops/README.md#cdncloudflare](../../ops/README.md#cdncloudflare)）。已结算档 1 天内直接使用缓存，之后 7 天内先回旧副本并在后台刷新：账号改名（管理端改名或回滚、`rebind` 换绑、论坛身份同步）后，这三类响应最迟在“1 天后的第二次访问”显示新名字，单次访问看到的名字最多旧约 8 天；需要立即生效时按前缀清除 `/api/v1/auctions/` 与 `/api/v1/lots/` 的 CDN 缓存，浏览器已保存的副本不受清除影响，仍按 1 天到期。准入与金额从不读取这些缓存：世界停用、黑名单与规则的效力都由服务端在命令事务内即时判定。论坛同步开关取自 Worker 的最新观测，心跳缺失时要立刻反映，保持 `no-store`。两档响应都附带内容 ETag；进行中场次继续使用 2 秒目录缓存。

静态资源携带由所选表示的 SHA-256 摘要生成的强 `ETag`。只有 `assets/` 下符合本 surface 页面指纹命名的资源使用 `public, max-age=31536000, immutable` 并保留 `Last-Modified`：Solid 产物对 `assets/` 下（含子目录）每个文件的最后一级文件名匹配 `^[A-Za-z0-9][A-Za-z0-9._-]*-[A-Za-z0-9_-]{8}\.[A-Za-z0-9]+$`（如 `chunks/index-B2UikXgQ.js`）。回切的旧 Dioxus 壳产物在扩展名前带 `-dxh` 与 8–16 位十六进制（如 `app-dxh01234567.js`）。脚本策略与 CSP 一样由装配根经 `SurfacePages`（内部携带 `WebScriptPolicy`）显式传入，不按文件名猜测；另一种策略的命名不享受不可变缓存。SPA 入口文档、HTML 和稳定文件名的资源（包括 `assets/` 下的原名文件）使用 `no-cache`，其中 `/favicon.ico` 映射到内嵌目录里唯一的 `assets/favicon-*.svg`，并使用 `public, max-age=86400`。入口和其他稳定 URL 按内容 ETag 再验证，因为不同内容的构建可能共享同一个时间戳。

Public、Admin 与首次设置的静态文件、SPA 入口别名及 `/favicon.ico` 共用 `Accept-Encoding` 协商。合并全部头行，同一编码的显式项优先于 `*`，重复权重取较小值，非法权重按零处理。按以下顺序选择表示。

1. 客户端显式接受 `br`（权重大于零）且有 Brotli 副本时，返回副本和 `Content-Encoding: br`。
2. 否则，只要客户端接受原文（`identity`）就发送原文。缺头、空头和单独出现的正权重通配均发送原文。
3. `identity;q=0` 或无显式 `identity` 例外的 `*;q=0` 会排除原文。此时若有 Brotli 副本且 `br` 可按正权重通配匹配，返回副本和 `Content-Encoding: br`。其余情况对 GET 与 HEAD 返回空正文的 406，附 `Vary: Accept-Encoding` 和 `Cache-Control: no-store`。

参与协商的成功响应和 304 一律带 `Vary: Accept-Encoding`。只有原文的资源也新增这个响应头，防止缓存把原文交给明确拒绝它的客户端。404、405 与缺少入口产物时的 503 优先于编码协商。直接访问 `.br` 静态文件返回 404。

`If-None-Match` 支持精确匹配、弱比较匹配与 `*`。缺少该头时，指纹资源仍可在 `If-Modified-Since` 与 `Last-Modified` 同秒时返回 304。稳定 URL 的日期请求返回完整的当前表示。再验证命中的 304 保留缓存头并在响应头处结束。GET、HEAD 和 304 若传送 `Content-Length`，其值等于对应 200 表示的字节数。批准的浏览器路由回退到入口文档时，响应另带 `Link`，供 CDN 在等待源站时先发 103 Early Hints。回切的旧 Dioxus 入口只扫描 `<link>`，逐条写 `rel=preload; as=…`，不读取 `<script>`、不按 URL 去重，因此同一 URL 的不同 `as` 都保留，头部与旧实现逐字节相同。Solid 入口按文档顺序处理 `<link>` 与 `<script>`：样式表与 `<link rel="preload">` 按现有规则写 `rel=preload; as=…`，`<link rel="modulepreload">` 与入口 `<script type="module" src>` 写 `rel=modulepreload`，保留 `crossorigin`，同一 URL 以文档中首次出现的声明为准。精确请求 `/index.html` 不添加该头。

CDN 专用头（`CDN-Cache-Control` 与 `Cloudflare-CDN-Cache-Control`，每个响应都带）跟随响应语义：静态响应使用同一缓存指令；动态响应中 `no-store` 与 `private` 映射为 `no-store`，`no-cache` 映射为 `no-cache`；`public` 且带有效 `max-age`/`s-maxage` 的公开读取获得边缘缓存资格，指令按边缘语义重写为 `public, max-age=<s-maxage，缺省取 max-age>`，并照搬 `stale-while-revalidate` 与 `stale-if-error`（Cloudflare 在指令含 `s-maxage` 时不提供过期后先回旧值、后台刷新，所以不原样复制）；其余（缺失缓存头、无 `public`、无新鲜度或新鲜度写坏）一律 `no-store`。`no-store` 永不因 CDN 映射被放宽。前置 CDN 需要的缓存规则见[ops/README.md#cdncloudflare](../../ops/README.md#cdncloudflare)。

## 健康与指标（Public、Admin）

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/health/live` | 进程存活：`{"code":"live","message":"…","data":{"live":true}}` |
| GET | `/health/ready` | 就绪：Public 要求数据库与 realtime relay 新鲜；Admin 要求数据库就绪；均按审计模式判定。默认 shadow 保持任一审计失败即未就绪并记录分类差异，显式 classified 才仅由 permanent + unknown 阻断。成功为 200 / `ready`，未就绪为 503 / `not_ready` |
| GET | `/health`、`/api/v1/health` | 服务名、状态与运行进程版本 |
| GET / HEAD | `/metrics` | 直连 Prometheus 文本（HEAD 无正文）；需启用 metrics，且 listener 为 loopback TCP 或 Unix socket |

### 就绪判定

数据库迁移模式默认 shadow，实际仍严格匹配；只有显式 compatible 才允许完整登记的兼容未来后缀，失败记录、缺项、未知等级或查询失败均不能放行。精确定义见[docs/contracts/database.md#迁移兼容登记与就绪](database.md#迁移兼容登记与就绪)。schema 子检查自身总预算 750ms，对 HTTP 缓存关闭、heartbeat 与 supervisor 也生效；审计与 relay 等其他条件仍参与最终结果。

就绪检查默认启用一秒进程缓存与并发单飞，只保存最终就绪布尔值；正负结果均缓存，过期后等待新检查，不继续返回过期成功。检查限时 750ms，超时、异常或刷新任务取消均产生未就绪；请求断开不取消共享刷新。`Cache-Control: no-store` 及 JSON 结构保持不变，缓存不由代理、CDN 或浏览器持有。开关见[ops/config/README.md#就绪策略](../../ops/config/README.md#就绪策略)。

在持续探测、依赖检查可在预算内完成的条件下，缓存额外滞后至多 1 秒；真实条件在上一轮完成后变化，转换预算为 1 + 0.75 = 1.75 秒；变化发生在正在进行的检查中时，保守计入两轮检查，总计至多 2.5 秒，另加调用方探测间隔及调度/网络时间。无请求时没有后台刷新，下次请求才触发；不可重试或未知审计失败保持粘滞，需修复后受控重启。关闭缓存后不承诺这组时限，沿用逐次检查与 HTTP 请求预算。

探针每轮只读 `_sqlx_migrations`，校验完整迁移版本序列、成功状态及允许的 checksum；不读取其他角色心跳。Public relay 条件仍为最近 `max(4 × poll_interval_millis, 5 秒)` 内成功且未标记失败。心跳独立检查，不复用 HTTP 缓存。Worker control `/v1/health/ready` 在运行/排空状态之外使用同一探针与一秒缓存，缓存只跟随 `[readiness] cache_enabled` 基线、不接受在线开关覆盖，见下文[Worker control（Unix socket）](#worker-controlunix-socket)。

### 指标出口

Public/Admin 的 `/metrics` 默认拒绝任意来源携带 `Forwarded`、任何 `X-Forwarded-*`、`X-Real-IP`、`Via`、`CF-Connecting-IP`、`CF-Ray` 或 `True-Client-IP` 的请求，只判断头存在性，不解析或记录头值；空值、重复或非法值也拒绝。任何方法均返回空 404，不带 `Allow`，并附安全响应头、`Cache-Control: no-store` 与安全 request-id；该拒绝优先于 request-id 400、方法 405 和指标编码。

直连的其他方法保留空 405 与 `Allow: GET,HEAD`；GET/HEAD 在未启用、带 query 时返回 404，编码失败返回 500。未注册的路径变体沿用 fallback 的 404。路由使用 `any(...)` 注册并由 owner 显式检查方法，避免框架对拒绝响应补出 `Allow`。

部署层 `common.toml [metrics] reject_forwarded_requests` 默认 true，设为 false 并重启 Public/Admin 后不再拒绝携带转发头的请求；指标启用、query 与监听限制仍生效。Admin runtime 只覆盖 `metrics.enabled`，该安全开关不进入 runtime 文档、不改变文档指纹或命令摘要。配置见[ops/config/README.md#commontoml](../../ops/config/README.md#commontoml)，Caddy 的公网 404 规则与应用收紧同时保留。

### 浏览器错误信标（Public、Admin）

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/v1/browser-errors` | 匿名、限流、无请求体。查询参数 `class` 为闭集 `wasm_panic`（已发布的协议值，当前页面沿用它上报 panic）、`dto_decode`、`realtime_protocol`、`i18n_format`（发布构建中译文格式化失败、界面已退回显示消息 ID）；`build` 为 1–64 位 `[A-Za-z0-9._-]`。两者必须各出现一次；请求体必须为空。服务端只累加进程内计数，不写数据库、不记录查询值或错误正文。成功为 204 无正文；缺失、重复或非法参数为 400 `invalid_query`；任何非空请求体为 400 `unexpected_body`；超过每来源固定窗口上限为 429 `rate_limited`（带 `Retry-After`）。`build` 与当前进程构建号不同只增加构建偏差计数，不改变响应，也不进入指标标签。 |

信标使用独立的每来源限流账本，不消耗登录或业务 mutation 配额；拒绝计入 `auction_http_rate_limit_rejections_total{kind="browser_error"}`。`auction_browser_errors_total{class}` 只接受上述四类；`auction_browser_error_build_mismatches_total` 表示部署后仍在使用旧构建的页面。前端发送实现位于 `web/shared/src/ui/bootstrap/`。浏览器因 ResizeObserver 单帧未送达完通知而派发的无害 `error` 事件（`error` 为空，消息精确为 “ResizeObserver loop completed with undelivered notifications.” 或 “ResizeObserver loop limit exceeded”）不算页面 panic，不上报，也不显示失败横幅。

## Public API

“会话”列：— 不需要；✓ 需要登录（Cookie `auction_public_session`）。

### 列表页长

下表各 Public 列表的 `page_size` 取值统一为 1–200，上限是 `auction-contracts` 的 `MAX_PUBLIC_PAGE_SIZE`，后端解析与 Public 页面的分页器、地址栏和本地偏好共用；省略时取各路由自己的默认值：

| 默认 `page_size` | 路由 |
| --- | --- |
| 20 | `/api/v1/auctions`、`/api/v2/auctions`、`/api/v1/auctions/{auction_id}/lots`、`/api/v1/auctions/{auction_id}/bid-log`、`/api/v1/me/bids` |
| 25 | `/api/v1/compensation-pool` |
| 50 | `/api/v1/price-history`、`/api/v1/blacklist`、`/api/v1/compensation-pool/{auction_id}/movements`、`/api/v1/compensation-pool/{auction_id}/lots` |
| 100 | `/api/v1/events` |

超过 200、为 0 或负数、为空、不是整数或超出 64 位整数范围的取值，都在读取数据库之前以 400 拒绝：黑名单沿用其分页错误码 `invalid_pagination`，其余路由为 `invalid_query`；重复出现与其他未登记参数一样是 400 `invalid_query`。带 `cursor` 的游标页同样受该上限约束。`/api/v1/events` 另外只接受规范十进制（不接受 `+1`、`01`）。`page` 与 offset 上限不变。Public 页面的内置整目录遍历（标记页的 lot 目录、往期场次查找）按 200 逐页读取。`/api/v1/auctions/{auction_id}/fulfillment` 不在上表：它保留自己的默认 50、上限 100，见[履约进度](#履约进度)。

### 目录与内容

| 方法 | 路径 | 会话 | 查询参数 / 说明 |
| --- | --- | --- | --- |
| GET | `/api/v1/worlds` | — | 已启用的世界列表 |
| GET | `/api/v1/rules` | — | `lang`：规则文档（en、zh-CN、zh-TW、ja、ko）；请求语言缺失时回退到 en，仍缺失为 `503 rules_unavailable` |
| GET | `/api/v1/about` | — | `lang`：“关于”文档，响应形状与缓存策略同规则文档；请求语言缺失时回退到 en，尚未发布为 `404 about_unpublished`（确定的空状态，不是故障） |
| GET | `/api/v1/blacklist` | — | `page`、`page_size` |
| GET | `/api/v1/compensation-pool` | — | `page`、`page_size`、`cursor`：已结算场次的补偿池批次（含结算策略与冲正净额），以及两个世界共用补偿池的当前余额 `balance` 与更新时间 `updated_at` |
| GET | `/api/v1/compensation-pool/{auction_id}/movements` | — | `page`、`page_size`：单场补偿账本流水。带拍品的流水包含累计领先时长 `leader_held_nanos`，为非负 `i64` 纳秒数，可能超过 JavaScript 安全整数上限。浏览器页面不读取这条路由 |
| GET | `/api/v1/compensation-pool/{auction_id}/lots` | — | `page`、`page_size`：单场已售 lot 的逐件结算明细（成交价、比例、税收、折扣需求、补偿、实付/所得、买家 `buyer_name` 与卖家 `seller_name`，取名口径同成交历史）与成交撤销冲正。只用于展示的累计领先时长 `leader_held_nanos` 为非负 `i64` 纳秒数，可能超过 JavaScript 安全整数上限，页面按近似时长展示 |
| GET | `/api/v1/auctions` | — | `world`、`status`、`page`、`page_size`、`cursor` |
| GET | `/api/v2/auctions` | — | 同上，另含每场的论坛主题地址。两版的 `sold_amount` 都是本场售出件成交价合计（与成交历史同口径），不含税费与补偿；税费与补偿在 `/api/v1/compensation-pool/{auction_id}/lots` 逐件公开 |
| GET | `/api/v1/auctions/current` | — | `world`、`include`：当前（预览/进行中）场次。`include` 可选且只接受 `proxy_default_mode`：条目追加 `proxy_default_mode`（`fast`\|`slow`），即该场冻结策略的代理默认模式，Public 代理新建表单以它为初始选项（Final 阶段不能新建 Slow 时为 Fast），代理授权接口仍要求显式 `mode`。不带 `include` 时保持原字段集合，已打开的旧页面照常解码（兼容规则见[crates/auction-contracts/README.md#变更规则](../../crates/auction-contracts/README.md#变更规则)）；其他取值或重复出现为 400 `invalid_query`。无论是否带 `include`，冻结策略缺少该值或取值不在闭集内时整条读取失败关闭 |
| GET | `/api/v1/auctions/{auction_id}/summary` | — | [已结算场次摘要](#已结算场次摘要)，按场次 ID 读取 |
| GET | `/api/v1/auctions/{auction_id}/lots` | — | `category`、`equipment_group`（rare/fusion）、`max_level`、`include_unleveled`、`page`、`page_size`、`fields`。`category` 可选，接受一个或用英文逗号分隔的多个公开分类键（`one`、`two`、`sta`、`shd`、`clo`、`lig`、`hea`）；服务端按该闭集顺序规范化，参数顺序不影响结果，列表沿用既有 lot 排序，筛选分页始终由服务端完成，单分类写法及不传分类的既有行为与响应不变。空项（空串、首尾或连续逗号）、未知键（含 `all`）、重复键与重复参数均为 400 `invalid_query`。`category_counts` 始终为各分类计数加 `all`，`total` 为所选分类计数之和（未选分类时为 `all`）；传入 `category` 时返回行只属于所选集合，省略该参数时返回全部符合其他条件的行。`fields` 可选且只接受 `summary`：正式（live）行省略 `equipment.stats` 与 `equipment.info_summary`，`primary_attribute_initials`、`avg_roll` 与完整游戏链接照常返回，属性明细由 lot 详情提供；预览行不变。不带 `fields` 时保持原字段集合；其他取值或重复出现为 400 `invalid_query`。两种投影的 URL 不同，ETag 与缓存条目各自独立 |
| GET | `/api/v1/lots/{lot_id}` | — | lot 详情（装备、价格、截止与领先状态；完整竞价历史另读 bid-log） |
| GET | `/api/v1/auctions/{auction_id}/bid-log` | — | `world`、`lot`、`page`、`page_size`、`cursor`、`include`。`include` 可选且只接受 `defeated_proxy`：代理对代理竞争中胜者的那条代理出价追加 `defeated_proxy`（`bidder_name`、`maximum_amount`），即被它排位击败的授权，快慢模式一样且不公开模式；Public 页面把它按一次代理出价排在该出价之前，不计入 `total` 与分页。被普通出价击败的代理没有此字段。不带 `include` 时保持原字段集合，已打开的旧页面照常解码；其他取值或重复出现为 400 `invalid_query` |
| GET | `/api/v1/auctions/{auction_id}/fulfillment` | — | `world`、`lot`、`page`、`page_size`：已结算场次逐件的履约进度，见下文[履约进度](#履约进度)。`lot` 与竞价日志同口径（规范 UUID 精确匹配，或不超过 32 位字母数字的 lot 代码大小写不敏感包含匹配）；`page_size` 默认 50、上限 100，超出与未知或重复参数为 400 `invalid_query`；场次不存在、未结算、不可见或与 `world` 不符为 404；能解释但不足以判定的事实返回合法状态 `unknown`；读端口未注入，或事实含闭集外原值、重复或自相矛盾时为 503 `storage_unavailable`。成功响应为 `no-cache` |
| GET | `/api/v1/price-history` | — | `name`、`world`、`from`、`to`、`min_price`、`max_price`、`buyer`、`seller`、`sort`、`page`、`page_size`、`cursor` |
| GET | `/api/v1/registration-info` | — | 登录页注册说明用的 Bot 名单（`bot_players` 投影） |
| GET | `/api/v1/forum/sync-status` | — | 论坛同步开关与摘要 |
| GET | `/api/v1/auctions/{auction_id}/forum` | — | 该场论坛主题的公开镜像 |
| GET, HEAD | `/api/v1/auctions/{auction_id}/countdown/{timer}` | — | 论坛帖内嵌的倒计时 SVG 图片 |

补偿池的单场流水与逐件结算编号页在超出末页时返回空列表，保留同一快照的场次摘要和总数。

成交历史的 `from`、`to` 按 UTC 日历日解释，两端日期都包含在内，与页面以 UTC+8 显示成交时间的口径不同。成交历史编号页的统计覆盖全部匹配记录。没有匹配时 `rows` 为空，`total`、`stats.count`、`stats.min`、`stats.max` 和 `stats.median` 均为 `0`，省略 `stats.median_exact`。页码超出末页时 `rows` 为空，仍返回匹配集合的总数与统计。

### 已结算场次摘要

成功响应为 `200 ok`，`data` 固定含 `id`（规范小写 UUID 字符串）、`world`（目录的 `world_id`）、`sequence`（整数）及 `effective_end_at`（与目录一致的 RFC 3339 UTC 字符串）。有效结束时刻取状态为 `live`、`sold` 或 `unsold` 的 lot 中最晚的有效结束时刻，无值时固定返回 `null`。停用世界中的已结算场次仍可读。

成功响应走[已结算缓存档](#缓存头)，带内容 ETag，`If-None-Match` 命中返回空正文的 304。场次不存在、不可见或尚未结算均为 `404 not_found`，浏览器与 CDN 均收到 `no-store`。路径段解码为字符串后不符合规范 UUID 要求时返回 `400 invalid_auction_id`。百分号解码后为非法 UTF-8（如 `%FF`）或请求带非空查询串时返回 `400 invalid_query`。存储端口未装配或读取失败返回 `503 storage_unavailable`。

### 履约进度

`GET /api/v1/auctions/{auction_id}/fulfillment` 返回 `{auction: {id, world, number}, lots: [...], page, page_size, total}`，字段闭集首发锁定。只覆盖已结算场次（可见性与竞价日志一致，停用世界的已结算场次仍可读），只列成交与流拍 lot，撤拍 lot 不出现；按 lot 顺序排列。每件 lot 固定给出 `lot_id`、`lot_number`（类别内编号）、`equipment_name`、`equipment_category`、`seller_name`（投稿卖家名，没有投稿记录为 `—`）与 `status`；`buyer_name`（买家当前用户名）与 `final_price` 只在成交 lot 成对出现；`payment_deadline_at`（当前付款期限，RFC 3339 UTC 秒精度，COD 重寄时重新起算）只随 `awaiting_payment`、`payment_overdue`、`cod_resent_awaiting_payment` 出现，已判定付款违约的记录（`payment_defaulted`）不输出；`cod_return_count` 与 `cod_return_limit`（该成交冻结的 COD 退回上限）只在发生过 COD 退回时成对出现，已判定付款违约的记录不输出（其计数含 Bot 召回的那一次，不是买家退回次数）。响应不含邮件、投递、履约或命令标识，不含阻断码、失败码、Bot 身份与代理模式。成功响应为 `no-cache`：浏览器与 CDN 可以保存，但每次使用前都向源站再验证，未变化时只回 304；Public 页面每次读取可复用 15 秒内的本地缓存，页面另由实时事件和定时轮询刷新（15 秒不是页面状态的新鲜度上限）；读取失败而展示旧结果时会标明显示的是哪个时间点的结果。

`status` 闭集如下，判定在应用层按固定顺序进行，首个命中生效：缺结算明细 → 流拍寄回 → 装备损失 → 成交撤销 → 退件 → 付款 → 异世界交付 → 卖家货款。每项义务先归为待寄出、已寄出待领取、已完成或处理中（失败或待人工核对）；付款是否完成只看付款义务的履约，逾期只看付款期限（恰好等于读取时刻即逾期，没有恢复记录的历史成交不判逾期）；恢复记录的阻断只在成交撤销与退件阶段显示为处理中，付款提醒失败不影响付款状态。付款相关状态只表达系统是否已确认收款（付款义务是否收口），不断言买家是否付款。两类无法正常判定的情况分开处理：缺结算明细、缺必需的义务或重挂/退款阶段缺撤销结论等能解释但不足以判定的事实，给出合法状态 `unknown`，整页照常 200；义务种类、业务状态、履约或投递状态、恢复阶段或撤销结论、lot 状态、场次世界等原值不在闭集内，同种义务重复，或成交事实自相矛盾时，整页 503，不猜成相邻的正常阶段。业务流程见[docs/guide/settlement.md](../guide/settlement.md)。

| `status` | 含义 |
| --- | --- |
| `unsold_return_pending` / `unsold_return_sent` / `unsold_returned` / `unsold_return_on_hold` | 流拍：待寄回卖家 / 已寄回待卖家领取 / 卖家已取回 / 寄回处理中 |
| `payment_mail_pending` | 已成交，付款邮件（COD）尚未寄出 |
| `awaiting_payment` / `payment_overdue` | COD 已寄出、尚未确认收款 / 付款期限已过、仍未确认收款 |
| `payment_defaulted` | 逾期提醒后宽限期（24 小时）内仍未付款，已判定违约，系统正在收回付款邮件，成交即将撤销；出现在已违约且付款仍未成立（`payment_overdue` 阶段）以及违约后的 `reclaiming` 阶段（阻断时仍显示 `returned_on_hold` 等处理中状态）；成交撤销后沿用 `voided_*` |
| `payment_on_hold` | 付款邮件处理中：投递失败或待人工核对，或期限已过仍没有寄出证明 |
| `returned_by_buyer` / `returned_on_hold` | COD 被买家退回、退件处理中（主世界回收装备，异世界的载体只含 Credits）/ 退件核对中 |
| `cod_resend_pending` / `cod_resent_awaiting_payment` | COD 被退回后待重新寄出 / 已重新寄出、尚未确认收款 |
| `cod_return_limit_reached` | 主世界 COD 退回次数达到上限，成交即将撤销 |
| `handoff_pending` / `handoff_sent` / `handoff_on_hold` / `handoff_returned_by_buyer` | 异世界已付款：装备待交付 / 已寄出待买家领取 / 交付处理中 / 交付的装备被买家退回 |
| `payout_pending` / `payout_sent` / `payout_on_hold` | 货款待发给卖家 / 已寄出待卖家领取 / 发放处理中 |
| `completed` | 卖家已领取货款，流程完成 |
| `equipment_lost` | 装备在寄出前损失，已人工处置（不表示买家已获补偿） |
| `voided_return_pending` / `voided_return_sent` / `voided_returned` | COD 退回达上限后成交撤销：装备待寄回卖家 / 已寄回待卖家领取 / 卖家已取回 |
| `voided_refund_pending` | 成交已撤销（异世界装备已追回），待退款给买家 |
| `voided_relist_pending` / `voided_relisted` / `voided_relist_unavailable` | 成交已撤销：等待重新上架 / 已重新上架 / 旧赛季装备不再上架 |
| `voided_on_hold` | 成交已撤销，后续寄回、退款或重挂处理中 |
| `unknown` | 事实不足以判定（如缺结算明细、缺必需义务，或重挂/退款阶段缺撤销结论） |

### 会话与账户

| 方法 | 路径 | 会话 | 说明 |
| --- | --- | --- | --- |
| GET | `/api/v1/session` | — | 当前会话；未登录仍返回 200 / `ok`，`data: null`；不写 Cookie；不计入写入限流账本，带令牌却认证失败时计入会话失败账本（见 429 行） |
| POST | `/api/v1/session` | — | `{"key": "<登录 key>"}` 登录，成功后下发 HttpOnly Cookie；满额时在同一事务与用户行锁内注销最久未活动的有效会话，不返回 409 `session_limit` |
| PUT | `/api/v1/session` | ✓ | 空请求体，无查询参数；将当前服务端会话截止同步到浏览器 Cookie，不延长数据库截止 |
| DELETE | `/api/v1/session` | ✓ | 退出并撤销会话 |
| GET / PUT | `/api/v1/me/session-preference` | ✓ | 登录时长偏好：`{"command_id","duration_seconds"(null 为永久),"expected_version"}` |
| GET | `/api/v1/me/bids` | ✓ | `page`、`page_size`、`bid_page`、`proxy_page`：本人出价与代理。出价、代理及两者总数按同一范围统计：live、final、settling 与 settled 场次的公开 lot，结算进行中照常显示；世界停用后只保留已结算场次。竞价日志（bid-log）不含 settling 场次 |
| GET | `/api/v1/me/lot-watches` | ✓ | `auction_id`：本人在该场的标记集合 |
| GET / PUT | `/api/v1/me/lot-watch-preference` | ✓ | 提醒渠道偏好：`{"command_id","channel":"none"\|"mm"\|"pm"\|"both","expected_version"}`。MM 与 PM 各自独立：`both` 表示同一被超事件在两个渠道各发一条，`none` 表示标记只作收藏、不产生提醒；闭集之外返回 422 `invalid_watch_preference`。响应含 `pm_available`，启用 PM（`pm` 或 `both`）但论坛未启用或未绑定时保存返回 422 `pm_channel_unavailable` |
| PUT | `/api/v1/lots/{lot_id}/watch` | ✓ | 标记/取消标记：`{"command_id","watched","channel":"mm","expected_version"}`；`channel` 只是兼容占位，实际提醒渠道由账号偏好决定 |

写请求可附带 `x-auction-expected-user-id` 头：与当前 Cookie 身份不一致时拒绝，防止旧标签页在切换账号后误操作。

### 用户反馈

玩家提交实际使用中的问题与建议，规则见[docs/business-rules.md#用户反馈](../business-rules.md#用户反馈)。会话可选：带会话 Cookie 或 `x-auction-expected-user-id` 头的请求必须认证成功，失效会话返回 401，不降级为访客提交。

| 方法 | 路径 | 会话 | 说明 |
| --- | --- | --- | --- |
| GET | `/api/v1/feedback/policy` | — | 受理说明：`anonymous_enabled`（本部署是否接受未登录访客，取自 `[http_security] anonymous_feedback_enabled`）、`max_body_chars`（2000）、`max_guest_name_bytes`（64）。无查询参数；使用[缓存头](#缓存头)的低频档，开关在重启后生效，页面看到的说明最多旧约一小时，是否受理始终以 POST 的判定为准 |
| POST | `/api/v1/feedback` | 可选 | `{"command_id","category":"problem"\|"suggestion","body","guest_name"?}`，请求体上限 32 KiB，无查询参数。已登录时提交者取自会话，不得携带 `guest_name`；未登录时只有部署开放访客提交才受理，`guest_name` 是访客自填、未经核实的单行称呼。受理返回 201 `created` 与 `{"feedback_id","created_at"}`；同一 `command_id` 原样重试返回同一份回执，不追加事实、不占任何额度 |

正文 1–2000 个字符（Unicode 标量值），换行只接受 `\n`，不含其他控制字符与 U+2028/U+2029，无首尾空白；称呼是不超过 64 个 UTF-8 字节的规范单行文本。服务端不修剪、不替换输入，不满足时失败关闭；Public 页面在发送前把 `\r\n` 与制表符规整为换行与空格并去掉首尾空白。

| HTTP | code | 场景 |
| --- | --- | --- |
| 400 | `invalid_json`、`invalid_command_id`、`invalid_query` | 正文不是合法 JSON 或含未知字段；`command_id` 不是 UUID；带了查询参数 |
| 401 | `unauthenticated` | 未登录且本部署未开放访客提交（在读取正文前返回，不计入会话失败账本）；或出示的会话无效 |
| 409 | `command_conflict` | 同一 `command_id` 携带不同请求（换账号、换称呼、换类别或换正文） |
| 422 | `invalid_feedback` | 类别不在闭集；正文或称呼不满足上述约束；已登录请求携带 `guest_name` |
| 429 | `rate_limited`、`feedback_rate_limited`（均带 `Retry-After`） | `rate_limited`：写请求限流，或访客每来源每小时 5 条新命令的额度（独立内存账本，IPv6 按 /64，按可信代理解析的来源计数）。`feedback_rate_limited`：持久额度，按数据库时刻的一小时滑动窗口计数——单个账号 10 条、全部访客合计 60 条 |
| 503 | `outcome_unknown`、`storage_unavailable` | `outcome_unknown`：提交回执丢失，事实可能已落库，只能以原 `command_id` 与原请求体重试；`storage_unavailable`：未配置数据库或存储暂不可用 |

Public 页面把任何 5xx、无法解码的响应与网络失败都按结果未知处理：锁定表单，只允许原样重试原命令，或由玩家显式放弃后换新 `command_id`。

### 竞价与代理

| 方法 | 路径 | 会话 | 请求体 |
| --- | --- | --- | --- |
| POST | `/api/v1/lots/{lot_id}/bids` | ✓ | `{"command_id","amount"}` |
| GET | `/api/v1/lots/{lot_id}/proxy-authorizations/mine` | ✓ | 本人在该 lot 的代理与可执行能力 |
| POST | `/api/v1/lots/{lot_id}/proxy-authorizations` | ✓ | `{"command_id","maximum_amount","mode":"fast"\|"slow"}` |
| POST | `/api/v1/lots/{lot_id}/proxy-authorizations/{authorization_id}/lower` | ✓ | `{"command_id","maximum_amount"}` |

竞价请求与响应字段保持不变。新建场次中，普通出价和新建代理的上限必须达到 `next_bid`；自动代理反击取当时 `next_bid` 与授权上限中的较小值，并且必须严格高于当前价，否则授权耗尽，合法的普通出价仍成功。等待中的代理降额能力仍受完整下一口约束，原上限已低于下一口时不能再降额。既有场次继续冻结的原策略，见[docs/business-rules.md#代理竞价](../business-rules.md#代理竞价)。

竞价相关的业务错误（均为 409，除注明外）：

| code | 含义 |
| --- | --- |
| `bid_too_low` | 低于当前最低可出价 |
| `already_leading` | 已经领先，不能对自己加价 |
| `active_proxy_exists` | 已有生效代理，不能再普通出价或新建代理 |
| `auction_not_open` | 拍卖不在可竞价状态或已过截止 |
| `bidder_ineligible`（403） | 账号无竞价资格（如被拉黑） |
| `proxy_disabled` | 本场未启用代理 |
| `proxy_slow_final` | Final 阶段不能新建 Slow 代理 |
| `proxy_outbid_limit` | 本 lot 设置代理的次数已达上限 |
| `proxy_reentry_maximum_not_higher` | 重新设置的上限必须高于上一份 |
| `proxy_maximum_not_lower` / `proxy_maximum_below_binding` | 下调必须严格降低，且不低于当前约束价 |
| `proxy_authorization_not_active` | 代理已不在生效状态 |
| `invalid_amount` / `invalid_maximum_amount`（400） | 普通出价 / 代理上限非正数；正数但不满足领域金额范围或 1000 网格的输入沿用 v1 的 `503 temporarily_unavailable` |

### 实时

| 方法 | 路径 | 会话 | 说明 |
| --- | --- | --- | --- |
| GET | `/api/v1/events` | — | `auction_id`（必填）、`after`、`page_size`（1–200，默认 100）：单场持久化事件回放 |
| GET（Upgrade）/ CONNECT | `/api/v1/ws` | ✓ | `auction_id`（必填）与可选 `independent_build=1`（Solid 页面能力声明）：单场 WebSocket 推送 |

协议细节见[docs/contracts/realtime.md](realtime.md)。

## Admin API

除 `POST /api/v1/admin/session` 外全部需要 Admin 会话 Cookie `auction_admin_session` 与 CSRF Cookie `auction_admin_csrf`。已认证的 GET 只校验会话。写请求按限流、Origin、CSRF、会话的顺序检查，在 `x-csrf-token` 头回传与 CSRF Cookie 相同的 token，通过后更新空闲截止，最多到绝对截止。全部业务响应 `no-store`。

登录和会话读取的缺省 `data` 保留 `authenticated: true`、`actor`、`csrf_token`、`expires_at`、`absolute_expires_at` 五个已发布的字段。请求 `include=server_time` 时只追加 `server_time`，活动续期始终包含该字段。时刻均为 UTC RFC 3339 微秒格式，`server_time` 是生成本次响应时的服务端时刻。新页面显式请求该投影并据此计算剩余时长，旧页面可继续解码缺省投影。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET / POST / DELETE | `/api/v1/admin/session` | 读取会话 / Basic 认证登录（actor:secret）/ 退出。GET 和 POST 接受可选的 `include=server_time`，其他取值、重复参数或未知查询键返回 400 `invalid_query` |
| POST | `/api/v1/admin/session/activity` | 上报人工活动并续期。空请求体，无需 `Content-Type`，使用 Admin 写入限流，成功时返回带 `server_time` 的会话 DTO。无需 `command_id`，不追加审计 |
| GET | `/api/v1/admin/dashboard` | 仪表盘聚合快照（健康、Worker、进程、邮件、外部账号、realtime、凭据、投递、履约、恢复、告警、资产对账）。查询参数只有可选的 `include`，且只接受 `collection_wait`：其他取值（含空值、大小写不同与逗号列表）为 400 `invalid_query`（附加字段无效），重复出现或其他查询键为 400 `invalid_query`（查询参数无效）。不带 `include` 时保持已发布的字段集合与口径，已打开的旧页面照常解码（兼容规则见[crates/auction-contracts/README.md#变更规则](../../crates/auction-contracts/README.md#变更规则)）：履约分区含可推进积压（`pending`）、受阻、失败、人工核对、等待买家付款与等待前置分类，已寄出、只等收件人领取的 Send 义务仍计入 `pending` 与 `oldest_backlog_age_seconds` 并参与分区降级，不评估长期未领取；`reconciliation` 分区各 world 只含缺失件数 `custody_missing_count` 与待付缺口 `solvency_shortfall_credits`。带 `include=collection_wait`（Admin 页面始终携带）时：履约分区按等待领取口径，已寄出的 Send 义务不计入 `pending`、积压年龄与 `fulfillment_backlog`，单列“等待领取”分组——总等待数 `awaiting_collection`、其中最近一次 Sent 读取失败的 `awaiting_collection_unreadable`、按投递完成时刻计的 `oldest_awaiting_collection_age_seconds`、按 Admin 生效的告警策略阈值计的超期件数 `collection_overdue_count`（大于 0 时分区降级，与 `fulfillment_collection_overdue` 告警同一计数），以及与之同一只读快照的长期未领取清单 `collection_overdue_items`：只列寄出时长达到阈值的等待领取，寄出最早优先，最多 20 条，每项含 `obligation_id`、`obligation_kind`（`seller_payout`/`buyer_refund`/`unsold_return`/`withdrawn_return`/`winner_equipment_handoff`）、场次 `world` 与 `auction_sequence`、`lot_number`（分类内编号，与 `equipment_category` 组成拍品代码）、`equipment_category`、`equipment_name`、收件人 `recipient`、寄出时刻 `sent_at`、已等待秒数 `age_seconds` 与 `last_read_failed`（最近一次 Sent 读取失败；`false` 只表示没有记录读取失败）；没有告警策略时不评估超期，计数为 0、清单为空；COD/载体付款仍按等待买家付款口径；原投递本轮的系统退件已被恢复流程消费（交付被退回、恢复记录当前退件指向已消费的本义务退件，常见于 Take 已完成、Admin 尚未确认 `equipment_recovered`）的义务不计入等待领取、超期件数与清单，也不回落 `pending`，由恢复流程承担；`reconciliation` 分区各 world 追加只展示、不参与降级的在途装备件数 `custody_in_transit_count` 与在途货款/退款笔数和金额 `solvency_in_transit_count`/`solvency_in_transit_credits`。回滚到不认识该参数的服务端后，新页面这次读取为 400 `invalid_query`，按构建号提示刷新后恢复。两种投影共有：审计失败计数汇总 Public、Admin 与 Worker 的有效心跳，`missing_services` 标记缺测角色；凭据分区的活跃数是数据库记录，`restart_required` 为 `true` 表示 Worker 待重启，为 `null` 表示无法确认。`realtime.failure.oldest_at` 是未解决失败的最早发生时刻，无未解决失败时为 `null`。告警分区含 Webhook 待重试/发送中/失败/人工核对计数；对账报告缺失，或无差异但任一报告年龄达到 24 小时（与 `ReconciliationStale` 告警同一阈值）时，`reconciliation` 为 `unknown`（后者 `error_code` 为 `reconciliation_report_stale`）；`external_accounts` 分区只在 Worker control 快照不可用时为 `unknown`，否则含忙碌时长、请求门等待、维护轮次与论坛状态，并嵌套 `pollers`/`credentials` 投影（各自带 `available\|unavailable`），缺失的投影不冒充空列表；Admin 页面默认每 30 秒自动轮询（`poll=0` 关闭，10/30/60 秒可选） |
| GET | `/api/v1/admin/alerts` | 告警台列表（`status` 为 `active`、`resolved` 或 `all`，默认 `active`；`source`；`page`、`page_size` ≤100）。`total` 只计所选状态，`active_total`/`resolved_total` 是不随状态筛选变化的两类计数。缺省投影返回来源、范围、首次/最近时间、计数、确认/静默投影与处置手册锚点 `runbook_anchor`。`include=incident_generation` 追加事件代数，详见[告警处置](#告警处置) |
| GET | `/api/v1/admin/alerts/webhooks` | 最近 webhook 投递安全投影（`limit` 1–100，默认 50）。返回状态、kind/source/scope、尝试次数、下次尝试/发送/完成时间与失败码。`manual_reconcile` 条目在发送租约到期后保留 `sending_at`，显式记录未知结果时该字段为 `null`。两种情况均返回 `completed_at` 与 `failure_code: "outcome_unknown"`，且 `next_attempt_at` 为 `null`。响应不含冻结 JSON、收件人或凭据 |
| POST | `/api/v1/admin/alerts/{alert_id}/acknowledge` | 确认告警并追加操作者事实，详见[告警处置](#告警处置) |
| POST | `/api/v1/admin/alerts/{alert_id}/silence` | 在 `silence_seconds`（60–604800）内抑制重复通知，详见[告警处置](#告警处置) |
| GET | `/api/v1/admin/feedback` | 反馈台列表（`status` 为 `open`、`handled` 或 `all`，默认 `open`；`page`、`page_size` ≤100，默认 50，偏移上限 100000），按受理时间从新到旧，详见[反馈台](#反馈台) |
| POST | `/api/v1/admin/feedback/{feedback_id}/disposition` | 把一条反馈标记为已处理或不采纳并留内部备注；只追加、不可撤销，详见[反馈台](#反馈台) |
| GET | `/api/v1/admin/pending-counts` | 导航待办数：`delivery_manual_reconcile`（不含运维告警投递与结算退件 Take 投递 `settlement_return_action`，后者归所属案件，计入 `settlement_returns`）、`recovery_confirmation`（reclaiming、无阻断、已取得收回投递的取回证明、恰好一个候选结果；需要拉黑的确认须已完成拉黑——main `reclaimed` 始终需要，isekai `cancelled` 只在退回次数达到冻结上限时需要）、`active_alerts`。查询参数只有可选的 `include`，且只接受 `settlement_returns` 与 `settlement_returns,feedback` 两个精确取值：前者追加未结案结算退件案件数 `settlement_returns`（`closed_at` 为空的案件，含隔离、待重新核验与 Take 结果未知，与三类退件告警合计同一口径，不要求存在义务）；后者在此之上再追加未处置的用户反馈数 `feedback_open`（尚无处置事实的反馈，与[反馈台](#反馈台)的 `open_total` 同一口径），Admin 页面始终携带后者。不带 `include` 时保持已发布的三字段集合，只带 `settlement_returns` 时保持已发布的四字段集合，已打开的旧页面照常解码。其他取值（含空值、大小写不同、单独的 `feedback`、调换顺序与其他逗号列表）为 400 `invalid_query`（附加字段无效），重复出现或其他查询键为 400 `invalid_query`（告警查询参数无效）；回滚到不认识该参数的服务端后，新页面的导航待办数这次读取失败、不显示徽标，按构建号提示刷新后恢复 |
| GET | `/api/v1/admin/worlds` | 业务世界及启用状态 |
| PATCH | `/api/v1/admin/worlds/{world_id}` | 启用/停用业务世界（即时生效） |
| GET / POST | `/api/v1/admin/auctions` | 场次列表（`world_id`、`status`、`page`、`page_size`）/ 新建场次。新建的 `auction_id` 须为规范小写、RFC 4122 变体的 v1–v5 UUID，`sequence` 须为 1–9,007,199,254,740,991；不合规为 `400 invalid_auction_command` |
| PATCH | `/api/v1/admin/auctions/{auction_id}/schedule` | 修改排期 |
| POST | `/api/v1/admin/auctions/{auction_id}/preview` | 进入预览 |
| POST | `/api/v1/admin/auctions/{auction_id}/open` | 开拍 |
| POST | `/api/v1/admin/auctions/{auction_id}/final-phase` | 进入 Final 阶段 |
| POST | `/api/v1/admin/auctions/{auction_id}/early-settlement` | 提前结算 |
| POST | `/api/v1/admin/auctions/{auction_id}/cancel` | 取消（仅开拍前） |
| GET | `/api/v1/admin/auctions/{auction_id}/lots` | lot 列表（`page`、`page_size`）；响应头 `x-auction-capability-manual-intake` 声明手工录入是否可用 |
| PATCH | `/api/v1/admin/lots/{lot_id}` | 草稿 lot：`withdraw` 撤下或 `set_start_price` 修改起拍价。新起拍价须为 1–1,000,000,000 Credits；超界为 `400 invalid_lot_command` |
| GET | `/api/v1/admin/lots/{lot_id}/proxy-events` | 代理事件历史（`page`、`page_size`、`cursor`） |
| POST | `/api/v1/admin/worlds/{world_id}/auction-intake/items` | 手工录入装备到该世界当前接收投稿的 Draft 或 Preview 场次。起拍价须为 1–1,000,000,000 Credits；超界为 `400 invalid_auction_intake`。无接收目标或尚未到冻结的最早收件时刻时返回 `409 auction_intake_unavailable`；`source_kind=url` 的装备页面由 Worker control 代为读取，Worker 不可用或装备页暂时读不到（Bot 战斗中、远端限流、同账号忙碌窗口）时返回 `503 equipment_source_unavailable`，外部访问暂停时返回 `409 external_access_paused`；目标场次状态不允许当前写入（含唯一键冲突）时返回 `409 invalid_auction_state` |
| GET | `/api/v1/admin/forum/sync-status` | 论坛同步状态 |
| GET | `/api/v1/admin/auctions/{auction_id}/forum` | 该场论坛主题与诊断的本地安全投影；刷新不请求论坛，也不触发或授权重写 |
| GET | `/api/v1/admin/auctions/{auction_id}/settlement-report` | 结算报告。逐件明细中只用于展示的累计领先时长 `leader_held_nanos` 为非负 `i64` 纳秒数，可能超过 JavaScript 安全整数上限，页面按近似时长展示 |
| GET | `/api/v1/admin/auctions/{auction_id}/recovery-report` | 恢复报告，含 `payment_deadline_at`、`blocking_code` 与 `allowed_commands`（与确认事务共用同一准入：isekai `cancelled` 在买家自行退回且次数未达冻结上限时不要求拉黑，付款违约时同样要求拉黑已完成）；动作 `kind` 闭集新增 `payment_recall`（付款违约后的召回，字段集合不变）；旧赛季装备的永久重列阻断对外映射为 `recovery_relist_unavailable`，Worker 自动重寄或退回卖家时退件不能逐一归属到原 COD 的发送而写下的阻断对外映射为 `recovery_evidence_mismatch`。查询参数只有可选的 `include=send_attribution`（现行页面总是携带）：此时等待确认或自动推进的 `reclaiming` 记录在发送归属不成立时多输出 `send_attribution_blocker`（闭集 `return_not_current`、`send_in_flight`、`sends_exceed_returns`、`send_without_sent_mid`、`send_records_incomplete`、`send_after_return`，与确认、Worker 推进同一判定，口径见[docs/contracts/database.md](database.md#结算资金恢复与投递)），归属成立时不输出该键；缺省响应保持已发布的字段集合。`include` 的其他取值、重复出现或其他键为 `400 invalid_query`（恢复报告查询参数无效）；回滚到不认识该参数的服务端后新页面的这次读取被拒绝，按构建号提示刷新后恢复 |
| GET | `/api/v1/admin/settlement-catalog` | 已结算场次目录（`world_id`、`sequence`、`page`、`page_size`） |
| POST | `/api/v1/admin/recoveries/{recovery_id}/confirm` | 人工确认恢复动作（带期望版本与原因）。已消费的系统退件不能把原付款（收回/取消）或原交付（装备收回）每一次可能已到达远端的发送逐一归属时返回 `409 recovery_send_unattributed`：退件之前有多次可能外达的发送（同一分钟或时钟偏差下都早于截止）、或当前退件之后又有发送且没有完整的 Sent 远端 MID 可以一一归属，确认整体回滚、什么都不改，具体原因见恢复报告的 `send_attribution_blocker`；原付款投递在退件之前被重新排队、因恢复接管而停在待发（当前 fence 从未进入发送围栏）时不阻挡确认，确认事务把它终结为 `failed/recovery_superseded`；判定口径见[docs/contracts/database.md](database.md#结算资金恢复与投递) |
| GET | `/api/v1/admin/settlement-returns` | 结算退件案件分页列表（`page`、`page_size` ≤200 缺省 50、行偏移 ≤10000；精确筛选 `status`、`match_state`、`obligation_kind`、`world`、`open_only=true\|false`、`received_from`/`received_to`（RFC 3339，含端点）与 `reference`（案件、义务或原派发投递的规范 UUID））。以案件为主表，`untrusted`/`unbound` 隔离记录与未知义务照常列出，按收件时刻倒序；任一参数为空、不在闭集、越界、重复或未登记时整页 400 `invalid_query`。每行是安全摘要：案件 ID `return_id`（即退件入站邮件 ID）与 `case_version`、状态、证据分类 `match_state` 与原因码 `reason_code`、世界与远端 MID、可空的义务/种类/场次/lot/原派发投递与派发编号、原派发冻结收件人、Credits/COD/附件数、处理计划 `plan`、建案时冻结的补寄上限 `resend_limit` 与该义务已用补寄次数 `resends_used`、资产位置 `asset_location`、建立/更新/结案时刻；不含正文、发件人原文或装备 key |
| GET | `/api/v1/admin/settlement-returns/{return_id}` | 案件详情：摘要、只追加的处理事件（版本、种类、时刻、操作者与命令 ID，以及只含分类、原因码、派发编号、投递 ID、失败码等的安全细节对象）、原义务的派发链（编号、投递、投递状态、寄出/完成时刻、授权补寄的案件；首寄与由资金占用释放授权的补寄没有授权案件，该字段为 `null`，释放事实见[docs/contracts/database.md#结算资金恢复与投递](database.md#结算资金恢复与投递)的 `settlement_unsent_releases`）、本案持久 Take（执行状态、Take 投递与状态、失败码、领回证明时刻）、本案授权的补寄派发编号、代管责任（原权利人、Credits 与装备 EID，只在代管时出现）、`allowed_actions` 与 `blockers`（每个动作恰好出现在其中一处；阻断原因闭集为 `untrusted`、`unbound`、`assets_mismatch`、`state_conflict`、`resend_limit`、`obligation_ineligible`、`proof_required`、`send_unresolved`、`observation_required`），以及 `recheck_unavailable`（案件待重新核验、但没有 Worker 声明能只读读取该世界的 MoogleMail 时为 `true`，表示核验能力不可用、案件保持待核验；其他状态恒为 `false`。可用的口径：有效期内的非停止 Worker 心跳在 `settlement_return_recheck_worlds` 中声明该世界；或者最近一次 Worker 心跳未处于停止中、声明该世界且过期不超过该心跳自身的一个 TTL（Worker 为 30 秒）——崩溃重启或偶发发布失败的空窗内不显示不可用。最近一次心跳为 `stopping`、不再声明该世界或已超出宽限窗口时为 `true`），以及 `take_unavailable`（案件待领回、Take 尚未开始执行（动作未激活，或 Take 投递仍待领取），但没有 Worker 能以持久数据库凭据身份执行该世界的 Take 时为 `true`：只配置 Cookie 或未启用邮件的 Worker 不激活、不领取结算退件 Take，案件停在待领回，数据库凭据在运行中失效后同样如此；能力口径与上一项相同，只是心跳详情的键为 `settlement_return_take_worlds`，Worker 每次发布心跳时按当前凭据重新声明；其他状态恒为 `false`）。`take_unknown_reason` 只在案件为 `take_unknown` 时给出具体原因闭集（`assets_claimable`、`assets_unclaimable`、`assets_changed`、`mail_missing`、`receipt_unproven`、`session_changed`、`take_unverifiable`、`disposition_conflict`、`awaiting_observation`），其他状态为 null；前五项是邮箱维护在原 Take 会话中的持久观察，后四项由持久事实推出。以上只读快照都不授予动作，命令事务仍锁内复核。路径 ID 不是规范小写 UUID 为 400 `invalid_settlement_return_id`，不存在为 404 `settlement_return_not_found`；持久化结果损坏为 500 `internal_error` |
| POST | `/api/v1/admin/settlement-returns/{return_id}/recheck` | 未绑定（`unbound`）隔离案件提交只读重新核验：请求 `command_id`、`expected_version`；案件转 `recheck_pending`，由 Worker 只读读取 Bot 收件箱中的原退件，重新满足系统来源、资产与唯一原派发绑定时改绑为待决定，否则保持隔离；Admin 进程不直连游戏 |
| POST | `/api/v1/admin/settlement-returns/{return_id}/handle` | 处理动作：请求 `command_id`、`expected_version` 与 `action`——`reclaim_and_resend`（领回并补寄）、`reclaim_and_hold`（领回后代管）、`resend_from_custody`（从代管补寄）、`close_inbox`（留箱结案）、`acknowledge`（隔离记录标记已核对）、`retry_take`（Take 结果未知且当前 fence 上最近一次观察为 `assets_claimable` 时再次领回同一 Take）；`recheck` 只走上一条路由。资产、金额与收件人只取服务端冻结事实，补寄只寄原冻结收件人；领回只在本地提交持久 Take，外部 Take 由 Worker 执行；`retry_take` 只重新排队同一 Take 投递，不消耗也不重置自动重排预算，仍由原冻结的数据库凭据身份执行，观察证明只由邮箱维护写入，请求不能携带资产或结果声明。成功返回 `command_id`、`return_id`、`action`、提交后的 `case_version` 与 `status`。案件绑定的义务是已确认收回装备（`equipment_recovered`）且尚未完成的恢复记录的买方退款时，`close_inbox` 以 `409 settlement_return_obligation_ineligible` 拒绝，详情的允许动作也不含它（留箱不能让恢复记录完成，只能领回） |
| GET | `/api/v1/admin/mail` | 邮箱轮询状态（`mailbox_key`、`include_diagnostics`） |
| GET | `/api/v1/admin/mail/intake` | 入站邮件处理记录（`mailbox_key`、`world_id`、`kind`、`status`、`decision`、`from`、`to`、`page`、`page_size`） |
| GET | `/api/v1/admin/mail/intake/{intake_id}` | 单封入站邮件详情。列表和详情的 `subject` 均为脱敏展示值。历史邮件的展示字段在读取时生成，主题先脱敏，再裁剪首尾空白并检查长度，发件人按展示规则规范，邮箱标识、远端邮件 ID、世界标识和决定码按字段校验。已有值无法安全展示时使用固定占位 `[REDACTED]`，持久化原文保持原样 |
| PUT | `/api/v1/admin/mail/polling` | 暂停/恢复收件轮询。409 有两码：`stale_state_version`（`data.current_state_version`，提交版本已过期，刷新后重试）与 `poll_in_progress`（提交版本仍是当前版本，但 Worker 轮询租约有效而被围栏拒绝；无 `data`，命令未落账，稍后原样重试） |
| POST | `/api/v1/admin/mail/polls:trigger` | 经 Worker control 唤醒全部已装配的邮件轮询器。202 `accepted` 返回 `data.command_id` 与 `data.pollers`，表示请求已接受及将唤醒的轮询器数 |
| GET | `/api/v1/admin/deliveries` | 投递 outbox（`page`、`page_size`、`status`、`recipient`、`reference`、`template`、`category`、`world`、`created_from`、`created_to`、`include`）；`reference` 接受投递、结算义务或玩家通知的规范 UUID；筛选都是精确匹配且失败关闭；列表附带 `template`、`category`、`world`、`retirement_reason` 与 `suppression_reason`。缺省投影保持已发布页面能解码的投递：结算退件 Take（来源 `settlement_return_action`）与被恢复终结的原结算投递（`failed/recovery_superseded`，从未进入发送围栏、没有发送时间）不列出、不计入 `total`，按 `reference` 定位也查不到；`include=settlement_returns`（现行页面总是携带）才列出它们。`include` 的其他取值（含空值、大小写不同与逗号列表）为 `400 invalid_query`（附加字段无效），重复出现或未登记的键为 `400 invalid_query`（查询参数无效）；回滚到不认识该参数的服务端后，新页面这次读取为 `400 invalid_query`，按构建号提示刷新后恢复 |
| GET | `/api/v1/admin/player-support` | 玩家支持只读汇总；`user`（用户名或用户 UUID）与 `reference`（规范 UUID）必须恰好提供一个，另可带 `include`。用户名可含连字符；能解析为 UUID 的 `user` 必须使用小写、带连字符的非零规范形式，明显残缺的 UUID 返回 400 `invalid_query`；返回出价、成交、义务、投递与通知各最多 50 行，`truncated` 表示达到上限。按参考编号补入的投递或通知排在分区最前，分区已满时让出最旧的一行并置 `truncated`。投递分区与投递列表同一投影：缺省不含结算退件 Take（来源 `settlement_return_action`）与被恢复终结的原结算投递（`failed/recovery_superseded`），行数上限与 `truncated` 按排除后的行计算；参考编号指向这类投递时，缺省投影既不补入，也不列为参考种类、不据以推导关联用户；`include=settlement_returns`（现行页面总是携带）才包含它们。`include` 的其他取值（含空值、大小写不同与逗号列表）为 `400 invalid_query`（附加字段无效），重复出现或未登记的键为 `400 invalid_query`（查询参数无效）；回滚到不认识该参数的服务端后，新页面这次读取为 `400 invalid_query`，按构建号提示刷新后恢复 |
| GET | `/api/v1/admin/deliveries/{delivery_id}` | 投递详情包含冻结 Send/Take 尝试的安全摘要、可引用的 Sent 观察和目击证据、领取状态、追加式处置、来源义务与恢复。恢复动作投递（来源 `settlement_recovery_action`）给出所属恢复记录及其付款义务；寄售派发投递的来源是寄售义务，没有场次与拍品，`obligation` 与 `recovery` 省略，其余字段与处置准入照常返回。缺省投影与列表同一口径。带 `include=settlement_returns` 可读取结算退件 Take 和被恢复终结的原投递，并追加装备收回处置 `recovery_equipment_recovered` 与寄售季末关闭处置 `season_closed`（后者只出现在寄售取得投递上）。带 `include=disposition_actions` 同时返回详情与当前 fence 的处置准入。带 `include=sent_proof` 再附带实见装备编号，形状见下文 |
| POST | `/api/v1/admin/deliveries/{delivery_id}/sent-proof/preview` | 人工 Sent 证明的只读预览，必须选择该投递已写入的维护证据 `evidence_reference`，返回准入与闭集 blockers。带 `include=responsibility_reasons` 时附带历史尝试责任原因 |
| POST | `/api/v1/admin/deliveries/{delivery_id}/sent-proof/confirm` | 人工 Sent 证明确认；复用 CLI 的稳定命令 ID 与幂等摘要，`command_id` 同参重放返回原结果；证据引用不进入摘要 |
| POST | `/api/v1/admin/deliveries/{delivery_id}/release` | 释放投递；结算投递的来源义务已不可执行（成交已撤销）、该投递已不是义务的当前派发，或恢复流程已接管该义务被退回的邮件（已消费退件、持有收回证明或系统退件已到达待消费，重寄只归恢复流程）时返回 `409 settlement_obligation_ineligible`，不改任何状态 |
| POST | `/api/v1/admin/deliveries/{delivery_id}/retry` | 重试失败投递；投递不存在时返回 `404 not_found`；Worker 已在 Sent 目击该结算投递时返回 `409 delivery_sent_sighted`；结算来源资格不满足时返回 `409 settlement_obligation_ineligible` |
| POST | `/api/v1/admin/deliveries/{delivery_id}/reconcile` | 人工对账结果未知的投递（成功/失败/重试）；投递不存在时返回 `404 not_found`；主动 Send 禁止仅凭手填外部引用确认成功。判失败的 `failure_code` 只接受 `verified_not_sent`、`recipient_invalid`、`no_longer_needed`；Worker 已在 Sent 目击同一结算义务主题时，重试与判失败返回 `409 delivery_sent_sighted`；对账重试在结算来源资格不满足时返回 `409 settlement_obligation_ineligible`；领取类（`take`）与恢复来源投递的成功只接受系统证明，判成功返回 `400 invalid_delivery_command`；外部恢复核对凭 Sent 匹配隔离的投递（失败码 `external_recovery_sent_match`、`external_recovery_payload_match`），重试与判失败同样返回 `409 delivery_sent_sighted`；恢复流程已接管该结算义务被退回的邮件时，判失败返回 `409 settlement_obligation_ineligible` |
| POST | `/api/v1/admin/deliveries/{delivery_id}/acknowledge` | 操作者确认无资金/资产影响的历史失败已处置；请求 `command_id`、`expected_fencing_version`、必填 `reason`；只追加 `delivery_dispositions` 的 `operator_acknowledged` 事实并解除失败告警，不改投递状态、资金或资产；同命令 ID 同参重放返回原结果 |
| GET | `/api/v1/admin/realtime/events` | 事件元数据（`stream_key`、`kind`、`page`、`page_size`） |
| GET | `/api/v1/admin/realtime/lag` | consumer 滞后（`stream_prefix`、`consumer_key`、`page`、`page_size`） |
| GET | `/api/v1/admin/realtime/failures` | 转发失败列表（`stream_key`、`consumer_key`、`code`、`resolved`、`page`、`page_size`） |
| POST | `/api/v1/admin/realtime/failures/{failure_id}/replay` | 重放失败事件（追加新事件并解决原失败）。请求的 `schema_version` 或 `public_payload` 不合事件注册表时为 `400 invalid_replay`，不写事件、不留命令账本 |
| GET / POST / PUT | `/api/v1/admin/rules` | 读取（`lang`，缺省 en）/ 校验 / 发布规则文档。读取也接受符合原语言标签规则的历史语言，所选语言尚未建立时直接返回 404，编辑器据此从版本 0 新建。本版起校验和发布只接受 `en`、`zh-CN`、`zh-TW`、`ja`、`ko`，其他值返回 400 `invalid_locale`。发布时先校验语言，再查命令账本；账本中的已存结果损坏为 500 `internal_error` |
| GET / POST / PUT | `/api/v1/admin/about` | 读取（`lang`）/ 校验 / 发布“关于”文档；请求、响应、错误码、版本 CAS 与幂等语义同规则文档，两种文档按（种类，语言）各自独立 |
| GET / PUT | `/api/v1/admin/config` | 读取 / 更新 runtime 配置（带 fingerprint 与 `command_id`）。可选查询参数：`include_equipment_taxonomy=true` 附带装备分类词典；`include=fulfillment_collection_overdue_age_seconds` 让 `operations.alerts` 附带长期未领取阈值的生效值（文件省略时为默认 259200）。GET 还接受 `include_worker_restart_state=true`，见[Worker 冷配置状态](#worker-冷配置状态)。未登记的键、其他取值或重复出现为 400 `invalid_query`。不带 `include` 时告警区块保持已发布的字段集合，不输出该阈值（文件里写了非默认值也不输出），已打开的旧页面照常解码。更新请求的 `operations.alerts` 可以省略该阈值：省略表示保持当前文件的值（在指纹 fence 内补回），旧页面保存不会失败也不会把它重置为默认；显式写出的默认值按省略写入文件。命令身份按原始请求计算：省略该阈值与显式写出（含显式写出默认值）是不同请求，同一 `command_id` 只有原样重试才返回原结果（已应用的不再写文件），请求不同返回 409 `state_conflict`；新指纹按补回后落成的候选计算。升级前记下的命令仍按原口径（以已存候选补回省略的字段后比较）重放。参数确定通不过校验、从未写入文件的命令返回 409 `runtime_candidate_rejected`：本次修改没有生效，同一 `command_id` 重放结果不变，改正后用新的 `command_id` 提交即可。账本里有需要人工核对的旧命令时，新的保存请求不执行，返回 503 `reconciliation_required`，处理见[ops/deploy/RECOVERY.md#runtime-配置命令需要人工核对](../../ops/deploy/RECOVERY.md#runtime-配置命令需要人工核对) |
| GET | `/api/v1/admin/runtime-switches` | 认证只读数据库意图与 Admin 自身实际快照，不依赖 runtime 文件 |
| POST | `/api/v1/admin/runtime-switches/external-access-paused` | 暂停或恢复全部外部访问（唯一开放给 Admin 写入的开关） |
| GET | `/api/v1/admin/mail-templates` | 全部出站通知模板的当前正文、内置默认正文、版本与占位符规则 |
| PUT | `/api/v1/admin/mail-templates/{template_key}` | 保存一个模板的正文，或恢复内置默认正文 |
| POST | `/api/v1/admin/config:validate` | 只校验 runtime 配置候选，不写配置文件或命令账本；查询参数同配置 PUT。一次取得工作流锁，从同一份文件快照补回省略的字段并比较 Worker 覆盖项。带 `include=fulfillment_collection_overdue_age_seconds` 时响应包含落成后的生效阈值。预校验结果对应本次读取的版本，保存仍须核对自己的 `expected_fingerprint`。新候选的[部署校验规则](../../ops/config/README.md#operations-接管)同保存，文档无效为 `400 invalid_runtime_config`。缺少所需的 `worker_config_file` 时提示配置并重启 Admin；文件无法读取时提示检查可读性，内容变更（包括非法 UTF-8）时提示确认文件有效并重启 Admin |
| GET / POST / PATCH | `/api/v1/admin/users` | 用户列表（`name`、`status`、`page`、`page_size`）/ 创建 / 修改（改名、签发/重签/吊销 key、绑定论坛 ID）。用户管理端口未装配（没有数据库或缺少 `user_login_data_key`）时，本行、下一行的拉黑接口与改名回滚都返回 `503 feature_unavailable`，不是通用的 501 |
| PUT / DELETE | `/api/v1/admin/users/{user_id}/blacklist` | 拉黑 / 解除 |
| GET | `/api/v1/admin/renames` | 改名历史（`user_id`、`name`、`page`、`page_size`） |
| POST | `/api/v1/admin/renames/{rename_id}/revert` | 回滚改名 |
| GET / POST / PATCH / DELETE | `/api/v1/admin/credentials` | 凭据列表（`kind`、`world`、`status`、`page`、`page_size`）/ 录入 Cookie 或以论坛账号密码获取并提取游戏 CK / 改名或启停 / 删除。改名与同值启停（提交的状态与当前状态相同）在存在使用该凭据当前版本的未收口投递时返回 `409 credential_conflict`：投递处于 `sending` 或 `manual_reconcile`，且其当前 Send 或 Take 尝试冻结的正是该凭据的当前 `state_version`（改名会递增版本，让这些尝试无法再在原会话取证）；待其收口后重试。冻结在旧版本的尝试不阻止改名，改变状态的启停与删除不受此限 |
| POST | `/api/v1/admin/credentials/{credential_id}/check` | 在线校验凭据；邮件 Cookie 经 Worker control 由 Worker 执行，Worker 不可用时返回 `503 credential_check_unavailable`；路径 ID 不是规范小写非零 UUID 或含百分号编码时为 `400 invalid_credential_id`（在认证、限流、Origin 与 CSRF 之后判定） |
| GET | `/api/v1/admin/audit` | 审计记录（`actor`、`actor_type`、`action`、`entity`、`source`、`result`、`request_id`、`occurred_from`、`occurred_to`、`page`、`page_size`、`cursor`、`before_time`、`before_id`） |

结算退件详情保留历史事件的迁移来源（`000114` 的 `{"backfilled":true}` 与 `000123` 的 `{"migration":123,"backfill_orphan_ordering_repaired":true}`）。Take 投递由投递 Worker 先写终态，案件 Worker 收口前可同时返回 `take.execution_state=enqueued` 与 `take.delivery_status`；`take_unknown.details.failure_code` 可为 `settlement_return_take_unknown` 或 `mail_disposition_conflict`（此时 `delivery_id` 为空）；`take_observed.details.sweep_retries` 与 `take_activated` 扫描重排计数范围为 `0` 至 `8`。Take 领取、邮箱维护观察与人工重试等业务流转规则见[docs/guide/mail-flows.md#结算退件](../guide/mail-flows.md#结算退件)。

结算退件两条命令路由按[写命令](#写命令)外壳幂等：同一 `command_id` 原样重试返回首次结果，参数不同为 `409 command_conflict`。其余错误：`400 invalid_json`、`invalid_query`（命令不接受查询参数）、`invalid_settlement_return_id`、`invalid_settlement_return_command`；`404 settlement_return_not_found`；`409 stale_settlement_return_state`、`settlement_return_untrusted`、`settlement_return_unbound`、`settlement_return_assets_mismatch`、`settlement_return_action_conflict`、`settlement_return_proof_required`、`settlement_return_resend_limit`（补寄上限 3）、`settlement_return_obligation_ineligible`、`settlement_return_send_unresolved`、`settlement_return_observation_required`。`503 temporarily_unavailable` 只表示依赖暂不可用，结果未知时用同一 `command_id` 与同一请求体重试；持久化结果损坏为 `500 internal_error`。

新建场次、手工录入和草稿调价的 UUID、期号与起拍价准入在查询命令账本之前执行。升级前已接受的超界命令原样重试会收到对应的参数非法错误。

请求体大小上限按路由冻结：多数命令 4–16 KiB，realtime 重放 64 KiB，凭据 128 KiB（在线校验 4 KiB），装备录入 72 KiB，出站通知模板 96 KiB，规则与关于 1 MiB，runtime 配置 4 MiB。

### Worker 冷配置状态

认证的 `GET /api/v1/admin/config?include_worker_restart_state=true` 在成功响应的 `data` 中额外返回必有的字符串 `worker_restart_state`，并保留 `Cache-Control: no-store`。它可与两个既有投影组合；该参数只接受 `true` 且只用于 GET。未请求时继续返回原有字段集合。普通 `data` 为 `document`、`fingerprint`、`restart_required`，显式请求装备分类词典时再含 `equipment_taxonomy`。完整扩展样本由基准样本[crates/auction-contracts/tests/fixtures/admin/runtime-config-default.json](../../crates/auction-contracts/tests/fixtures/admin/runtime-config-default.json)在测试期加覆盖补丁生成（Rust 见 `crates/auction-http/src/server/mod.rs` 的 `derived_runtime_config`，Web 见 `web/admin/src/api/runtime-config/runtime-config-fixture.ts` 的 `deriveRuntimeConfigVariant`）。

目标值须由本次 `fingerprint` 对应的文件和可信 Worker 部署基值通过启动的非敏感配置校验后得出。过期记录和 `stopping` 实例不参与判断。Worker 只在 runner 通过校验并处于控制层 `serving` 时随心跳带上摘要。启动校验前与进入排空后的新心跳均省略摘要。

| `worker_restart_state` | 判定 |
| --- | --- |
| `restart_required` | 有有效目标值，且至少一个未过期的 `ready` 或 `degraded` 实例带有同版本、格式有效且与目标不同的摘要。明确的不一致仍可在其他实例证据不全时成立。 |
| `consistent` | 有有效目标值，至少有一个未过期的 `ready` 或 `degraded` 实例，本次所见的未过期、未停止实例均可比较且全部与目标一致。只要仍有未过期的 `starting`，便不能给出此结论。 |
| `unknown` | 目标不可用或启动校验未通过，心跳读取失败，或没有明确不一致且证据不全。证据不全包括没有未过期的运行实例、存在 `starting`、摘要缺失、格式无效或版本不可比较。 |

GET 的既有 `restart_required` 仍为 `false`；PUT 和预校验沿用既有响应与历史回执语义。新客户端遇到尚不识别该参数的服务端时，`400 invalid_query` 表示扩展不可用，可按缺省形状读取配置并将此状态视为未知。状态仅涵盖[Worker 启动业务冷配置](../../ops/config/README.md#worker-冷配置状态)，热重载结果和其他角色的生效状态各有独立语义。

### 投递处置投影

缺省详情在投递超出缺省投影时返回 404 `delivery_projection_excluded`。详情接受一个可选的 `include`，取值为 `settlement_returns`、`disposition_actions` 或 `sent_proof`。未知取值、重复参数和未登记的键返回 400 `invalid_query`。回滚到尚未支持当前请求投影的服务端时，新页面按构建号提示刷新。

`include=disposition_actions` 返回 `data.detail` 与 `data.actions`。前者沿用 `settlement_returns` 的详情形状，后者含 `release`、`retry_failed`、`reconcile_retry`、`reconcile_succeeded`、`reconcile_failed` 与 `acknowledge` 六个必填字段。每项形状为 `{"state":"eligible"}` 或 `{"state":"blocked","reason":"<原因码>"}`。原因码闭集为 `settlement_return_action_owned`、`settlement_ineligible`、`funded_delivery`、`retired_delivery`、`stale_fencing_version`、`sent_sighted`、`reconcile_succeeded_for_send`、`reconcile_succeeded_requires_proof`、`delivery_not_eligible`、`status_mismatch`、`quarantined_mail_action_not_allowed`、`missing_reconcile_reference`、`recipient_renamed`、`already_disposed`、`not_acknowledgeable`、`recovery_retry_ineligible`、`settlement_fulfillment_state`、`missing_sending_fence` 和 `delivery_command_snapshot_unreadable`。

投递与准入来自同一只读快照，命令在提交时重新校验实际参数、正数 fence 和持久状态。预检退役的通知以已写入的退役原因判定，即使旧收件名重新出现也禁止重排。恢复关联投递按恢复 owner 的同一重排谓词预览和提交。投递有关联履约时，重排只接受履约 `failed` 或 `manual_reconcile`，对账判成功或判失败只接受 `manual_reconcile`。普通对账终态需要当前 fence 的发送时间，发送前邮件处置冲突可按原形状判失败。恢复准入、履约状态和发送时间的提交拒绝返回 `409 stale_delivery_state`。确认处置按当前 fence 的 `resolves_alert` 事实判定。人工 Sent 证明使用独立的证据预览。Admin 从关联邮件发起操作时，按关联投递 ID 读取同一详情投影并核对 fence。

投递行可安全展示但完整命令快照无法读取时，详情继续返回状态、尝试、证据与处置历史。释放、重排、对账与人工 Sent 证明在预览和锁内提交共用完整快照校验，阻断码均为 `delivery_command_snapshot_unreadable`，提交返回 409。确认已处置独立判断当前 fence 与无资产影响资格。

携带登录 key 的 `mail_intake` 回信（`register_key`、`rekey_key`）发现收件角色已换绑时按 v0.1.8 已支持的 `failed` 形状收口。围栏前的 `failure_code` 为 `invalid_payload`，进入围栏后为 `preflight_blocked` 并保留真实的 `sending_at`。释放或重排时实时复核绑定，不匹配返回 `409 delivery_recipient_renamed`。已有投递、证据与命令账本保持原样。符合无资金和资产影响条件的失败可以确认已处置。

### 人工 Sent 证明投影

`include=sent_proof` 沿用 `disposition_actions` 的详情与处置信封。每个 `data.detail.evidence` 条目都额外包含 `remaining_equipment_ids` 和 `pre_collection_equipment_ids`，其值为规范正十进制字符串数组或 `null`。前者是当前实见清单，`[]` 表示看到没有装备附件。后者记录同一 MID 领取前实见的清单。无对应记录时为 `null`。其余详情投影省略这两个字段。

预览可带一个 `include=responsibility_reasons`，给出两个必填布尔字段。存在其他未绑定的历史尝试时 `prior_unbound_attempts` 为真。更正 Admin 判失败结论且邮件发送分钟早于当前尝试时 `sent_before_current_attempt` 为真。两项可同时触发，已有的 `requires_attempt_history_acceptance` 等于两项的逻辑或。缺省预览保持既有字段集合。其它取值、重复参数与未知键返回 400 `invalid_query`。

预览按选择的证据对照 Worker 实见的装备编号。需要完整清单而缺失时，`blockers` 包含 `missing_observed_equipment_ids`。实见清单、冻结清单或请求声明的编号不符合准入时包含 `observed_equipment_ids_mismatch`。提交在锁定投递后按同一规则复核附件、fence 和所需责任，准入拒绝返回 409 `sent_proof_rejected`。确认请求继续使用 `accept_attempt_history` 表示已接受全部适用的历史尝试责任。同一命令的重放先查账本，以已提交的原结果为准。

证据引用须为 `mailbox_sweep:<MID>` 或 `sent_reference_sighting:<MID>`，其中 MID 须与请求中的 `external_mail_id` 一致。引用格式错误返回 400 `invalid_delivery_command`。所选观察已移除、被替换，或同一引用的 `observed_at` 按详情契约的微秒精度已变化时，预览和确认返回 409 `stale_delivery_state`。确认在账本重放之后发现 `expected_fencing_version` 已过期也返回该码。详情页收到该码后重新读取投递详情，提示重选证据。库内 Sent 观察格式错误时，详情读取和证明复核返回 503 `temporarily_unavailable`，包括有 `observed_at` 但无法解析的情况。历史观察缺 `observed_at` 时仍省略该字段，缺实见编号时按可空字段投影。

### 告警处置

列表缺省响应保持已发布的字段集合。请求带 `include=incident_generation` 时，每条告警追加非负整数 `incident_generation`。该值来自 `webhook_generation`，只在同指纹的告警恢复后再次发生时递增。新 Admin 页面始终请求该投影。其他 `include` 取值（含空值、大小写不同与逗号列表）、重复参数或未知查询键返回 `400 invalid_query`。回滚到旧服务端后，新页面的这次读取返回 `400 invalid_query`，按构建号提示刷新后恢复。

`alert_id` 为 64 位十六进制 fingerprint。确认的 JSON 请求体包含 `command_id`、列表该条目返回的 `incident_generation` 与可选 `reason`，静默还须提供 `silence_seconds`。备注解码后为最多 2048 个 UTF-8 字节的单行文本，可留空。两条路由的 JSON 请求体上限均为 13 KiB，按备注每个解码字节最多占用 6 个编码字节计算。超限时返回 `413 body_too_large`。确认与静默的请求体自本版起要求 `incident_generation`，升级前发出的命令不能跨版本原样重放。

同一 `command_id` 原样重试返回已提交结果，即使告警已经恢复或复发。同 ID 更换事件代数或其他参数返回 `409 command_conflict`。新命令在锁定告警行后核对代数与活动状态。代数不符返回 `409 alert_stale`，不追加事实或更新投影，页面重读列表。代数缺失、为 null 或类型不是整数返回 `400 invalid_json`，负数、告警不存在或同代数的告警已恢复返回 `400 invalid_alert_command`。

确认只记录操作者知悉该事件。静默只抑制该事件的重复通知，到期后仍活动的告警按原阈值继续通知。

### 反馈台

列表每条返回 `id`、`category`（`problem`/`suggestion`）、`body`（玩家原文，可含换行，只能按纯文本展示）、`submitter_kind`（`user`/`anonymous`）、`user_id` 与 `username`（账号反馈；`username` 是账号当前用户名）、`guest_name`（访客自填称呼，未经核实）、`created_at` 与 `disposition`（未处置为 `null`，否则为 `{"disposition","note","actor_id","handled_at"}`）。`total` 只计所选状态，`open_total`/`handled_total` 是不随筛选变化的两类计数；计数与页面取自同一个只读快照。查询参数不在白名单、取值非法或偏移超限返回 400 `invalid_query`。

处置的 JSON 请求体为 `{"command_id","disposition":"resolved"\|"declined","note"}`，上限 8 KiB。`note` 必填、可为空串，非空时是不超过 1024 个 UTF-8 字节的规范单行文本；操作者取自 Admin 会话。成功返回 `{"feedback":{"id","disposition","handled_at","replayed"}}`。一条反馈至多一条处置事实，处置不修改反馈原文，也不向玩家发送任何通知；被接受的处置同事务追加一条 Admin 审计（`action` 为 `feedback.resolve` 或 `feedback.decline`，`entity_type` 为 `feedback`，不复制正文与备注）。

| HTTP | code | 场景 |
| --- | --- | --- |
| 400 | `invalid_json`、`invalid_command_id`、`invalid_query` | 正文不是合法 JSON 或含未知字段；`command_id` 不是规范 UUID；带了查询参数 |
| 404 | `feedback_not_found` | 反馈不存在，或路径不是规范 UUID |
| 409 | `command_conflict`、`feedback_conflict` | 同一 `command_id` 用于不同请求（换目标、换处置、换备注或换操作者）；该反馈已被另一条命令处置（页面重读列表与待办数） |
| 422 | `invalid_feedback` | `disposition` 不在闭集，或备注不满足约束 |
| 503 | `outcome_unknown`、`storage_unavailable` | 提交回执丢失，只能以原 `command_id` 与原请求体重试；未配置数据库或存储暂不可用 |

同一 `command_id` 原样重试返回已提交的结果（`replayed: true`），不追加第二条事实或审计。

### 运行时开关只读接口

`database_intent` 包含 Worker 专用 bool `metrics_sli_snapshot_enabled` 与 `mooglemail_poll_isolation_enabled`、三角色的 `metrics_reject_forwarded_requests`、`external_access_paused` 与 `consignment_mm_notifications_enabled`（寄售 MM 互动通知第一层总开关，基线与在线默认均 `false`），以及 Admin/Worker 专用的 `disposition_read_mode`（值 `legacy`/`shadow`/`classified`）；完整闭集（另含 `readiness_audit_failure_mode` 与 `readiness_cache_enabled`）见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)。`admin_applied` 只含当前 Admin 消费的项，数量不固定且不要求与 `database_intent` 等长；前端按名称闭集分别校验两个数组，并要求 `admin_applied` 是 `database_intent` 的名称子集。复用现有只读卡片，不新增路由或 JSON 字段；更新后须刷新旧 Admin 页面。Worker 实际值应核对其指标，不能把 Admin 显示的数据库意图当作已应用证明。基线和在线覆盖规则见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)。

`GET /api/v1/admin/runtime-switches` 使用既有 Admin 限流与会话守卫，仅返回读取投影。成功为 200，返回 `database_time`、`database_intent`（名称、revision、最新动作/值/期限、actor_id、entrypoint、reason）、`admin_last_success_age_seconds`（从未成功为 null）及 `admin_applied`（名称、revision、TOML 基线、实际值、是否覆盖）。数据库意图是本次限时一秒查询，Admin 实际值来自后台五秒刷新快照，二者可能暂时不同；接口不证明 Public/Worker 已应用。无效认证沿用 401，限流沿用 429，缺少能力或读取失败为 503，开关账本里的记录损坏为 500 `internal_error`。认证后的成功与存储失败均带 `Cache-Control: no-store`。页面继续使用 `/config`，没有新增 SPA 路由。

`POST /api/v1/admin/runtime-switches/external-access-paused` 与 `POST /api/v1/admin/runtime-switches/consignment-mm-notifications` 是 Admin 的两项开关写入口，其余开关仍只能经 CLI 修改。两者均要求 Admin 会话与 CSRF，严格 JSON、4 KiB 上限、不接受查询参数。外部访问暂停请求体为 `{command_id, expected_revision, paused, expires_at, reason}`：`paused=true` 为暂停，必须带绝对 UTC `expires_at` 且不晚于服务端当前时间 7 天（容忍 5 分钟时钟偏差，期限按请求原值写入、不夹紧）；`paused=false` 为恢复（clear），`expires_at` 必须为空。寄售 MM 通知开关请求体为 `{command_id, expected_revision, enabled, reason}`：对 `consignment_mm_notifications_enabled` 写入 `set(enabled)` 布尔事实（`expires_at` 固定为空），`reason` 同样为必填单行文本。两入口均以 `entrypoint=admin`、会话身份为 actor 写入同一开关账本（审计来源 `admin`）：同 `command_id` 同参数重放返回原事实，参数不同或 `expected_revision` 过期为 409 `runtime_switch_conflict`，形状、期限或原因无效为 422 `invalid_runtime_switch`，5 秒内未确认或账本报告结果未知为 503 `outcome_unknown`（只能用原命令 ID 与原参数重试），存储不可用为 503 `storage_unavailable`，存储记录损坏为 500 `internal_error`。成功为 200，`data.accepted` 为已接受事实的意图投影；各角色约 5 秒内刷新生效，接口不证明 Public/Worker 已应用。

### 出站通知模板

模板正文保存在数据库的只追加修订事实里，模板键闭集、内置默认正文与占位符规则由应用层定义；存储与生效规则见[docs/contracts/database.md#出站通知模板](database.md#出站通知模板)。

`GET /api/v1/admin/mail-templates` 使用既有 Admin 限流与会话守卫。成功为 200，`data.templates` 按固定顺序给出每个模板键一项：`key`、`body`（运营保存的正文；没有或已恢复默认时是内置默认正文）、`default_body`、`customized`（最新修订是否为运营正文）、`usable`（运营正文是否满足现行占位符规则；为 false 时实际发信使用内置默认正文）、`revision`（从未修订为 0）、`updated_by`、`updated_at`、`required_placeholders` 与 `allowed_placeholders`（不含花括号）。端口未注入为 503 `feature_unavailable`，读取失败或 2 秒内未返回为 503 `storage_unavailable`。

`PUT /api/v1/admin/mail-templates/{template_key}` 要求 Admin 会话与 CSRF，严格 JSON、96 KiB 上限、不接受查询参数。请求体 `{command_id, expected_revision, body}`：`body` 字段必填，为字符串时保存该正文，为 `null` 时恢复内置默认正文（缺字段属命令形状无效）；`expected_revision` 是读取到的 `revision`。命令以会话身份为 actor 写入模板修订账本并同事务追加审计（动作 `mail_template.set` / `mail_template.reset`，审计只记模板键与版本，不复制正文）：同 `command_id` 同参数重放返回原结果；参数不同或 `expected_revision` 过期为 409 `mail_template_conflict`；模板键不在闭集内为 404 `mail_template_not_found`；命令形状无效，或正文为空、首尾有空白、超过 64 KiB、含控制字符、使用未登记占位符、缺少必需占位符、不满足该模板的专属要求，为 422 `invalid_mail_template`；5 秒内未确认或账本报告结果未知为 503 `outcome_unknown`（只能用原命令 ID 与原参数重试）；存储不可用为 503 `storage_unavailable`；存储记录损坏或已提交模板键无法映射为 500 `internal_error`。成功为 200，`data.template` 为修订后的模板状态；各角色约 5 秒内刷新生效，接口不证明 Public 或 Worker 已应用。修改只影响之后创建或渲染的通知，不改写已冻结或已发出的正文。

## 寄售市场

表内路径相对于 `/api/v1`。本表为登记就绪、登记、原命令回执、本人改价与撤回及运营下架；公开目录与详情、本人与运营的挂单读取，以及购买、寄入激活、成交查询、重列、重新核验与恢复接口在下文 v2 API 与其后各节，路由已挂载并受服务开关约束（正式制品默认开启，须配置 `[web].mount_root` 并通过 `RECEIPT.v1` 校验）。v2 状态接口中的 `accepts_mail` 取两个世界邮件就绪的并集，`purchasable` 按两世界邮件就绪、资金账户就绪与季态实时计算；v1 状态接口的 `accepts_mail` 与 `purchasable` 因线协议固定保持 `false`。

### API

| 方法与路径 | 身份和参数 | 开启时 | 关闭时 |
| --- | --- | --- | --- |
| `GET /consignment/status` | 匿名，无参数 | `200 ConsignmentStatus`。登记依赖不可用时 `registration_ready=false`，可登记模式与世界数组为空 | `200 enabled=false`，未就绪且两个数组为空，无须数据库 |
| `GET /me/consignment/commands/{command_id}` | 原玩家。路径命令 UUID | `200 StoredCommandResult`，含首次业务状态码、业务码和回执。非本人或不存在均为 `404 command_not_found` | 同开启 |
| `POST /consignment/listings` | Public 写守卫。正文 `command_id,mode,equipment_url,price,expected_fee_bps` 与可选 `note,allow_offers`（缺省为 `null`/`true`） | `202 CommandReceipt`，处置为 `registered`。资格不符为 `403 participant_ineligible`。`409 already_open`、`equipment_busy`、`history_unproven`、`history_owner_mismatch`、`history_alias_conflict`、`fee_changed`、`world_unavailable`。`429 registration_rate_limited` 或 `listing_limit_reached` | 原结果可重放。首次准入拒绝为 `404 consignment_disabled`，不占命令 ID |
| `POST /consignment/direct-listings` | 免登录。不读会话，先过写请求限流与 Origin allowlist，再解码正文；随后按 `command_id` 查账本：已入账的命令（原样重试或同 ID 异请求）不计入每来源每小时登记额度（`anonymous_listing_rate_limit`），直接按原命令仲裁（同请求回原回执，异请求 `409 command_id_conflict`），新命令才扣额度。正文 `command_id,seller_game_name,equipment_url,price` 与可选 `note`（严格 JSON、4 KiB；模式固定 `direct`、费率为零、禁用砍价） | `202 CommandReceipt`，处置为 `registered`，不回显自填名。名称或备注不合规为 `400 invalid_listing_request`。同名账户被拉黑为 `403 participant_ineligible`。Origin 不可信为 `403 origin_forbidden`，新命令在来源额度用尽时为 `429 rate_limited`（带 `Retry-After`，不占命令 ID）。其余拒绝与本人登记相同，另在全站解析中的免登录挂单达到 `anonymous_resolving_limit` 时为 `429 registration_rate_limited`；按名额度用 `registrations_per_hour` 与 `max_open_per_user` | 同本人登记 |
| `GET /consignment/direct-commands/{command_id}` | 免登录。路径命令 UUID，无查询参数 | `200 DirectCommandResult`：`result` 为首次决定的 `StoredCommandResult`，`listing` 只在受理时给出 `listing_id,version,effective_state,effective_reason,expires_at`（不含卖家名、费率与动作）。`effective_state` 与 `effective_reason` 沿用 v1 状态与原因闭集，原因含季末关闭 `season_closed`，已覆盖免登录挂单可达的全部终态原因；`sold`、`withdrawn_delivered`、`loss_confirmed` 只属于代管挂单，不在其中。存储读到该闭集无法表达的挂单（代管状态、有过代管仓位或上述三种原因）时不带出挂单，已受理的回执因此失败关闭为 `503 consignment_unavailable`。不存在为 `404 command_not_found`，只代表当次未见：结果未知的客户端先查这里，404 后才原样重放 | 同开启 |
| `PATCH /consignment/listings/{listing_id}/price` | 本人及 Public 写守卫。路径挂单 UUID，正文 `command_id,expected_version,price` | `200 CommandReceipt`，处置为 `repriced` 或 `unchanged`。非本人或不存在为 `404 listing_not_found`。旧版本或非活动态分别为 `409 stale_version`、`409 listing_not_active` | 原结果可重放。首次对本人目标为 `404 consignment_disabled`，非本人或不存在仍为 `404 listing_not_found` |
| `POST /consignment/listings/{listing_id}/withdraw` | 本人及 Public 写守卫。路径挂单 UUID，正文 `command_id,expected_version` | `200 CommandReceipt`，处置为 `closed`。非本人或不存在为 `404 listing_not_found`。旧版本或非活动态分别为 `409 stale_version`、`409 listing_not_active` | 原结果可重放。首次可在事务中收口尚未落库的停用清退并返回 `409 listing_not_active`，已落库终态的旧版本仍为 `409 stale_version`。非本人或不存在仍为 404 |
| `POST /admin/consignment/listings/{listing_id}/delist` | Admin 写守卫。路径挂单 UUID，正文 `command_id,expected_version,reason` | `200 CommandReceipt`，处置为 `closed`。不存在为 `404 listing_not_found`。旧版本或非活动态分别为 `409 stale_version`、`409 listing_not_active` | 原结果可重放。首次按有效关闭与版本规则拒绝，尚未落库的强制终止在事务中收口 |

v2 `ListingSummaryV2` 带 `seller_verified`：免登录挂单为 `false`，`seller_name` 是登记人自填的游戏角色名，目录、详情与购买确认页标注“卖家自填、未验证”。`ListingSummaryV2.seller_name` 在两侧契约都按单行文本校验，上限 256 字节（账户用户名的写入口径；自填名上限 128 字节）。Admin `AdminListingV2` 的 `seller_user_id` 是必有键的可空 UUID，免登录挂单为 `null`，此时 `seller_name` 就是自填游戏角色名（公开与 Admin 读取都取 `COALESCE(seller_game_name, 账户用户名)`，不另设字段），Admin 页面标注“卖家自填、未验证”。免登录挂单不能改价，只能由同名（不区分大小写）的已登录账户经 v2 撤回；v1 改价与撤回只认账户挂单。

能力接口始终公告有效开关与配置费率 `fee_bps`。开启时，登记就绪读取失败或耗尽 1 秒预算仍返回 200，标记未就绪。外层请求预算先耗尽时返回 `504 timeout`。登记世界必须在准入列表内并处于启用、可用状态。第三方解析结果由本人视图给出安全原因，目录接口只报告本站读取结果。

v1 的改价、撤回与 Admin 下架对已进入代管的挂单（`deposit_accepted`、`available`、`sale_pending`、`held_off_market`、`withdrawal_pending`）返回 `409 listing_not_active`，不改变挂单版本；撤回与运营动作改走 v2。

### v2 API

表内路径相对于 `/api/v2`。v2 与 v1 共享同一命令仲裁：玩家与 Admin 写请求携带 UUIDv4 `command_id`，成功回执带 `schema_version: 2`，同一 ID 同请求返回首次结果、异请求为 `409 command_id_conflict`。私有 `/me`、`/admin`、免登录命令回执及全部写响应（含错误与 404）均 `Cache-Control: no-store`；匿名公开 `GET /consignment/status` 与 `GET /consignment/listings*` 成功响应走[公开目录短缓存与强 ETag](#缓存头)，错误响应仍为 `no-store`。v2 读写端口在数据库可用时即装配，寄售停用不关闭本人与 Admin 的读取，也不关闭撤回、解除止售与已接受命令的重放；停用时只有新承诺（签发预约、新的 Admin 下架）由处理器拒绝，且预约码密码可缺省（缺省时签发预约失败关闭）。寄售激活而缺凭据域密钥时进程启动失败。未配置数据库时 `GET /consignment/status` 返回 `503 consignment_unavailable`，这与 v1 status“无库仍 200”不同。

| 方法与路径 | 身份与参数 | 行为 |
| --- | --- | --- |
| `GET /consignment/status` | 匿名，无参数 | `200 ConsignmentStatusV2`，含 `enabled,registration_ready,registration_modes,registration_worlds,fee_bps,min_price,max_price,accepts_mail,purchasable,worlds`；`registration_worlds` 只含启用且可用的世界，一个都没有时 `registration_ready=false`。未装配读端口为 `503 consignment_unavailable` |
| `GET /me/consignment/listings` | 本人。可选 `world,mode,state,page,page_size`；`state` 取有效态闭集，在 v1 的六种之外增加 `deposit_accepted,available,sale_pending,held_off_market,withdrawal_pending` | `200 ListingPage<OwnedListingV2>`，含代管态、`generation`（取得后才有）与服务端允许动作 `allowed_actions`。本人视图的 `held_off_market` 的 `hold_id` 恒为 `null`；只有 position 处于 `awaiting_take`（已接受未取得）的在库下架件可没有 `generation`，本人视图不带 position 状态，以运营止售近似，其余原因必须有。另带必有可空的 `position_id`（从未代管为 `null`）与 `loss_case_id`（该 position 没有损失案件为 `null`；有案件时 `position_id` 必有，本人详情据此链接损失回执页）。行与 `total` 同一快照。寄售停用后仍可读本人历史。未装配读端口为 `503 consignment_unavailable` |
| `GET /me/consignment/listings/{listing_id}` | 本人。路径挂单 UUID | `200 OwnedListingV2`。非本人或不存在同样为 `404 listing_not_found`。`allowed_actions` 是服务端此刻可执行动作的子集：未代管态按 v1 命令给出 `reprice,withdraw`（待寄另有 `issue_reservation`），站内账户卖家另给 `update_details`；代管态（`deposit_accepted,available,held_off_market`）在 position 仍处于待取、代管或对账阶段时给 `withdraw`，站内账户卖家另给 `update_details`：待取或对账阶段已登记撤回意愿后两者都不给，实物已在代管（`in_custody`）时即使已登记意愿仍给出，卖家据此直接取回装备；不对代管态给 `reprice`；`held_off_market` 在重列前置条件满足、无有效止售且原因不是 `operations_hold` 时另给 `relist`（停用寄售或卖家失去资格时仍在售的件按 `held_off_market` 呈现，寄售启用且资格恢复后同样给出）；`sale_pending,withdrawal_pending` 与终态为空；卖家未经站内账户登记（免登录挂单）时只保留 `withdraw`。响应不含预约码、装备 key 或原信正文 |
| `GET /admin/consignment/listings` | Admin 会话。可选 `world,mode,state,seller_user_id,page,page_size`，`state` 同上 | `200 ListingPage<AdminListingV2>`。`listing.allowed_actions` 恒空；`admin_actions` 取 `delist`（无有效止售时）或 `release_hold`（在库下架态且有有效止售时），`hold` 带 `hold_id,set_at`（`hold_id` 只在 Admin 视图展示，且只出现在在库下架态；无 `generation` 的在库下架件要求 position 为 `awaiting_take`），`position` 带 position 状态、版本与 `generation`。读取不受寄售开关影响 |
| `GET /admin/consignment/listings/{listing_id}` | Admin 会话。路径挂单 UUID | `200 AdminListingDetailV2`，`record` 同上，碰撞按 `detected_at DESC,lot_id DESC` 返回最近至多 50 条。不存在为 `404 listing_not_found` |
| `GET /me/consignment/listings/{listing_id}/deposit-instructions` | 本人。路径挂单 UUID | 有效预约为 `200 active`，带世界、Bot、主题、正文、预约 ID 与截止；无预约为 `200 none`，不含秘密。软关闭时停止首次接受并返回 `404 consignment_disabled`（指引无意义）；非本人或不存在为 `404 listing_not_found` |
| `POST /me/consignment/listings/{listing_id}/deposit-reservations` | 本人及 Public 写守卫。正文 `command_id,expected_version` | `201 reservation_issued`，带 L、`reservation_id,expires_at`。拒 `stale_version`、`listing_not_active`（挂单不存在时同为 `409 listing_not_active`，不落回执也不写审计，同命令 ID 重放重新求值）、`equipment_busy`、`participant_ineligible`、`bot_party`、`season_closed`、`mail_unavailable`。软关闭后新命令为 `404 consignment_disabled` 且不落库；关闭前已接受的同 ID 同请求仍按账本返回原 `201` 回执，同 ID 异请求为 `409 command_id_conflict` |
| `POST /consignment/listings/{listing_id}/withdraw` | 本人及 Public 写守卫。正文 `command_id,expected_version` | 已代管件登记意愿为 `202 withdrawal_requested`，带 L、`intent_id`，state 为 `deposit_accepted/withdrawal_pending/held_off_market`；已在库件直接建撤回代为 `202 withdrawal_accepted`，带 L、`contract_id,equipment_id`，state 固定 `withdrawal_pending`，无 `intent_id`；未代管件 `200 closed`，带 L、state `closed`，无 `intent_id`。回执形状与处置不符为 `503 outcome_unknown`。拒 `stale_version`、`listing_not_active`（挂单不存在时同为 `409 listing_not_active`，不落回执也不写审计，同命令 ID 重放重新求值）。本命令不检查服务开关，软关闭后撤回与旧命令重放继续 |
| `GET /admin/consignment/deposits/{quarantine_id}` | Admin 会话。路径隔离 UUID | `200` 安全详情，含 `observation_total`、观察的 `credits/cod/returnable/takeable`、观察项 `amount` 与已解除的 `release` 记录；不含原证密文、正文、预约码或装备 key。不存在为 `404 listing_not_found`，未装配读端口为 `503 consignment_unavailable` |
| `POST /admin/consignment/deposits/{quarantine_id}/recheck` | Admin 写守卫。正文 `command_id,expected_version` | `202 recheck_queued`，带 `quarantine_id,work_id` |
| `POST /admin/consignment/deposits/{quarantine_id}/release-quarantine` | Admin 写守卫。正文 `command_id,expected_version,observation_id,proposed_kind` | `200 quarantine_released`；六种决定使用 `listing_changes`、`return_evidence_id`、`recovery_handoff_id` 等分支字段，无 `force`。拒 `stale_version`、`source_mismatch`、`evidence_unproven`、`evidence_conflict`、`disposition_conflict` |
| `POST /admin/consignment/listings/{listing_id}/delist` | Admin 写守卫。正文 `command_id,expected_version,reason` | 未代管 `200 closed`；已代管 `200 hold_set` 带 `hold_id`。拒 `stale_version`、`listing_not_active`（挂单不存在时同为 `409 listing_not_active`，不落回执也不写审计，同命令 ID 重放重新求值）、`hold_mismatch`。软关闭后新命令为 `404 consignment_disabled` 且不落库；关闭前已接受的同 ID 同请求仍按账本返回原 `200` 回执，同 ID 异请求为 `409 command_id_conflict`。Solid Admin 寄售详情的下架走本 v2 路由：未代管件关闭，代管件设置运营止售 |
| `POST /admin/consignment/listings/{listing_id}/release-hold` | Admin 写守卫。正文 `command_id,expected_version,hold_id` | `200 hold_released` 带 L、`hold_id`，state 固定 `held_off_market`。本命令不检查服务开关，解除既有止售与旧命令重放不受软关闭影响。Admin 详情页仅在 `admin_actions` 含 `release_hold` 且存在有效止售时显示入口；写入绑定读到的 `hold_id` 与版本，回执不符只允许原样重放 |
| `GET /consignment/listings` | 匿名。可选 `world,mode,state,allow_offers,max_level,include_unleveled,sort,category,q,page,page_size`：`state` 取 `available,awaiting_deposit,displayed`；`allow_offers` 缺省 `false`，传入时仅接受 `true`；`max_level` 为 `1..=100000` 严格正整数（无前导 `+`/`0`）；`include_unleveled` 缺省 `true`，传入时仅接受 `true`/`false`；`sort` 缺省 `updated_desc`，取 `updated_desc,price_asc,price_desc,level_desc,level_asc,expires_asc` | `200 ListingPage<ListingSummaryV2>`：可购目录，含代管件的 `generation` 与公开状态；等级排序中无等级装备置后，全部排序均以 `updated_at DESC, id DESC` / `id DESC` 确定性兜底。未知键、重复键、空值与非法参数/编码在寄售开关两态均返回 `400 invalid_query`；寄售关闭时合法请求为 `404 consignment_disabled`，不访问存储；开启而未装配读端口为 `503 consignment_unavailable` |
| `GET /consignment/listings/{listing_id}` | 匿名。路径挂单 UUID | `200 ListingDetailV2`。不存在、未公开或卖家被拉黑为 `404 listing_not_found`；关闭与缺端口同上 |
| `POST /consignment/listings/{listing_id}/purchase` | 买家及 Public 写守卫。正文 `command_id,expected_version,expected_price` | `201 purchased`（回执 `PurchaseReceiptV2`，带 `contract_id,contract_version,equipment_id,world,price`，`state` 固定 `sale_pending`，`order_state` 固定 `awaiting_payment`；同命令 ID 同请求的重放同为 201）。确定拒绝按 `PurchaseRejectionCodeV2`：`409 stale_version,price_changed,listing_not_active,equipment_committed,custody_unproven,operations_hold,season_closed,command_id_conflict`，`403 self_purchase,bot_party,participant_ineligible`，`503 funding_unavailable`（只用于确定的写前拒绝）。寄售关闭后新购买为 `404 consignment_disabled` 且不落库，关闭前已接受的同 ID 同请求仍按账本返回原回执。未装配购买端口为 `503 consignment_unavailable`；资金 UID 只取数据库中 main 收件就绪会话所绑定的当前 active 邮件凭据的认证 Bot UID，找不到时该次购买同为 `503 consignment_unavailable`、不落回执（不是确定拒绝 `funding_unavailable`）；提交结果未知为 `503 outcome_unknown`，只能以原命令 ID 与原参数重放 |
| `POST /consignment/listings/{listing_id}/relist` | 原卖家及 Public 写守卫（只认 Public 登录会话，受限权利 Cookie 无效）。正文 `command_id,expected_version`。起态为 `held_off_market`，或登记的服务代次、拉黑历史已过时的 `available`（其余在售件拒 `action_not_allowed`） | `200 relisted`（回执 `RelistReceiptV2`，带 L、`price`、新处分代 `generation`（≥2），state 固定 `available`；同命令 ID 同请求的重放同为 200）。拒 `409 stale_version,listing_not_active,equipment_committed,custody_unproven,season_closed,operations_hold,equipment_busy,command_id_conflict`，`403 participant_ineligible,action_not_allowed`，`429 listing_limit_reached`；非本人挂单为 `409 listing_not_active`，挂单不存在时同为 `409 listing_not_active`，不落回执也不写审计，同命令 ID 重放重新求值。重列是新承诺：寄售关闭后新命令为 `404 consignment_disabled` 且不进入写端；关闭前已接受的同 ID 同请求仍按账本只读重放原回执，同 ID 异请求为 `409 command_id_conflict`。未装配为 `503 consignment_unavailable`，回执与请求不符或提交结果未知为 `503 outcome_unknown` |
| `GET /me/consignment/commands/{command_id}` | 原玩家（只认 Public 登录会话，受限权利 Cookie 无效）。路径命令 UUID，无查询参数 | `200 OwnedCommandReceiptV2`：本人 v2 购买、重列、撤回、预约、编辑挂单详情、留言与砍价命令的首次决定。成功时与原写响应的 `data` 逐字段相同；已入账的确定拒绝只给 `schema_version,operation,disposition(rejected),command_id,code,http_status`。非本人、v1 命令与不存在同形 `404 command_not_found`，只代表当次未见：结果未知的客户端先查这里，404 后才原样重放。读取不随寄售开关关闭；缺端口或账本行不自洽为 `503 consignment_unavailable` |
| `PATCH /consignment/listings/{listing_id}/details` | 原卖家及 Public 写守卫。正文 `command_id,expected_version,allow_offers` 与可选 `note`（null 表示清空） | `200 UpdateListingDetailsResponse`（处置 `details_updated` / `unchanged`）。同命令重放返回原结果；取消砍价开关时同事务取消受影响待决砍价。拒 `404 listing_not_found`、`409 stale_version,listing_not_active,command_id_conflict` |
| `GET /consignment/listings/{listing_id}/comments` | 匿名或本人登录会话（公开读受匿名读闸门保护）。路径挂单 UUID | `200 ListingCommentsResponse`：已验证卖家挂单在公开可读状态公开返回全部买家与游客问答线程（含 `thread_id`、`buyer_verified`/`author_verified` 与可选昵称）；非公开状态下仅返回当前登录买家自己的线程。免登录直售挂单或不存在为 `404 listing_not_found` |
| `POST /consignment/listings/{listing_id}/comments` | 本人登录会话或未登录匿名访客，及 Public 写守卫（`Origin` 与限流）。正文 `command_id,body` 与可选 `target_thread_id`（卖家回复必传）、可选 `guest_name`（仅未登录访客可传，已登录传则 `400`） | `201 CreateCommentResponse`（处置 `comment_created`，含 `thread_id` 与可空 `buyer_user_id`）；只追加写入，若双层开关均开则为实名对方或卖家入队 MM 通知。软关闭截止新命令为 `404 consignment_disabled` 且不落库，关闭前已入账的同 ID 重试照常放行；未登录新命令另受每来源一小时独立额度限制，超限为 `429 rate_limited`，已入账重放不扣额度；存在有效运营止售或同件拍卖 lot 碰撞同 `listing_not_active`。拒 `403 comment_not_allowed,participant_ineligible,bot_party`、`404 listing_not_found`、`409 listing_not_active,anonymous_listing_unsupported,command_id_conflict` |
| `GET /consignment/listings/{listing_id}/offers` | 本人登录会话。路径挂单 UUID | `200 ListingOffersResponse`：卖家见全部砍价，买家仅见自己对该挂单的砍价（按过期时刻即时投影 `expired`）。不存在为 `404 listing_not_found` |
| `POST /consignment/listings/{listing_id}/offers` | 买家及 Public 写守卫。正文 `command_id,offered_price` 与可选 `note` | `201 CreateOfferResponse`（处置 `offer_created`，72 小时有效）；双层开关均开时通知卖家。软关闭截止新命令（`404 consignment_disabled`），已入账命令照常重放。拒 `403 self_offer,bot_party,participant_ineligible`、`404 listing_not_found`、`409 offers_disabled,price_not_lower,offer_already_open,equipment_committed,listing_not_active,anonymous_listing_unsupported,command_id_conflict` |
| `GET /me/consignment/offers` | 本人登录会话 | `200 MyOffersResponse`：`received`（收到砍价）与 `sent`（发出砍价）列表 |
| `POST /consignment/offers/{offer_id}/withdraw` | 原买家及 Public 写守卫。正文 `command_id` | `200 OfferTransitionResponse`（处置 `offer_withdrawn`，state `withdrawn`）。软关闭照常允许撤回；撤回不发送通知（卖家在站内看到状态变化）。拒 `403 action_not_allowed`、`404 offer_not_found`、`409 offer_not_pending,offer_expired,command_id_conflict` |
| `POST /consignment/offers/{offer_id}/reject` | 原卖家及 Public 写守卫。正文 `command_id` 与可选 `decision_note` | `200 OfferTransitionResponse`（处置 `offer_rejected`，state `rejected`）。软关闭照常允许拒绝；双层开关均开时通知买家。拒 `403 action_not_allowed`、`404 offer_not_found`、`409 offer_not_pending,offer_expired,command_id_conflict` |
| `POST /consignment/offers/{offer_id}/accept` | 原卖家及 Public 写守卫。正文 `command_id` | 寄售单同事务建 `Sale` 合同并转为 `sale_pending`（`200 AcceptConsignedOfferResponse`，`offer_accepted`）；非寄售单标记 `accepted`（`200 AcceptDirectOfferResponse`，`offer_accepted_direct`），同事务取消其余待决砍价；已有已同意砍价时再同意或新建砍价返回 `409 equipment_committed`。双层开关均开时通知买家。软关闭截止新同意（`404 consignment_disabled`），已入账命令照常重放。拒 `403 action_not_allowed,participant_ineligible,bot_party`、`404 offer_not_found`、`409 offer_not_pending,offer_expired,listing_not_active,operations_hold,custody_unproven,season_closed,equipment_committed,command_id_conflict`、`503 funding_unavailable` |
| `GET /me/consignment/notification-preference` | 本人登录会话 | `200 ConsignmentNotificationPreferenceResponse`：`global_enabled,offers,comments,sales,version` |
| `PUT /me/consignment/notification-preference` | 本人登录会话及 Public 写守卫。正文 `command_id,expected_version,offers,comments,sales` | `200 ConsignmentNotificationPreferenceResponse`：Serializable 事务按版本号与 `command_id` 幂等保存并写审计。版本冲突为 `409 version_conflict`，命令冲突为 `409 command_id_conflict` |
| `GET /me/consignment/positions/{position_id}/loss-case` | 本人（只认 Public 登录会话）。路径 position UUID，无查询参数 | `200 SellerLossCaseV2`：恰为 `position_id,loss_case_id,state(opened\|reviewing\|closed),recorded_at,receipt_id` 五个字段，不含私有说明、证据来源与摘要或任何金额。非本人与不存在同形 `404 listing_not_found`。读取不随寄售开关关闭；缺端口为 `503 consignment_unavailable` |
| `GET /me/consignment/orders` | 本人。可选 `role(buyer\|seller),world,state,page,page_size`；`state` 取 `awaiting_payment,awaiting_handoff,awaiting_payout,refunding,withdrawing,completed,cancelled,reconcile` | `200 ListingPage<OrderV2>`，只含本人作为买家或卖家的订单，金额按角色省略，响应不含预约码、装备 key、对方账号与原信正文。读取不随寄售开关关闭；缺端口为 `503 consignment_unavailable`。带 `state` 时在同一快照内先核对本人范围内的合同是否都有当前口径的[订单持久行](database.md#寄售订单持久行迁移-000156)：是则按持久行在 SQL 里筛选、计数与分页，只投影页内订单，与请求的订单态不一致（持久行过期）时失败关闭为 `503 consignment_unavailable`；否则回退为全量扫描候选并在领域投影上过滤。索引路径不逐份投影，但范围核对、计数与排序仍随范围内合同数线性增长，常数远小于逐份投影的回退路径；`role` 缺省时按“买家或卖家”之一过滤，不走卖家索引，范围核对与取页都扫描全部合同，耗时随全站合同数线性增长（`role=seller` 走卖家索引）。读快照单条语句 5 秒上限到期为 `503 consignment_unavailable`，外层请求预算先到期为 `504 timeout` |
| `GET /me/consignment/orders/{contract_id}` | 本人。路径合同 UUID | `200 OrderV2`。非本人与不存在同形 `404 listing_not_found`。读取不随寄售开关关闭 |
| `GET /admin/consignment/orders` | Admin 会话。可选 `world,state,page,page_size` | `200 ListingPage<AdminOrderV2>`，含买卖双方与完整金额，只含 ID、阶段码、金额、摘要与时刻。读取不随寄售开关关闭；缺端口为 `503 consignment_unavailable`。带 `state` 时在同一快照内先核对范围内的合同是否都有当前口径的[订单持久行](database.md#寄售订单持久行迁移-000156)：是则按持久行在 SQL 里筛选、计数与分页，只投影页内订单，与请求的订单态不一致（持久行过期）时失败关闭为 `503 consignment_unavailable`；否则回退为全量扫描候选并在领域投影上过滤。两条路径的耗时都随合同累计数线性增长：索引路径不逐份投影，范围核对、计数与排序的常数远小于逐份投影的回退路径。都受 Admin 读超时（2 秒）约束，超时同为 `503 consignment_unavailable`（外层请求预算先到期为 `504 timeout`） |
| `GET /admin/consignment/orders/{contract_id}` | Admin 会话。路径合同 UUID | `200 AdminOrderV2`；不存在为 `404 listing_not_found`。拒绝含百分号编码的路径 |
| `GET /admin/consignment/orders/{contract_id}/evidence` | Admin 会话。可选 `page,page_size,include` | `200 OrderEvidencePageV2`：订单阶段事件的只追加证据分页，只含 ID、阶段码、金额、摘要与时刻。已作废的派发尝试不列为 `attempt` 条目（作废见[docs/contracts/database.md](database.md#寄售市场)的“派发作废”）。缺省响应保持已发布的字段集合；`include=return_evidence`（现行页面总是携带）给每个 `return_take` 条目附带 `return_evidence` 对象：资产腿 `leg`（`original,carrier,cash_refund,cash_payout,cash_principal`）、可空的 `consumption_id`（仅 `state=consumed` 时有值）与可空的 `disposition_id`。它们与原有的 `intake_id` 是下文处置动作的依据 ID 来源，各动作要求的腿见 resolve 行。`include` 的其他取值（含空值、大小写不同与逗号列表）或重复出现为 `400 invalid_query`；回滚到不认识该参数的服务端后，新页面这次读取同为 `400 invalid_query`，按构建号提示刷新后恢复 |
| `POST /admin/consignment/orders/{contract_id}/recheck` | Admin 写守卫。正文 `command_id,expected_version` | `202 recheck_queued`，带 `command_id,contract_id,contract_version,work_id`：只追加一条持久复核工作，不改订单状态、不排任何 POST。拒 `409 stale_version,command_id_conflict`，`404 listing_not_found`；处理器未确认为 `503 outcome_unknown`，只能原样重试。复核与下一行的处置都是对既有订单的续办，不随寄售开关关闭 |
| `POST /admin/consignment/orders/{contract_id}/resolve` | Admin 写守卫。正文 `command_id,expected_version,action,evidence_id`；`action` 是闭集 `cancel_unpaid,refund_returned,refund_lost,refund_season,retain_entitlement,redispatch_original`。`evidence_id` 的含义随动作而异：`refund_lost` 是灭失证明 ID（`consignment_loss_proofs.proof_id`，须属于该合同的 position）；`refund_returned` 是原件腿退件消费 ID（`consignment_return_consumptions.id`，须属于该合同）；`refund_season` 是该合同的 position ID（该 position 已有 `season_ended` 代管事件；季末是 position 终态、每个 position 至多一条，所以 position ID 能唯一指认，而季末事件按约束不带邮件证明 ID）；`cancel_unpaid` 与 `retain_entitlement` 是该合同的退回处置 ID（`consignment_return_dispositions.disposition_id`，前者要求买方权为 `close_at_limit/terminate_unpaid`，后者要求现金退款或卖款腿且其精确 Take 已回补）；`redispatch_original` 是上一轮原件腿退件接管 ID（`consignment_return_intakes.id`，须已消费封闭且尚无更新的轮）。证据一律按所属合同核对，别的合同的真实证据同样被拒 | `200 resolution_recorded`，带 `command_id,contract_id,contract_version,action,resolution_id`（退款类、`cancel_unpaid`、`retain_entitlement`）；`202 redispatch_queued`，带 `dispatch_id`（只排队紧接的新轮，不开轮、不发 POST）。退款类的资金转换、`refund_closed` 封闭事实、处置记录、订单阶段事件与回执在同一事务提交。拒 `409 stale_version,evidence_unproven,evidence_conflict,opposite_payment_open,disposition_conflict,command_id_conflict`，`403 action_not_allowed`，`404 listing_not_found`；处理器未确认为 `503 outcome_unknown`，只能原样重试 |
| `GET /admin/consignment/positions/{position_id}/loss-case` | Admin 会话。路径 position UUID | `200 AdminLossCase`；不存在为 `404 listing_not_found`。读取不随寄售开关关闭；缺端口为 `503 consignment_unavailable` |
| `POST /admin/consignment/positions/{position_id}/loss-proofs` | Admin 写守卫。正文字段闭集 `command_id`（UUIDv4）`,source_kind`（1–64 字节安全单行文本）`,observation_ref`（1–128 字节）`,last_known_ref`（1–256 字节）`,private_note`（规范私有说明，只进审计，不回显）；观察身份与最后确定位置拒装备链接与 key 形状，字段或形状不符为 `400 invalid_request`。三个摘要由存储在锁内从代管事件与派发事实推导，不收自请求 | `200 loss_proof_recorded`（回执 `LossProofReceipt`：`schema_version,operation,disposition,command_id,position_id,proof_id,proof_digest`；只追加证据，不改变 position；同命令 ID 同请求的重放、同来源同观察且内容一致的重录都回原证据）。拒 `409 evidence_unproven`（来源属空库存、缺 MID、说明文字，或推导所需事实不全、不能排除在途或已交接），`409 evidence_conflict`（同来源同观察内容矛盾，不覆盖原证据），`409 command_id_conflict`，`409 source_mismatch`（position 不存在）；处理器 5 秒内未确认为 `503 outcome_unknown`（外层先到期为 `504 timeout`），只能原样重试。证据是灭失确认的前提，不随寄售开关关闭；`proof_id` 供下一行灭失确认与订单 `refund_lost` 引用 |
| `POST /admin/consignment/positions/{position_id}/confirm-loss` | Admin 写守卫。正文 `command_id,expected_version`（position 版本）`,proof_id,reason`（规范私有说明，只进审计，不回显；字段闭集，没有金额、退款或赔款字段） | `200 position_loss_recorded`（回执 `PositionLossReceipt`：L、state 固定 `closed`、`position_id,position_version,loss_fact_id,loss_case_id,seller_receipt_id`，无合同或退款字段；同命令 ID 同请求的重放同为 200）。拒 `409 stale_version,source_mismatch,command_id_conflict`，`403 action_not_allowed`（含当前代仍有买方权责），`409 evidence_unproven`（证据不足）；当前代买方权责无法查清时确定拒绝为 `409 evidence_conflict`：不做状态迁移，保留占用与买卖双方责任，同事务写该 position 的核对案（`consignment_loss_reconciles`）与运维告警信号，同 ID 重放回原拒绝，补证后以新命令办结。处理器 5 秒内未确认为 `503 outcome_unknown`（外层先到期为 `504 timeout`），只能原样重试。灭失办结既有代管件，不随寄售开关关闭 |
| `POST /admin/consignment/positions/{position_id}/loss-case/outcomes` | Admin 写守卫。正文 `command_id,case_id,expected_case_version,outcome(reviewing\|closed),basis_id,private_note`（字段闭集，没有金额、付款或发行字段） | `200 case_outcome_recorded`（回执 `LossCaseOutcomeReceipt`）。拒 `409 stale_version,source_mismatch,command_id_conflict`，`403 action_not_allowed`；处理器 5 秒内未确认为 `503 outcome_unknown`（外层先到期为 `504 timeout`），只能原样重试。人工结果只是对既有案件的续办，不随寄售开关关闭 |

### 受限权利（v2）

受限权利给没有登录会话的权利人：按游戏角色名找回、以挑战码核验，再以短期权利会话续办订单、领取装备或款项、取回代管件。路径相对于 `/api/v2/consignment/rights`，六条路由**不经 `private_identity`**（没有 `auction_public_session`），也**不读寄售激活开关**：软关闭只截止新承诺，持有人续办旧权利照常。变更请求先过 Public 来源守卫与变更限流，再读取 Cookie、解码正文；两条 `GET` 读取路由受匿名读闸门约束，超限返回 `429 rate_limited` 或 `429 read_busy`。所有响应 `Cache-Control: no-store`。

两枚 Cookie 都限定 `Path=/api/v2/consignment/rights`，属性为 `HttpOnly; Secure; SameSite=Strict`：`hv_right_browser`（浏览器绑定随机量，400 天；缺失时由找回、挑战、核验三个命令签发，且无论成功失败都带同一枚，使各分支同形）与 `hv_right`（权利会话令牌，固定 10 分钟、轮换不延寿，只由核验成功签发，正文不含令牌）。真实、虚拟与未匹配目标共用同一响应形状，不泄露目标是否存在。

| 方法与路径 | 输入 | 行为 |
| --- | --- | --- |
| `POST /locators` | 正文 `command_id,game_identity,world` | `202 { challenge_id, expires_at }`；挑战码经通知送达，不在响应里。每个世界的每个角色 10 分钟内至多发出一封通知，额度与 `POST /challenges` 共用且不区分发起方：窗口内的其余请求仍是同形 `202`，但不发信，返回的挑战无法通过核验。第三方可凭公开角色名占用额度，权利人在该窗口内的请求不会再发信；无法登录的权利人在窗口内应联系运营（取舍见[业务规则](../business-rules.md#寄售市场)） |
| `POST /challenges` | 正文 `command_id,right_locator`（`R1-` 加 43 个 base64url 字符） | `202 { challenge_id, expires_at }`，同形；与 `POST /locators` 共用同一通知额度 |
| `POST /verify` | 正文 `command_id,challenge_id,code` | `200 { right_id, right_version, expires_at }` 并签发 `hv_right`。挑战无效或过期为 `403 challenge_invalid` |
| `GET /current` | 两枚 Cookie；无查询参数 | `200 RightViewV2`：`right_id,right_version,kind,world,target,allowed_actions`。缺 Cookie、格式错误或会话失效为 `401 unauthenticated`，过期为 `409 right_expired`。`withdraw_held` 的 `allowed_actions` 随 position 当前状态实时核对：不在 `in_custody` 时为空 |
| `POST /current/claim` | 两枚 Cookie；正文 `command_id,expected_version,action`（`continue_order,claim_equipment,claim_payment,withdraw_held`） | `202 claim_accepted`；另一命令已在履约或已完成为 `200 already_fulfilling/already_completed`。拒 `403 action_not_allowed`、`409 stale_version`、`409 command_id_conflict`。认证先于命令仲裁与正文解码。`withdraw_held` 另按 position 当前状态核对：已到终态（`handed_over`、`season_ended`、`lost`）时先在同事务追加 `fulfilled` / `expired` 版本，再按上述既有码拒绝；暂不在 `in_custody`（已被订单占用、在途或核对中）时为 `403 action_not_allowed`，不追加版本 |
| `GET /current/commands/{command_id}` | 两枚 Cookie；路径命令 UUID | `200` 原续办回执；不存在为 `404 command_not_found` |

错误码：`400 invalid_request`；预算耗尽为 `429 rate_limited`（按浏览器绑定与来源地址计预算，与目标是否真实无关）；用例端口缺失、密码能力缺失或存储不可用为 `503 rights_unavailable`（缺密码能力时找回、发码、核验失败关闭）。数据密钥轮换后，进行中的挑战失效，持有人需重新申请。

### 参数与错误优先级

- 匿名读取先校验参数，再判断开关及读取端口。本人及 Admin 先过身份守卫，再校验参数。写请求先过写守卫，随后校验查询串、路径与正文，再交给用例。所有查询参数均为闭集。未知键、重复键、非法值，以及无查询参数的路由收到非空查询串，均为 `400 invalid_query`。路径挂单或命令 UUID 形状错误分别为 `400 invalid_listing_id`、`400 invalid_command_id`。挂单、命令、卖家 UUID 使用带连字符的小写非零格式。Admin 详情和下架还拒绝含百分号编码的路径。
- `world` 取 `main` 或 `isekai`，`mode` 取 `direct` 或 `consigned`。本人及 Admin 的 `state` 匹配有效态，取 `resolving`、`displayed`、`awaiting_deposit`、`rejected`、`expired`、`closed`（v2 读接口另可取 `deposit_accepted`、`available`、`sale_pending`、`held_off_market`、`withdrawal_pending`）。Admin 的 `seller_user_id` 精确匹配。目录 `category` 为逗号分隔的规范分类文本，单个值即旧写法：每项最多 128 UTF-8 字节、精确匹配，命中任一项即入选；重复项去重，空项、非法项或超过 7 项（装备分类闭集大小）按 `invalid_query` 失败关闭。`q` 为最多 80 个 Unicode 字符的规范单行文本，与价格历史的 `name` 同口径分词：按空白或英文逗号拆成片段并丢弃空片段，每段最多 128 UTF-8 字节；各片段都须是同一字段（名称，或别名）的不区分大小写字面子串，不跨字段拼凑，`%`、`_`、`\` 按普通字符处理。没有片段或超过 8 个片段按 `invalid_query` 失败关闭，不截断。v1 与 v2 目录语义相同。解码后的 `category` 或 `q` 含 `://`、`/equip/`、`/equip?`、`key=` 任一片段时按 ASCII 不区分大小写拒绝。客户端同样拒绝，既不写地址栏，也不发出该请求。
- 页码默认 1，页长默认 20，接受 `1..=200`，且 `(page−1)*page_size` 不超过 10000。Public 页面预设 10、20、50、100，自定义页长如 37 也有效。各列表按 `updated_at DESC,id DESC` 排序，行和 `total` 来自同一读快照，翻页取得新快照。合法越尾空页仍为 200，并返回实际总数。`total ≥ offset + 条数` 仅约束非空页。
- 写入接受 4 KiB 以内的 `application/json`，字段闭集。超限为 `413 body_too_large`，媒体类型错误为 `415 unsupported_media_type`。畸形 JSON（含非法 Unicode 转义）、未知或重复字段、非正或非安全整数版本等为 `400 invalid_listing_request`，另按字段区分 `invalid_command_id`、`invalid_equipment_url`、`invalid_price`、`invalid_reason`。标价为 `1..=1000000000` 的 JSON 整数字面量，预期费率为 `0..=9999` 的 JSON 整数字面量。下架私有说明须为 1–256 UTF-8 字节的规范单行文本，并通过已知装备链接和凭据形态筛查。
- 已挂载路径的其余方法返回 `405 method_not_allowed` 及 `Allow`。JSON GET 不接受 HEAD，HEAD 的 405 无正文。

### 身份、重放与缓存

- Public 私有读用 `auction_public_session` Cookie，带 Cookie 但反复认证失败的来源会在查库前得到 `429 rate_limited`（见上文 429 行）；写先经 mutation 限流与 Origin 守卫，再认证 Cookie。Solid 每次私有读写都发送 `x-auction-expected-user-id`。头无效为 `400 invalid_expected_user_id`，会话换号为 `409 session_changed`。Admin 读检查会话和 CSRF Cookie，写依次检查限流、Origin、`x-csrf-token` 与 Cookie 的匹配、会话。原守卫的 `401 unauthenticated`、`403 origin_forbidden`、`403 csrf_invalid`、带 `Retry-After` 的 `429 rate_limited` 和依赖故障 `503 storage_unavailable` 原样保留。
- 写 actor 取自已认证会话。账本在寄售命令空间仲裁 `command_id`，先比较 actor、操作、目标与规范参数，再执行首次命令的开关、归属、资格、费率、版本与状态规则。相同请求跨停用仍重放首次业务状态码、业务码、数据与消息。相同 ID 异请求或不同 actor 为 `409 command_id_conflict`，不返回原回执。本人回执查询的外层 200 仅表示查到，须读取 `http_status` 与 `code` 确定首次业务结果。四个写命令将规范化的 `request_id` 用于审计关联，摘要与重放比较不包含请求号。
- 有效请求缺读端口、账本、密钥或登记工作能力时返回 `503 consignment_unavailable`。关闭时匿名目录不访问存储，本人读、Admin 读及写命令重放仍需要各自的依赖。处理器返回的 `503 outcome_unknown` 与共享 HTTP 边界返回的 `504 timeout` 对写请求具有相同语义。客户端对可信拒绝白名单以外的写失败保留未决状态，要重试须使用原命令 ID、原目标及原参数。
- 成功外壳为 `{code,message,data}`，`200` 为 `ok`，`201` 为 `created`（v2 购买与预约签发），`202` 为 `accepted`。错误外壳为 `{code,message,data:null,request_id}`，重放时本次响应的关联号可变化。匿名公开 `GET /consignment/status`（v1 与 v2）与 v2 `GET /consignment/listings*` 成功响应使用[公开目录短缓存与强 ETag](#缓存头)，私有 `/me`、`/admin`、免登录命令回执及全部写响应（含错误与 404）使用 `Cache-Control: no-store`。它们由共享 `HttpBoundary` 补齐请求关联、安全头及 CDN 缓存策略。

### 浏览器入口

| 站点 | 路径 | Solid 页面 |
| --- | --- | --- |
| Public | `/consignment` | 装备挂单目录；只有 Solid 提供 |
| Public | `/consignment/new` | 登记装备；只有 Solid 提供 |
| Public | `/consignment/offers` | 我的砍价（收到与发出的砍价列表）；只有 Solid 提供 |
| Public | `/consignment/me` | 本人挂单列表；只有 Solid 提供 |
| Public | `/consignment/me/{listing_id}` | 本人挂单详情；只有 Solid 提供 |
| Public | `/consignment/me/{listing_id}/deposit-instructions` | 本人寄件指引；只有 Solid 提供 |
| Public | `/consignment/listings/{listing_id}` | 公开挂单详情；只有 Solid 提供 |
| Admin | `/consignment` | 运营挂单列表；只有 Solid 提供 |
| Admin | `/consignment/listings/{listing_id}` | 运营挂单详情及允许的下架操作；只有 Solid 提供 |
| Admin | `/consignment/deposits/{quarantine_id}` | 邮件隔离详情；只有 Solid 提供 |
| Public | `/consignment/listings/{listing_id}/purchase` | 购买确认；只有 Solid 提供 |
| Public | `/consignment/orders` | 本人订单列表；只有 Solid 提供 |
| Public | `/consignment/orders/{contract_id}` | 本人订单详情；只有 Solid 提供 |
| Public | `/consignment/rights` | 受限权利找回与续办；只有 Solid 提供，无需登录 |
| Public | `/consignment/me/{listing_id}/relist` | 重列；只有 Solid 提供 |
| Public | `/consignment/loss/{position_id}` | 损失回执；只有 Solid 提供 |
| Admin | `/consignment/orders` | 运营订单列表；只有 Solid 提供 |
| Admin | `/consignment/orders/{contract_id}` | 运营订单详情与证据；只有 Solid 提供 |
| Admin | `/consignment/positions/{position_id}/loss-case` | 损失案件；只有 Solid 提供 |

`/consignment` 前缀下的全部页面（含上表新增）都是独立入口：旧壳没有这些页面，回切旧壳后它们仍由独立入口的 Solid 构建提供。参数段必须是规范 UUID，否则不给 SPA 入口。重列页与损失回执页读取的 API 分别是上文 v2 表中的 `POST /consignment/listings/{listing_id}/relist` 与 `GET /me/consignment/positions/{position_id}/loss-case`。

`listing_id` 必须是单个带连字符的小写非零 UUID 段。批准路径有内嵌资源时返回对应站点的 SPA 入口，缺资源返回 503，未知路径返回 404。`/api/…` 只提供 API 响应。首次设置不提供表内的页面或寄售 API。尾斜杠按既有约定规范化，见[浏览器页面](#浏览器页面)。

服务开关不改变浏览器入口响应。挂单页面由 Solid 页面提供。Public 的寄件指引与 Admin 的隔离详情是 v2 直达页。Public 按状态接口结果显示导航和登记能力，关闭时目录、登记和公开详情显示关闭状态，本人页面仍可在认证后直达。认证后的 Admin 可直达列表、详情与隔离查询历史。Admin 目前没有服务开关投影，寄售菜单常显，页面按 API 结果显示，服务关闭时菜单不隐藏。

## 首次设置（auction-setup）

只在首次设置服务中存在，需请求头 `x-setup-token`（启动时打印的一次性令牌），请求体上限 8 KiB。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/v1/setup/verify` | 校验令牌 |
| POST | `/api/v1/setup/validate` | 校验表单并试连数据库 |
| POST | `/api/v1/setup/complete` | 生成并发布配置目录 |

浏览器入口为 `/setup`，仅另提供存在的 `/index.html`、`/favicon.ico` 与 `/assets/` 下资源；其余路径返回 404。`/assets/` 下另有带指纹的 Fluent 译文资源（Solid 为 `<lang>-<hash>.ftl`，回切的旧 Dioxus 壳为 `<lang>-dxh<hash>.ftl`）：浏览器只内嵌各 surface 的默认语言，其余语言按 `hv.lang` 按需取回，加载失败保持当前语言并提示。静态资源编码协商遵循[缓存头](#缓存头)中的规则。首次设置的 CSP、入口 `Link` 与静态资源回退都随 Admin 页面的脚本策略（由装配根传入的 `WebScriptPolicy` 选择）；首次设置的全部响应仍然禁止缓存。首次设置使用独立的 `SetupResponse` / `SetupErrorResponse`，成功字段为 `status` 与 `initialize_and_start`；正式 Admin 不挂载这三个写接口。

合并部署的 `complete` 要求 `confirm_initialize = true` 和恰好一个 `x-setup-confirm-target` 请求头。该头按 `application/x-www-form-urlencoded` 编码确认时的三项，依次为 `host`、十进制 `port` 和 `name`，例如 `host=127.0.0.1&port=5432&name=auction`。改变其中任一项须重新确认。试连及写配置前，服务端将头值与提交正文中三项按同一格式编码的值核对。缺失、重复、格式错误或目标不一致时返回 400 `setup_confirmation_required`。确认只包含这三项，账号和口令仍仅随配置正文提交。配置发布后，服务端把确认的目标随完成结果交给监管进程。监管进程须再次比对重读的服务配置和实际用于迁移的 owner 连接目标，匹配后才初始化专用空库并启动角色。

## 三角色附加指标出口（loopback TCP）

Public/Admin/Worker 可在业务 listener、control socket 之外启用独立出口，只提供 `GET / HEAD /metrics`，不挂载健康、控制、业务或 Web 资源路由；未知路径返回 404，请求标识等通用 HTTP 校验仍生效。有效 `metrics.enabled = true` 且填写本角色的 `*_loopback_listen_address` 才监听，省略即关闭；地址校验见[ops/config/README.md#commontoml](../../ops/config/README.md#commontoml)。

新出口复用 Public/Admin 业务 `/metrics` 的 HTTP 边界与渲染函数，转发头拒绝、方法语义、query 与编码失败的响应见上文[指标出口](#指标出口)。三角色新出口均使用 common 的 `reject_forwarded_requests`；Admin runtime 仍只覆盖 enabled，不覆盖地址或拒绝策略。

绑定/服务失败仅以固定类别 ERROR 降级采集，不改变业务 readiness。删除对应地址并重启即关闭新出口，原 listener/control 的指标路径保留。Worker control 继续按原 peer UID/GID 授权，不使用新出口的转发拒绝策略。示例、安装和 SSH 隧道见[ops/README.md#指标](../../ops/README.md#指标)。

## Worker control（Unix socket）

只在 Worker 的 control socket 上提供，按 peer UID/GID allowlist 授权，见[crates/auction-jobs/README.md#worker-control](../../crates/auction-jobs/README.md#worker-control)。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/v1/health/live` | 存活 |
| GET | `/v1/health/ready` | 调度运行时已开始服务且未排空，并且数据库就绪探针（与 Public/Admin `/health/ready` 同一判定）通过；无数据库骨架只看进程状态 |
| GET | `/v1/status` | 版本与轮询器数量等安全状态；`ready` 与 `/v1/health/ready` 同一判定（进程服务中且数据库就绪探针通过） |
| GET | `/v1/mail/progress` | 各邮箱轮询进度 |
| GET | `/v1/external-accounts` | Worker 进程内外部账号快照（邮件忙碌与时长、请求门等待次数/累计秒、请求/成功/失败时间、论坛请求与写入未知、维护轮次状态）；未装配时返回 `503 capability_unavailable`，不含凭据、Cookie、URL 或页面正文 |
| POST | `/v1/mail/polls:trigger` | 触发一次邮件轮询 |
| POST | `/v1/equipment/reads` | Admin 手工装备 URL 读取代为执行；请求只含 `world_id` 与公开装备链接 |
| POST | `/v1/mail/sent:lookup` | CLI `mail inspect-sent` 的 Sent 只读核查代为执行 |
| POST | `/v1/recovery/external:scan` | 恢复后核对在全局暂停下只读扫描 Sent、Read Mail 与指定论坛主题；请求不含凭据，Sent 列表项、Read Mail 项与 Sent 详情均以 `world` + MID 标识，列表字段截断，论坛结果只含楼层身份 |
| POST | `/v1/credentials/mail:check` | Admin 邮件 Cookie 在线校验代为执行；请求只含 `credential_id` 与 `expected_state_version`，响应只含回显的凭据 ID、状态版本与逐世界 `world`/`status`，不含 Cookie、余额或页面正文 |
| GET | `/metrics` | Worker 指标 |

装备与 Sent 核查路由在 Worker 未装配对应能力时返回 `501 capability_unavailable`，主动暂停期间返回 `409 paused`（请求不发往远端），超时为 `504`；单次读取仍受 Worker 自己的 fetch 预算约束，Admin/CLI 不得回退到本地直连。恢复核对是唯一在暂停下执行的读取：未暂停时返回 `409 not_paused`（请求不发往远端），暂停期间只读且不执行 Send/Take/Return，响应在扫描期间暂停被解除时标记 `status=partial` 与 `external_access_resumed`，调用方不得据此隔离。

邮件凭据检查由 Worker 按 ID 打开数据库信封并前后复核版本，经与邮件循环共用请求门、在途锁与账号忙熔断的客户端读取余额页：账号忙窗口内不发网络，成功不清除忙碌；同时最多一个检查，总预算 12 秒。未装配执行器（未启用 MoogleMail 或未配置 `credential_data_key`）时返回 `501 capability_unavailable`；版本冲突 `409 version_conflict`（`data.current_version`）、凭据不存在 `404 not_found`、请求无效 `400 invalid_command_id`、已有检查在执行或上一次检查已发出的探测尚未走完时 `429 busy`；主动暂停（含检查进行中生效：排队中的探测、尚未开始的世界，以及取得在途锁后在发出前复核到暂停的探测都不再发出）与其他失败为 `503 capability_unavailable`，超时 `504`。每个世界的探测分两段：发出前的排队（请求门、在途锁、账号忙与 owner 复核）随检查被取消或单个世界 5 秒预算到期撤票退出，不在后台补发；已发出的探测在 Worker 内走完，在途锁持有到远端回应或客户端超时，检查名额也保留到它结束，因此后台探测只属于一个检查。单次持锁的名义预算约为 `T + 1` 秒（`T` 为 `request_timeout_seconds`，默认 15 秒，有效配置下最大 299 秒；1 秒是取得锁后 owner 探测的上限），另有同步处理与调度开销；请求门排队不在这个 HTTP 预算内。客户端超时只说明 Worker 放弃了这次请求，不能证明远端已停止处理，因此只保证 Worker 侧同账号的物理请求串行，不保证远端绝不重叠。Admin 只把业务拒绝映射回原错误，其余一律报暂不可用，不回退本地直连。

## 浏览器页面

下列规范路径返回各自的 SPA `index.html`。GET 或 HEAD 若去掉恰好一个尾斜杠后命中同一端的页面白名单，则返回 308，`Location` 使用该规范路径并原样保留查询串，片段由浏览器继承。重定向使用 `Cache-Control: no-cache`。根路径 `/` 直接提供入口，双斜杠、点段、编码斜杠、非页面路径及其他方法沿用各自原有响应。未知路径返回 404；内嵌页面资源（`web-embed`）缺失时规范页面路径返回 503。

| Public 路径 | 页面 |
| --- | --- |
| `/`、`/auction` | 当前拍卖看板 |
| `/auctions` | 历史拍卖 |
| `/lots/{lot_code}` | 拍品直达链接，没有独立页面。参数是拍品 UUID 时（被超提醒里的 `View the lot` 链接）：读出拍品所在的世界、场次、分类与页码，无历史记录地跳到看板的那一页并打开该拍品的详情抽屉——目录当前页有这一行时由行打开（出价、标记入口照常），否则打开只读抽屉；进行中的场次落到该世界的首页，往期场次带 `auction`。其余取值（旧书签、早期提醒里的 lot 代码）跳回拍卖看板并保留查询参数 |
| `/bidlog` | 出价日志 |
| `/fulfillment` | 履约进度 |
| `/history` | 成交价格历史。默认没有任何有效筛选条件或条件非法/重复时不发起查询，展示搜索引导。起止时间按 UTC 日期筛选，成交时间以 UTC+8 显示，筛选面板写明两者口径 |
| `/login` | 登录 |
| `/me`、`/account` | 我的 |
| `/rules` | 规则 |
| `/about` | 关于 |
| `/feedback` | 反馈：提交问题或建议。未登录且本部署未开放访客提交时显示登录引导；访客表单另有选填的称呼。结果未知时锁定表单，只允许原样重试或放弃后重新填写。会话读取失败时保留表单并暂停发送，确认换号或退出后清空 |
| `/blacklist` | 黑名单 |
| `/compensation-pool`、`/compensation` | 补偿池 |
| `/forum` | 论坛同步 |
| `/status` | 服务说明 |
| `/settings` | 设置（语言与主题，只保存在浏览器本机）。只有 Solid 实现提供这个页面；Rust 实现没有对应路由，进入后按未匹配路径回到拍卖看板 |

| Admin 路径 | 页面 |
| --- | --- |
| `/`（别名 `/dashboard`、已登录时的 `/login`） | 仪表盘 |
| `/auctions`（别名 `/auction`） | 拍卖场次 |
| `/auctions/{auction_id}/lots` | lot 列表 |
| `/mails`（别名 `/mail`） | 收件审核 |
| `/cookies`（别名 `/credentials`） | Cookie 池 |
| `/users` | 用户与 Key |
| `/renames` | 改名回滚 |
| `/deliveries`（别名 `/delivery`） | 投递队列；可按投递 ID 直接定位详情 |
| `/deliveries/{delivery_id}` | 投递详情：冻结 Send/Take 尝试、可引用 Sent 证据、领取状态、追加式处置、来源义务与恢复，以及人工 Sent 证明入口 |
| `/player-support` | 玩家支持：按用户名/用户 ID 或参考编号只读汇总出价、成交、义务、投递与通知（含退役与抑制原因），入口与结果同步到 `user`/`reference` query |
| `/outbox` | 实时事件 |
| `/settlement` | 结算报表 |
| `/settlement-returns` | 结算退件：按案件列出被拒收或过期退回的货款、退款与流拍/撤拍寄回（含隔离记录），筛选与页码同步到 `scope`/`status`/`match_state`/`obligation_kind`/`world`/`page` query；侧栏显示未结案退件待办数 |
| `/settlement-returns/{return_id}` | 结算退件详情：资产位置、事件、派发链、领回（Take）、代管、允许动作与阻断原因（待重新核验而核验能力不可用、待领回而领回能力不可用时另有说明），以及确认后提交的处理命令 |
| `/config` | 参数配置 |
| `/rules-content`（别名 `/rules`） | 规则内容 |
| `/about-content` | 关于内容 |
| `/alerts` | 告警台：活动/历史告警（状态与页码同步到 `status`/`page` query，每页数量同步到 `page_size`）、确认与静默、处置手册锚点；侧栏显示活动告警待办数 |
| `/feedback` | 用户反馈：按状态分页列出玩家提交的问题与建议（状态与页码同步到 `status`/`page` query，每页数量同步到 `page_size`），可标记已处理或不采纳并留内部备注；侧栏显示未处置反馈待办数 |
| `/audit` | 审计日志。新生成的链接用含偏移的 RFC 3339 时刻保存 `from`、`to`，输入框按浏览器时区显示；旧链接中不带偏移的值沿用打开链接时的浏览器时区 |
| `/status` | 服务说明 |

带参数的路径段不得为空、`.`、`..`，不得含控制字符、`/`、`\` 或 `%`。寄售市场页面见[浏览器入口](#浏览器入口)。
