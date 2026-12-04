# auction-web-admin

[docs/README.md](../../docs/README.md) · [crates/auction-web-admin/DESIGN.md](DESIGN.md) · [docs/contracts/routes.md](../../docs/contracts/routes.md) · [apps/auction-admin-api/README.md](../../apps/auction-admin-api/README.md)

管理后台的 Rust 默认实现：Dioxus 0.7 客户端渲染（CSR）WASM 应用，由 `auction-admin-api` 的 `web-embed` 构建内嵌并同源提供。另有 `web/admin` 的 TypeScript + SolidJS 实现，由 `web-solid` 内嵌；两套实现共用样式与译文，但各有独立的组件树与路由。与公开站点也是相互独立的 surface：不复用 Public 组件，也不导入存储、配置或凭据访问代码。界面默认简体中文。

## 登录与会话

- 登录表单以 HTTP Basic 方式把 actor 与 secret 提交到 `POST /api/v1/admin/session`；二者来自 Admin 敏感配置的 `admin_actor` / `admin_secret`（未配置时 Admin 无法登录）。
- 成功后服务端下发 HttpOnly 会话 Cookie 与 CSRF Cookie，并在会话 DTO 中返回 CSRF token；前端使用 DTO 中的 token。已认证的业务写入及退出在 `x-csrf-token` 头回传该值；登录和首次部署使用各自的认证路径。
- 空闲截止只由人工活动续期和已通过守卫的写请求推进。认证外壳合并鼠标、键盘、滚轮与触摸输入。合并间隔取最近一次登录或续期回执中的剩余时长的三分之一，限制在 5 至 60 秒。剩余时长取空闲和绝对截止中的较早者减去 `server_time`。续期被限流时，保留 POST 发出后记录的人工操作，只在 `Retry-After` 允许且能赶在会话截止前安排续期；无此响应头时按最近的合并间隔退避，尚无合并间隔时等 5 秒。CSRF 不匹配或续期结果未知触发一次有超时预算的只读复核，即使当时已关闭写门禁也会复核。到期检查与恢复可见时也通过只读 GET 复核，计时使用会话 DTO 的服务端剩余时长和浏览器单调时钟。会话字段见[docs/contracts/routes.md#admin-api](../../docs/contracts/routes.md#admin-api)。
- 外壳读取 `/health/ready`，并在每次站内路由切换时重读（服务端就绪检查有 1 秒缓存，不另起后台轮询）；顶栏徽标以颜色和文案区分检查中、就绪与降级。
- 认证外壳的状态机管理检查、已认证、退出、暂时不可用与未登录。只有已认证状态允许写入，例行 GET 在途时可保留同代会话的写许可。每次业务写入仍先经 `fetch_csrf_token` 核对 actor 与 CSRF。退出控件上的输入跳过活动上报，点击退出同步关闭写许可并取消尚未发出的续期，写许可在处理退出回执之前保持关闭。退出遇到限流、CSRF 不匹配或结果未知时执行只读复核。临时读取失败保留上次确认的认证宿主草稿与未决命令。
- 请求前后的 CSRF Cookie 代际只在内存中核对。旧代际回执作废并按当前 Cookie 重读，已失效的旧宿主同时卸载。服务器为成功退出清除 Cookie，观察到另一代 Cookie 时仍按旧回执处理。同代退出成功只发送一次固定的会话结束通知，确认本代会话失效也会通知。收到通知立即卸载认证子树，以当前 Cookie 的只读复核决定显示登录页或重新挂载认证页面。退出期间收到的通知在处理 DELETE 回执后合并为一次复核。
- 恢复可见或主动复核时，外壳先检查可读的 CSRF Cookie，再合并在途读取。Cookie 换代或消失会关闭写入并收起外壳和用户页的一次性 Key 对话框，保留草稿、未决项和回执。同代 GET 再次确认相同 actor 与 CSRF token 后，操作员可重新打开 Key。可信的未认证回执或身份变更会卸载旧宿主。
  - GET 实际发送时再次检查 Cookie。旧代回执触发重读时仍保留原宿主，等权威读取确认身份。用户页只在交付时允许展示且交付版本仍有效时自动展开 Key。每次关闭只确认该打开动作对应的回执。
  - 会话 GET、活动续期 POST 与退出 DELETE 在登记、实发和收包时统一观测 Cookie。续期实发时读到换代或缺失就改发会话 GET。任何过时回执都先处理当前 Cookie 的观测。
  - 会话 GET、活动续期和登录在核对当前票及原身份后，先记录有效正文里的异代证据，再决定丢弃、重读或采用回执。写前 GET 也通过原认证宿主的 epoch 交回这份证据，收起 Key 后再复核。写许可仍由权威读取决定。
  - 写前 GET 与业务读写收到完整的 `401 unauthenticated` 时，按实际发出请求时的宿主 epoch、身份和可读 Cookie 代际交付失效证据。归属匹配时立即关写并遮蔽 Key，作废旧读取票与续期投影。外壳用新会话 GET 确认同代身份或结清结束通知。退出仍在途时等 DELETE 收尾再复核。同代“留在后台”的人工决定随新票保留。
- 已发出的退出意图仅在本标签页内存中登记。完整的成功回执，或登记、实际派发和收包的代际均可归属该意图的可信会话 401，消费同一次 `session-ended` 通知资格。复核暂时失败后可继续核对，发现另一代 Cookie 或无法归属的回执时撤销补播资格。
  - 补播资格撤销后保留该判定至权威复核给出结论，GET 正文与 Cookie 证据冲突时也撤销。自然过期须归属原宿主。收到其他标签页的通知后，复核确认会话结束时静默结清本地退出意图。人工继续退出的完整成功回执独立核对归属，仍可消费待发通知。明确在传输前失败的重试保留先前的实际发送票。
  - 原宿主已见过另一代 Cookie 或与 Cookie 证据冲突的另一身份正文时，稳定缺失的 401 不再归为原会话自然过期。已核对的 DELETE 实发票收到完整成功且 Cookie 已清除时，即使途中见过另一代也会结清一次通知。收包仍读到另一代时转为复核。
  - 已归属的续期 401 可在退出回执仍在途时撤下认证子树，过期证据留在本标签页的内存账本。退出限流后，后续可归属的 401 仍能结清这份证据。完整 DELETE 与可归属的 401 按原 actor 和 CSRF 代际结清。经本地结果确认属于同一身份的对端通知共用该去重记录。
  - 退出限流后，活动续期的可信同代 401 仍按原票、宿主 epoch 与实发 Cookie 归属。外壳立即关闭写入并作废此前的 GET 票，可见时以新票复核。已结清的账本最多保留一个去重指纹，确认新代际后清除。
- 退出结果未知时，本标签页保留只读页面和草稿，停止活动续期并发起一次会话复核。自动复核读到同一会话后仍保持锁定。“继续退出”在发送前核对原退出意图、票号和 Cookie 后才发出 DELETE。“留在后台”通过新一次 GET 确认同一身份及代际后恢复写入。两项操作在请求在途时均不可用。后一次退出被拒绝或限流时，先前的未知结果仍待确认。
  - 身份未确认期间点击普通退出只触发复核。退出未确认期间的同身份、同代成功读取可以解除身份标记，写入仍由退出阶段锁定。
- 已登出的标签页恢复可见时发起一次会话 GET，同代在途请求合并。有效会话直接按站内 `return` 规则进入后台，匿名或读取失败时保留登录表单和输入焦点。本页登录 POST 与其会话复核优先于被动探测。
  - 已登出的标签页收到 `session-ended` 时复用这次探测。可见时检查，隐藏时等恢复可见。
  - 登录专属 GET 在途时，同代结束广播复用原票并保留登录表单。观测到换代需要重读时，新票仍归本次登录复核。
- 仪表盘与实时事件页自动轮询只在上一快照请求完成后触发；实时事件、lag、失败三个分区分别判断各自读取及配套计数是否完成。手动刷新、筛选翻页或命令刚触发的读取不会被下一个轮询节拍取消。轮询仍按所选间隔唤醒，跳过忙碌节拍，不积压补发。

## 页面

仪表盘的审计写入失败累计遵循发布进程模式：legacy/shadow 包含全部失败，classified 只含阻断就绪的失败；五语言文案明确该区别，不新增 DTO 字段。全部分类计数在[crates/auction-observability/README.md#指标](../auction-observability/README.md#指标)查看。

导航顺序与页面职责：

| 路径 | 名称 | 内容 |
| --- | --- | --- |
| `/` | 仪表盘 | 一次读取聚合快照（带 `include=collection_wait`：履约分区的等待领取分组与长期未领取清单、对账分区的在途字段）：健康与缺失进程、Worker control、进程心跳、邮件轮询、realtime、凭据、投递、履约、恢复与告警分区；可暂停/恢复收件或立即触发一次轮询 |
| `/alerts` | 告警台 | 活动/历史告警（状态筛选与页码同步到 `status`/`page` query，每页数量同步到 `page_size`）、确认与按行选择时长的静默（结果未知只能在未决区原样重试；被明确拒绝时重读列表）、处置手册锚点与最近 Webhook 投递；侧栏显示活动告警待办数 |
| `/mails` | 收件审核 | 各邮箱的轮询进度与诊断，入站邮件列表、处理结果与详情 |
| `/auctions` | 拍卖场次 | 场次列表与生命周期动作（预览、开拍、进入 Final、提前结算、取消）、修改排期、新建场次、论坛同步状态、手工录入装备 |
| `/auctions/{auction_id}/lots` | lot 列表 | 草稿 lot 的撤下与起拍价修改、代理事件历史、手工录入 |
| `/cookies` | Cookie 池 | 邮件/论坛凭据的 Cookie 录入或论坛账号登录获取、校验、改名、启用、停用与删除。游戏 CK 按所选世界提取 |
| `/users` | 用户与 Key | 创建用户、签发/重新签发/吊销登录 key、绑定论坛账号 ID、拉黑与解除 |
| `/renames` | 改名回滚 | 改名历史与回滚 |
| `/deliveries` | 投递队列 | 邮件 outbox：释放、重试、对结果未知投递的人工对账（成功/失败/重试），以及按投递 ID 定位详情（列表读取带 `include=settlement_returns`，含结算退件 Take） |
| `/deliveries/{delivery_id}` | 投递详情 | 只读证据：冻结 Send/Take 尝试、可引用 Sent 证据、领取状态、追加式处置、来源义务与恢复（读取带 `include=settlement_returns`，含结算退件 Take、被恢复终结的原结算投递与装备收回处置）；可从已采集证据发起与 CLI 同一命令的人工 Sent 证明（预览无副作用）。结算退件 Take（来源 `settlement_return_action`）链接到所属退件案件，投递队列对它不提供人工动作 |
| `/player-support` | 玩家支持 | 按用户名/用户 ID 或参考编号只读汇总出价、成交、义务、投递与通知；入口与结果同步到 `user`/`reference` query（读取带 `include=settlement_returns`，投递分区含结算退件 Take） |
| `/outbox` | 实时事件 | realtime 事件页、消费 lag、失败记录与重放 |
| `/settlement` | 结算报表 | 选择世界与期号后查看结算与恢复报告（读取带 `include=send_attribution`，退件发送归属不成立时证据列显示具体原因），确认恢复动作 |
| `/settlement-returns` | 结算退件 | 被拒收或过期退回的货款、退款与流拍/撤拍寄回，每封退件一个案件（含 `untrusted`/`unbound` 隔离记录）；范围（缺省只看未结案）、状态、证据分类、义务种类与世界同步到 `scope`/`status`/`match_state`/`obligation_kind`/`world`/`page` query，每页数量同步到 `page_size`；可按案件 ID 直接打开详情；侧栏显示未结案退件待办数（导航待办读取带 `include=settlement_returns`） |
| `/settlement-returns/{return_id}` | 结算退件详情 | 待重新核验而核验能力不可用、待领回而领回能力不可用时的说明、资产位置（明确区分已寄出、退回仍在收件箱、已领回、代管）、证据分类与原因、原派发与补寄次数、领回（Take）、代管责任、派发链与处理事件；只显示服务端给出的允许动作与阻断原因，确认框只展示冻结的收件人、资产与版本。结果未知的命令留在未决区按原 `command_id` 原样重试，被明确拒绝时重读详情；Take 结果未知时提示不要在游戏内手工领取或在投递台重试 |
| `/config` | 参数配置 | 业务世界即时开关；runtime 配置的类型化编辑（含六类 MoogleMail 发送开关）、服务端校验与原子写入 |
| `/rules-content` | 规则内容 | 五种语言规则文档的编辑、校验、预览与发布 |
| `/about-content` | 关于内容 | 公开端“关于”页面的五种语言文档；与规则共用同一套编辑器，草稿与未决发布各自独立 |
| `/audit` | 审计日志 | 只读审计记录的筛选与分页 |
| `/status` | 服务说明 | 静态说明页 |
| `/setup` | 首次部署 | 不经过登录外壳；部署码验证通过后填写初始配置（见[crates/auction-setup/README.md](../auction-setup/README.md)） |

兼容别名以 `replace` 跳转到正式地址并保留查询与片段：`/dashboard → /`、`/auction → /auctions`、`/mail → /mails`、`/credentials → /cookies`、`/delivery → /deliveries`、`/rules → /rules-content`；已登录访问 `/login` 按安全的 `return` 参数跳回站内目标，缺省回到仪表盘。其余路径显示 404 页面。新增页面须同步修改 `crates/auction-web-admin/src/surface/router/route.rs` 的 `Route` 与同目录 `mod.rs` 的页面入口组件、后端[crates/auction-http/src/assets/routes.rs](../auction-http/src/assets/routes.rs)与[docs/contracts/routes.md](../../docs/contracts/routes.md)。

## 写命令约定

- 业务变更命令带浏览器生成的 `command_id`，需要并发约束的操作还携带服务端投影给出的版本（`expected_state_version`、`expected_fencing_version`、配置 fingerprint 等）；登录、退出、校验与首次部署不套用统一业务命令形状。
- 已提交的后台业务命令由认证外壳的会话宿主持有。站内切页、行卸载与关闭弹窗均不影响在途请求。会话复核保留命令，写许可关闭时暂停发起和重试。退出成功、会话到期或在别处结束会销毁宿主并取消当前标签页的在途请求。记录和回执只驻留内存，刷新或关闭页面也会清除它们。
- 同一实体在各页面合计最多一条发送中或结果未知的命令。外壳逐条显示未知动作和对象，操作员可用同一 `command_id` 和原始请求体重试，或经二次确认放弃本地跟踪。放弃时已发出的命令可能已经生效，以对象当前状态为准。只有经同 ID 账本核对的明确拒绝能消除先前的未知结果。
- 完整的 `501 feature_not_supported` 错误信封只裁定本次请求被拒绝，同一命令已有的未知结果继续保留。认证外壳仍存活时，写许可暂停期间也可二次确认放弃空闲的未知命令。
- 命令了结时通知当前挂载且显示相关实体的读取视图，包括操作后重新进入的页面。成功后同步推进配置与文档的会话草稿及读取世代。来源页或反馈控件已卸载时由认证外壳回显结果及需重启等后果。生成的玩家 Key 在会话中保留到确认，来源页卸载后可在外壳打开一次性对话框，旧页面的串行门禁随卸载解除。
- 依赖版本或指纹的写入须等待命令触发的新读取。外部暂停的手动刷新保留草稿。邮件模板和运行配置的成功回执及适用的重启提醒独立于后续读取结果显示。
- 状态迁移与最终权限校验由服务端完成；按钮结合服务端状态、capabilities 和排期投影控制可用性，浏览器的展示判断不构成写入授权。
- 敏感值（凭据 Cookie、论坛密码、一次性登录 key）只驻留内存。两套 Admin 的凭据导入提交后，冻结正文由会话命令持有。结果未知时可在未决操作区原样重试或放弃。命令了结、放弃或认证外壳卸载时释放正文，表单的敏感输入在成功回执或表单卸载时清空。
- 凭据列表只展示安全 DTO 中已有的历史事实；当前契约不返回导入者与上次使用时间，对应列显示空值标记，不能用当前登录 actor 或其他时间字段代替。

Rust 与 Solid 的测试共用[写回执裁定样本](../auction-contracts/tests/fixtures/admin/write-receipt-rejections.json)，覆盖两种未决历史下的裁定与显示码。修改拒绝码表时同步更新样本。

列表读取绑定筛选、实体、页码与每页数量，旧请求快照只供同查询后台刷新展示。分页数量偏好经共享 `storage` 边界读写，DTO 的严格键集合与安全整数校验来自共享 `wire` 谓词。共享分页器的数量预设为 10/20/50/100，支持端点上限内的自定义正整数；URL 显式数量优先于各表的独立本地偏好，手机隐藏自定义数量与跳页输入。数量变化回到对应列表首页，不清空未决命令。

分页请求的刷新代数与展示身份分开订阅：同查询开始后台刷新时保留当前快照，避免仅因刷新代数变化就复制并深比较整页结果；切换筛选、实体或数量仍立即隐藏旧查询数据。实时事件页另取资源状态作为轮询门禁，不借旧快照推断请求已经结束。结算目录选择 effect 借用已有快照，只复制选中的条目；代理历史与期号选择器消费已拥有的集合，避免再复制整页。配置标量控件只订阅各自路径的派生值，值未改变的控件不因草稿信号变化而重绘；服务端校验、fingerprint 与冻结请求的规则保持一致。

## 配置与运行开关（/config）

### runtime 配置表单

`/config` 的 runtime 表单只编辑服务端投影的完整文档。物理文件按服务端 serde 规则省略默认值以保持旧指纹；`GET`、校验与更新响应由 `auction-http` 按 `AdminRuntimeMailConfig::default()` 补齐邮件区块的全部省略键，浏览器按完整闭集严格校验，缺键即视为响应损坏，不自备默认值，提交时也不跳过默认值。补齐的默认值随候选原样提交，服务端解析后序列化回同一指纹。早鸟区块缺省表示“未配置”，不在此列。告警区块的长期未领取阈值 `fulfillment_collection_overdue_age_seconds` 不属于已发布的缺省闭集：本页读取、校验与保存都带 `include_equipment_taxonomy=true&include=fulfillment_collection_overdue_age_seconds`，服务端给出生效值，本页按含该键的闭集校验并原样提交；升级前的页面不带该参数，保存时省略该键，服务端保持文件里的当前值。

### 邮件模板卡片

`/config` 页面的“MoogleMail 模板”是独立卡片，不属于 runtime 文件表单：正文保存在数据库，读取 `GET /api/v1/admin/mail-templates`，逐个模板 `PUT` 保存或恢复内置默认正文，保存后各角色约 5 秒内生效。每个模板一个可折叠分区，列出必需与可选占位符，草稿在浏览器里按同一套占位符规则即时提示（服务端仍完整校验）。保存与恢复默认都经两阶段确认；草稿与结果未知的命令由卡片持有，列表刷新或读取失败不会丢失，结果未知时只提供原样重试。契约见[docs/contracts/routes.md#出站通知模板](../../docs/contracts/routes.md#出站通知模板)。

### 运行时开关卡片

`/config` 页面包含一张独立认证的运行时开关卡片，不受 runtime 文件是否启用影响。卡片只读显示全部开关的数据库意图及 Admin 本地快照，手动刷新后核对年龄；Public/Worker 应用状态经各自指标确认。客户端只校验名称属于当前闭集、意图/applied 各自唯一且 applied 是意图子集，不假设两个数组等长或固定为旧名称数量。卡片内只有 `external_access_paused` 可写：经两阶段确认调用 `POST /api/v1/admin/runtime-switches/external-access-paused`（见[docs/contracts/routes.md](../../docs/contracts/routes.md)），结果未知时只允许原样重试；其余开关仍只能经 CLI 写入。卡片不新增 SPA 路由，见[ops/README.md#运行时开关](../../ops/README.md#运行时开关)。

## 构建

```bash
cargo check --locked -p auction-web-admin --target wasm32-unknown-unknown
bash ci/release/web-bundle.sh admin
```

页面标题固定为“Auction 管理站点”，发布门禁据此识别 payload。`ci/release/web-bundle.sh` 确认发布工具齐全后用 `wasm-release` profile 生成 `target/dx/build/auction-web-admin/web/public`，并绑定源码、工具、环境指纹及 payload 清单；完整门禁通过才复用已有产物。随后构建 `auction-admin-api` 的 `web-embed` 制品才能内嵌页面，单独编译 API 不生成 Web payload。前端只依赖契约 DTO 与共享浏览器机制，不启用 Dioxus fullstack/server，也不建立 WebSocket 连接。

## 源码结构

| 路径 | 内容 |
| --- | --- |
| `crates/auction-web-admin/src/api/` | 同源 HTTP 访问、CSRF、DTO 解码与 wire 严格校验；每个文件或子模块对应一个 API 领域（`alerts`、`auctions`、`audit`、`credentials`、`dashboard/`（含 `valid.rs` 语义校验）、`delivery/`、`failure`、`forum`、`intake`、`lifecycle`、`lots`、`mail`、`mail_diagnostics`、`pagination`、`proxy_events`、`realtime`、`recovery`、`renames`、`returns`（结算退件）、`rules`、`runtime_config/`、`runtime_switches`、`notification_templates`、`session`、`settlement`、`settlement_catalog`、`setup`、`status`、`transport`、`users`、`validation`、`worlds`） |
| `crates/auction-web-admin/src/surface/` | 路由（`router/`）、认证外壳与导航（`auth/`）、查询同步（`query/`）、分页（`pagination/` 仅展示请求身份匹配的结果）、未决命令宿主（`pending/`）、表头排序（`sort.rs`：服务端列表无排序参数，排序只对当前页数据执行并写入 URL），以及按领域分组的页面实现：`dashboard/`、`alerts/`、`mail/`、`auctions/`、`lots/`、`intake`、`credentials/`、`users/`、`renames`、`deliveries/`、`support/`、`realtime/`、`settlement/`、`returns/`（结算退件）、`config/`、`rules/`、`audit/`（含 `table.rs`）、`status`、`setup/` |
| `crates/auction-web-admin/assets/` | `crates/auction-web-admin/assets/admin.css`、`crates/auction-web-admin/assets/desktop.css`、`crates/auction-web-admin/assets/mobile.css`；`crates/auction-web-admin/assets/consignment.css` 只供 Solid 版的寄售页面（Rust 版不引用） |
| `crates/auction-web-admin/i18n/` | Fluent 译文：`zh-CN`（默认，编译期内嵌）、`en`、`zh-TW`、`ja`、`ko`（作为带指纹的 `/assets/<lang>-dxh<hash>.ftl` 按需取回，失败保持当前语言）；键集合与 `crates/auction-web-admin/i18n/en.ftl` 一致 |
