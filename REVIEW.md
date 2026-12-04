# 审查说明

本文件只规定 Pull Request 审查的标记口径：哪些算 Important、哪些不报、每个 PR 必查什么。项目规则、模块边界与领域不变量以[AGENTS.md](AGENTS.md)为准，这里只按编号引用，不复述细节。审查意见用中文撰写。

## Important 的口径

Important 只用于会让生产行为出错、泄露秘密或阻断回滚的问题：

1. 违反 AGENTS.md “领域不变量”任一条：
   - 可变命令没有稳定的 `command_id`，或同 ID 不同请求没有冲突（1）。
   - 竞价与关键生命周期没在同一事务内锁定并校验，跨事务先读后写，或序列化冲突没有有界重试（存储层统一用 `retry_conflicts`）（2）。
   - 已接受的事实、版本、审计与持久事件不在同一事务（3）。
   - 外部写入（论坛、邮件）在本地提交之前发生；结果未知时自动重发，而不是转人工对账（4）。
   - Worker 的到期、租约或完成状态依赖内存定时器；租约短于一次处理的预算；`LeaseLost` 被报成成功（5）。
   - 非法金额、编码、身份或过期版本被静默修正，而不是失败关闭（6）。
   - 会话凭据、外部 Cookie、登录 key、数据密钥进入日志、错误信息、DTO、快照或 `Debug` 输出（7）。
   - 审计行被更新或删除（8）；缓存决定了金额、资格、幂等、锁、会话或审计（9）；已冻结的场次策略被改写（10）。
2. 金额、资金、资产外写、鉴权、会话与安全边界上的逻辑错误。
3. 错误分类改变了重试语义：确定的拒绝被报成“结果未知”（诱发重放）；结果未知被报成确定失败或可重试；可重试与永久错误互换；只有超时才应映射为不可用（503）。
4. 前后端契约不一致：
   - 浏览器校验拒绝后端可能输出的合法形状。页面会失败关闭、整页报错，这是本仓库反复出现的回归。
   - 浏览器放过后端必然拒绝的命令。
   - DTO 改了，但 Rust 版与 Solid 版页面中有一套没有跟进。
5. 迁移与权限：新迁移实际不兼容旧版本，却登记为兼容；`auction_runtime` 获得 DDL、`TRUNCATE` 或多余权限；只追加表被授予 `UPDATE`/`DELETE`；破坏性数据库操作绕过 `auction-cli` 的确认、备份与回执。
6. 会让部署失败的改动：首次设置或示例生成的配置被 loader 拒绝；发布包或部署校验所依赖的文件、权限或身份被破坏。
7. 在 `auction-http`、`auction-jobs`、页面或 Worker 里另建一套状态机或业务规则，绕过领域与应用层 owner。

其余问题，包括命名、注释措辞、文档表述、可读性和重构建议，最多算 Nit。

## Nit 上限

每次审查最多报告 5 条 Nit；超出时只保留最有价值的。

## Pre-existing

只报告落在本次改动文件内、且达到 Important 口径的既有问题。

## 不要报告

- **CI 已强制的内容**：`mise run verify`（rustfmt、带 `-D warnings` 的 Clippy，含 `unwrap_used`/`expect_used` 等 deny 规则、rustdoc、wasm32 检查、`web/` 的 tsc 与 Biome 和包边界），以及 `ci/checks/check.sh all` 的各项门禁：
  - 仓库契约（`repository`）、MSRV 与工具链版本一致（`rust-version`）、热字段镜像（`hot-fields`）、装备诊断闭集（`equipment-contract`）。
  - 源码布局、行数上限、导入分组、私有 glob、模块文档、测试树无 `#[path]`（`test-module-paths`）。
  - `Err(_)`/`map_err(|_| …)` 计数棘轮、已删除计划台账词表检查（`work-item-ids`）。
  - i18n 键集合与占位变量、Markdown 相对链接、配置示例的“可选/必填”注释。
  - 已发布迁移不可变、迁移兼容登记格式、公开仓库脱敏。
  - systemd 模板、SQL 时钟、审计写入分类。
  - Web 输入依赖闭包（`web-build-inputs`）与 Web 回调属性（`web-callback-props`）。
  - 各门禁的口径见 `ci/checks/README.md`。
- **锁文件**：`Cargo.lock`、`mise.lock`、`web/bun.lock`。
- **测试夹具**：`*/tests/fixtures/`、`crates/auction-http/tests/assets-fixture/`、`ci/fixtures/`、`crates/auction-test-support/src/hvdata/fixtures/` 是脱敏语料与契约样本，不审格式。只有当夹具被改来掩盖行为变化时才报（例如为了让过严的前端校验通过而改契约夹具）。
- **测试覆盖**：维护者的决定是只为核心部分写测试，即资产外写、金额资金、幂等、并发原子性、安全边界，各一正一反。非核心路径缺测试、拒绝码或显示映射缺反例，都不报。核心部分新增守卫却没有任何正反例时，最多报 Nit。
- **平台与工具链**：原生程序只支持 Linux x86_64；MSRV 等于固定工具链（`rust-toolchain.toml`），可以直接用新稳定的语言特性与标准库接口。不报跨平台可移植性（Windows、macOS），也不报“旧 Rust 版本不兼容”。
- **两套页面实现的差异**：已登记在 `web/README.md` 差异表中的不报；未登记的差异按第 4 条处理。
- **浏览器支持**：不建议引入 polyfill、第三方脚本或 Temporal；较新特性按 AGENTS.md “Web” 一节先做特性检测。
- **已经裁定、不再重复提出的方向**：
  - 论坛回帖按同名自动绑定网站用户：E-Hentai 论坛名与 HentaiVerse 角色名是同一命名空间，不算冒名风险。
  - 系统退件按发件人恰为 `MoogleMail` 认定来源（`SYSTEM_RETURN_SENDER`，精确比较）：MoogleMail 是游戏的系统账号，玩家不能以这个名字发信，所以义务 ID 能由公开的 auction/lot ID 推出也不构成伪造退件的风险。只有来源判定放宽（忽略大小写、去空白、前缀匹配等）时才重新提出。
  - 公开 lot 投影（列表、详情、补偿池 lot 明细）与论坛正文里的完整游戏链接含装备 key，这是公开契约（`crates/auction-integrations/src/equipment/game_link.rs`）；契约写明“不含装备 key”的接口（寄售、Admin 详情等）出现装备 key 仍按泄露报告。
  - Dioxus 表面 CSP 的 `unsafe-eval`/`wasm-unsafe-eval`：取舍理由见 `docs/architecture.md` “安全边界”一节，升级 Dioxus 时才重新核对。
  - realtime relay 的 250ms 轮询不改成 LISTEN/NOTIFY；竞价热路径不做多行批量化。
  - 已评估保留的依赖（`async-stream`、`base64`、`object_store`、`mime`、`hmac`、`subtle` 等），以及 `ci/checks/README.md` 写明不采用的 Clippy 规则。
  - 共享样式表里 `.public-*`/`.admin-*` 的根作用域写法；`admin.css`/Admin `mobile.css` 未分层的尾部规则移入 `@layer`。
  - 四个服务二进制各自的 `database_profile`，以及各事务私有错误类型的合并。

## 每个 PR 必查

### 写入与状态迁移

- 对照上面 Important 第 1 条核对锁、隔离级别、幂等、同事务写入与外部写入时机。
- AGENTS.md 要求在代码注释或提交说明里写明所保护的不变量；缺了报 Nit。

### 错误与重试

- 新增或改动的错误映射，要区分“确定拒绝”“结果未知”“可重试”“永久”四类，并与端口文档和调用方的重试逻辑一致。

### 秘密

- 含收件人、游戏身份、IP、Cookie、密钥或资金 UID 的新类型，要手写打码的 `Debug`。
- 清零敏感缓冲沿用仓库既有的 `auction_application::mail::zeroize_bytes`（volatile 写法），不用普通 `fill(0)`。
- 令牌、口令与 MAC 的比较用 `subtle` 的 `ct_eq`，不用 `==`；我方签发的令牌（会话、权利、挑战码）在数据库只存摘要或 MAC，不存原文。

### 鉴权与外部输入

- Admin 路由组没有统一的鉴权层（`crates/auction-http/src/server/surfaces.rs`），每个处理器自己调用守卫：写用 `authenticated_admin_mutation`，读用 `authenticated_admin_session`（`crates/auction-http/src/session/guards.rs`）。新增 Admin 路由漏调守卫就是鉴权绕过。新增 Public 写路由同样要先过 `session_guard`（限流与 Origin），需要身份的再认证会话。
- 按路径、查询或正文中的 ID 读写私有资源时，归属要在存储 SQL 或领域决策里按会话身份校验；非本人与不存在返回同一结果。
- `sqlx::AssertSqlSafe` 包裹的 `format!` 只能插入常量或闭集映射出的标识符，业务值一律 `bind`。
- 新增出站 HTTP 客户端保持 `no_proxy()`、`redirect(Policy::none())`，不关闭证书校验（参照 `crates/auction-integrations/src/outbound/mod.rs`）；协议与主机是常量或经白名单校验，用户输入只能进入路径或参数。
- MoogleMail 与论坛页面是不可信输入：身份只取页面的结构化字段（论坛作者栏、邮件发件人字段），不从正文推断；新增或改动的入站邮件路径不得自动 Take 带 CoD 的来信，既有路径一律拒收或隔离。
- `auction-cli` 写文件与解包时拒绝 `..`、绝对路径与符号链接（沿用 `O_NOFOLLOW`、`create_new`）；子进程用参数数组、不经 shell，口令走 0600 passfile，不进命令行。

### 契约同步

- 路由、状态码、字段、事件、配置、迁移或制品有变化时，要同步对应文档：`docs/contracts/routes.md`、`docs/contracts/realtime.md`、`docs/contracts/database.md`、`ops/config/README.md`，以及模块 README。
- 增删页面时，同步 Rust 版 `Route` 枚举、`web/*/src/surface/router/route.ts` 与 `crates/auction-http/src/assets/routes.rs`。

### 页面

- 浏览器校验要逐项对照后端 owner（`auction-http` 的映射与校验，或 `auction-application` 端口的 `validate`），不得更严，也不得更松。
- 不用 `innerHTML`、`dangerous_inner_html` 一类原始 HTML 注入；不可信 URL 进入 `href`/`src` 前校验协议与主机，Markdown 链接经 `safe_link_target`（Solid 版 `safeLinkTarget`）。
- 两套实现同时改，或者把差异登记进 `web/README.md`。
- 改变状态的动作携带 `command_id`；结果未知时只允许原样重试。
- 五种语言（en、zh-CN、zh-TW、ja、ko）的译文含义一致。
- Dioxus `rsx!` 的列表 `key` 写在循环体的第一个根节点上。这个问题门禁与测试都发现不了。

### 迁移

- 新迁移只追加，并在末尾登记兼容等级。
- 更新 `ops/deploy/retention-policy.v2.json` 的 `database_schema_version`；新表加入对应数据族。
- 运行账号的授权保持最小。

### 配置

- 新字段只能从 TOML 读取，不引入环境变量覆盖。
- 校验失败关闭，错误信息不回显 TOML 原文或秘密。
- 字段要在 `ops/config/README.md` 与示例中说明。

### 分层

- `auction-domain` 不做 I/O、不读时钟。
- `auction-application` 不执行 SQL、不读进程配置。
- `auction-http` 只做输入输出映射。
- `auction-integrations` 的外部响应经应用命令或 Worker 处理，不直接改拍卖状态。

## 证据要求

- 行为断言必须引用源码 `file:line`，不能凭命名推断。
- 指出“前后端不一致”时，同时引用两边的校验或输出位置。
- 指出“缺少校验”时，说明非法值从哪个入口能到达这里；上游已经校验或类型已经排除的，不报。
- 指出并发或锁问题时，写出具体的交错顺序与会被破坏的不变量。
