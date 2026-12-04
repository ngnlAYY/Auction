# auction-setup

[docs/README.md](../../docs/README.md) · [ops/README.md#首次部署](../../ops/README.md#首次部署)

PostgreSQL 首次部署的一次性设置服务：在没有任何配置时提供 Web 设置页（复用 Admin 浏览器资源的设置入口），收集数据库连接、Admin 凭据、Public/Admin origin 与端口、周排期与起拍价等，校验后原子生成三角色配置目录。实际设置页要求入口内嵌 Admin Web 资源（`web-embed`；启用 `web-solid` 时也蕴含该能力）。

## 流程

1. 启动时目标配置目录必须不存在，绑定监听（默认 `127.0.0.1:8091`）。stderr 输出设置页地址和一次性令牌文件的绝对路径；令牌保存在目标目录同级的私有目录（目录 `0700`、文件 `0600`，均归运行设置服务的有效 UID 所有），stderr 不含令牌。
2. 在本机受保护终端执行 `cat -- '<stderr 打印的绝对文件路径>'` 读取令牌，并在浏览器请求中通过 `x-setup-token` 头携带；不要把令牌放入日志、命令行参数或环境变量。成功发布配置后，设置服务自动删除令牌文件和私有目录。若设置服务在发布成功前中断，停止服务后执行 `rm -f -- '<令牌文件路径>' && rmdir -- '<令牌文件所在目录>'`，再重新启动。
3. `validate` 与 `complete` 校验表单并使用连接用途 `DatabaseConnectionPurpose::SetupCheck`（`auction-setup-check`）在 8 秒内试连预先建立的数据库；这里只验证连通性，连接池随即关闭，不证明库为空或 schema 已就绪。`complete` 调用 `auction-config` 的 `FirstRunConfig` 以示例为模板生成配置：目标的直接父目录须已存在、为非符号链接、归当前账号或 root 所有且禁止 group/other 写入；非敏感文件 `0640`、敏感文件 `0600`，先在同级私有临时目录写好并经三角色 loader 校验，再以 `renameat2(RENAME_NOREPLACE)` 原子发布，已存在目录绝不覆盖。
4. 生成的配置启用 Worker control（组与 UID 由入口提供；Admin 默认组为 `auction-worker-control`、UID 为运行账号，合并入口使用运行账号的组与 UID）、信任本机代理 `127.0.0.1/32`、论坛公开地址取 Public origin；不生成 `.keyenv`、四组数据密钥或外部 Cookie，这些需在设置完成后补充。
5. 发布结果无法确认（目录可能已出现）时进入 `OutcomeUnknown`，禁止继续，须人工检查。

## 两种使用方式

| 入口 | 行为 |
| --- | --- |
| `auction-admin-api`（无参数且找不到配置）或 `auction-admin-api setup --output-dir <绝对路径>` | 分体部署：写完配置后退出，不建库、不迁移 |
| `auction-server --config-dir <目录>`（目录不存在） | 合并部署：表单须确认当前数据库主机、端口和库名，配置写为合并布局（Worker control socket 位于同级运行目录），随后由 `auction-server` 初始化专用空库并启动三角色 |

目标确认在试连和写配置前复核。合并部署的完成结果携带确认时的主机、端口和库名，供监管进程在初始化前再次核对配置与 owner 凭据。请求头与失败码见[docs/contracts/routes.md#首次设置auction-setup](../../docs/contracts/routes.md#首次设置auction-setup)。

默认只监听 loopback，推荐经 SSH 隧道访问。本地请求的 `Host` 必须精确匹配监听 IP 或 `localhost` 及端口；可省略 `Origin`，提供时必须匹配同一 HTTP origin（80 端口允许显式或省略）。Origin 校验只比较借用的 scheme 与 authority，不为每次请求重新拼接两个候选 URL。

远程访问须显式提供精确的 HTTPS origin 与唯一受信代理 IP（`auction-server --allow-remote-setup --setup-origin … --setup-proxy-ip …`），只有来自该代理且证明为 HTTPS 的请求才被接受；完成后应立即撤除临时代理站点。

首次设置页属于 Admin surface。`run_first_run` 与 `run_first_run_with_policy` 要求装配根显式传入 `WebScriptPolicy`，让设置页的 CSP 随 Admin 实际使用的前端技术栈（Dioxus 或 Solid）选择；门禁拒绝、框架错误与超时响应也经过同一个安全头出口。

## 源码结构

| 路径 | 内容 |
| --- | --- |
| `crates/auction-setup/src/lib.rs` | 入口重导出：`FirstRunOutcome`、`FirstRunPolicy`、`FirstRunServerOptions`、`RemoteSetupAccess`、`SetupDatabaseTarget`、`run_first_run`、`run_first_run_with_policy` |
| `crates/auction-setup/src/server/` | 一次性 HTTP 路由与安全门禁（`access.rs`）、`verify`/`validate`/`complete` 处理器与 `SetupCheck` 连通性检查（`handlers.rs`）、令牌生命周期与优雅关闭（`lifecycle.rs`） |
