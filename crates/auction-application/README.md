# auction-application

[docs/README.md](../../docs/README.md) · [docs/architecture.md](../../docs/architecture.md) · [crates/auction-domain/README.md](../auction-domain/README.md)

用例、窄端口与事务编排层。只依赖 `auction-domain` 与基础库，不读进程配置、不监听、不执行 SQL 或外部调用；存储、HTTP、集成与 Worker 适配器实现本 crate 的端口。

## 横切约定

- **谓词与分页**：文本与正十进制校验来自 `auction_domain::text`；有界分页窗口用 `ports::core::valid_page_window`。应用层组合谓词做命令级校验，不复制长度或字符规则。
- **网段**：受信代理 CIDR 的解析、规范文本与归属判断统一用 `core::IpCidr`（解析时清除主机位，显示结果与输入逐字相等即为规范；地址族不同不匹配）。runtime 文档校验、部署配置校验与 HTTP 边界共用这一个类型。
- **幂等账本**：业务命令携带稳定 `command_id` 与 `RequestHash`（命令种类 + 聚合 ID + 请求 DTO 的 SHA-256）。同 ID 同摘要重放原结果，同 ID 不同摘要冲突。已发布的旧格式摘要（Go `encoding/json` 编码）经 `RequestHash::from_legacy_go_json` 计算，字节兼容、不可修改，由 `crates/auction-application/tests/application/identity_vectors.rs` 等冻结向量固定。
- **事务边界**：状态变化、命令结果、追加式审计与 realtime 事件同事务提交；隔离级别与 40001/40P01 有界重试由存储实现。会写 `lots`/`auctions` 的场次级命令在进入 Serializable 事务前经 `run_in_auction_lot_queue`（仅知 lot）或 `run_in_auction_queue`（已知场次）排队，预算用尽返回 `QueueWaitTimeout`。设计见[docs/contracts/database.md#按场次写队列竞价--生命周期--admin](../../docs/contracts/database.md#按场次写队列竞价--生命周期--admin)。
- **竞价与赛季策略**：新建场次模板冻结统一加价、代理上限与恢复策略；既有场次沿用冻结版本。金额规则见[docs/business-rules.md#代理竞价](../../docs/business-rules.md#代理竞价)。
- **时间**：通过 `Clock` 注入，领域规划不读系统时间；排期按本地日历偏移，溢出返回错误而不 panic。
- **取消与未知提交**：外部写入只在持久 sending fence 后开始；未确认提交时同步撤销 guard。未知 Send 保留人工核对，Sent 未命中不能授权重发。
- **敏感值与清零**：Cookie、装备 key、登录 key 经专用值对象受控暴露（`mail::zeroize_bytes`，定义于 `crates/auction-application/src/ports/mail/user/security.rs` 并由 `crates/auction-application/src/ports/mail/mod.rs` 导出，负责密钥与敏感缓冲字节清零）；普通查询投影不含秘密，不能把秘密类型映射为查询 DTO。
- **错误**：`ApplicationError` 区分能力缺失（HTTP 通常映射 `501 feature_not_supported`）、领域、仓储与各 owner 闭集错误；错误文本不回显秘密。诊断用 `safe_kind()` 的闭集分类以[crates/auction-application/src/errors/safe_kind.rs](src/errors/safe_kind.rs)的实现为唯一事实源，不参与重试或业务判定；`FundingError`/`InternalEvidenceError` 的分类同理。

## 错误诊断

类型化安全错误由 jobs/application 与 integrations/HTTP 共同覆盖；诊断入口 `diagnostics::record_error` 只接收 `SafeErrorKind`、固定级别、kind/phase 与 `DiagnosticContext`，不读取 Display/Debug/source 或负载文本。500、内部不变量与持久化处置失败用 ERROR，依赖、超时与未确认结果用 WARN；未持久化处置用 `DiagnosticDisposition::Unpersisted`。完整规则见[crates/auction-observability/README.md#未持久化错误](../auction-observability/README.md#未持久化错误)、[crates/auction-integrations/README.md#安全错误记录](../auction-integrations/README.md#安全错误记录)与[ops/README.md#安全错误与未持久化指标](../../ops/README.md#安全错误与未持久化指标)。

COD 实收的 reconcile 位置分类以 `crates/auction-application/src/services/settlement/fulfillment/collected.rs` 的固定 `safe_kind` 与 `stage` 为唯一事实源；收据拒绝码与前置存储阶段见[crates/auction-storage/README.md#cod-实收资金化拒绝诊断](../auction-storage/README.md#cod-实收资金化拒绝诊断)。

## 会话与开关

- **Public**：登录 key 登录，原始 token 只在响应中出现一次；会话数受 `max_public_sessions`（默认 10）限制，满额时在同一事务内注销最久未活动会话而不是拒绝登录。
- **Admin**：actor/secret 登录，会话与 CSRF token 以 HMAC 摘要保存，空闲与绝对过期滑动计算；启动时撤销既有 Admin 会话。
- **运行时开关**：`RuntimeSwitchName`/`RuntimeSwitchCommand` 绑定类型与角色，共用稳定摘要与 CAS/到期规则；`RuntimeSwitches` 保存不可变快照与 TOML 基线。清单与刷新语义见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)，存储、锁序与到期见[docs/contracts/database.md#运行时行为开关](../../docs/contracts/database.md#运行时行为开关)，操作与回退见[ops/README.md#运行时开关](../../ops/README.md#运行时开关)。
- **出站通知模板**：模板键闭集、内置默认正文与占位符规则在 `crates/auction-application/src/ports/admin/runtime_config/mail_templates/`；`ports::mail_templates` 拥有数据库里的修订——`MailTemplateCommand` 定义摘要、原样重放与版本 CAS，`effective_mail_templates` 把每个模板键的最新修订叠加到内置默认正文上，`LiveMailTemplates` 是三个角色共用的进程内快照，`MailTemplateRefreshService` 做单次刷新。模型见[docs/contracts/database.md#出站通知模板](../../docs/contracts/database.md#出站通知模板)。
- **通知投递约束**：`crates/auction-application/src/ports/mail/processing/delivery.rs` 的 `MailNotificationTemplate::binding` 是每个 MoogleMail 通知模板的来源、结果码闭集、登录 key 引用、冻结正文与固定世界的唯一表；存储入队校验、内部履约的资产冲突排除与 MoogleMail 发送前解码都只查这张表。普通（非结算）投递载荷的其余口径由 `crates/auction-application/src/ports/mail/processing/delivery_shape.rs` 的 `MailDeliveryShape` 统一判定，三处都调用它而不各写一份：来源 × 操作组合闭集、规范 UUID、附件装备 ID、`external_mail_id` 与 `origin_id` 等来源身份，口径见[docs/guide/mail-flows.md#普通投递载荷口径](../../docs/guide/mail-flows.md#普通投递载荷口径)。表外模板名一律失败关闭。装备拒收说明的结果码闭集由 `crates/auction-application/src/ports/mail/processing/rejection.rs` 的 `EquipmentRejectionReason::ALL` 派生：过滤器、起拍价解析与入站处理器只产出该枚举，发送端按枚举穷举说明文案；持久化结果码逐字不变，只追加不删除。

## 源码结构

| 路径 | 内容 |
| --- | --- |
| [crates/auction-application/src/ports](src/ports) | 端口与值对象：每个功能 owner 一个子模块，由[crates/auction-application/src/lib.rs](src/lib.rs)统一导出 |
| [crates/auction-application/src/services](src/services) | 用例服务：组合端口完成一个业务动作 |
| [crates/auction-application/src/errors](src/errors) | `ApplicationError` 及各 owner 的低基数错误与安全分类投影 |

### 上下文公开面

`crates/auction-application/src/ports/` 与 `crates/auction-application/src/services/` 都按限界上下文分目录，`crates/auction-application/src/lib.rs` 把两者合并成与上下文同名的公开模块（如 `admin`、`auction`、`consignment`、`core`、`mail`、`mail_templates`、`player_notifications`、`public`、`realtime`、`reconciliation`、`recovery`、`runtime_switches`、`settlement`）：只有端口或只有用例的上下文直接导出原模块，两侧都有的由 `merged_contexts!` 合并。公开项只在各上下文 `mod.rs` 的 `pub use` 清单登记一次。装配根和适配器必须以 `<上下文>::<类型>` 路径引用，不得走 `ports::`/`services::` 扁平路径。只有端口的上下文（`lot_watch`、`observability` 等）在 `crates/auction-application/src/ports/` 内按需再归组子模块，`crates/auction-application/src/lib.rs` 仍以原名字导出（`lot_watch_pm`、`sli`、`notification_metrics` 等），对外路径不变。

### 端口分组

| 分组 | 主要内容 |
| --- | --- |
| [crates/auction-application/src/ports/core](src/ports/core) | `Clock`、`RequestHash`/`StoredCommand`（幂等账本）、事务策略与按场次写队列、仓储错误、稳定编码、有界分页窗口、CLI 操作者身份 |
| [crates/auction-application/src/ports/auction](src/ports/auction) | 公开查询、竞价命令、生命周期、慢速代理到期、冻结的策略模板 |
| [crates/auction-application/src/ports/consignment](src/ports/consignment) | v1 挂单读/写与解析；v2 收件与代管（`deposit`）、购买与命令回执（`purchase`）、合同与权利图（`contract`）、派发轮与起写授权（`dispatch`）、恢复/重列/提醒（`recovery`）、退件消费（`returns`）、受限权利与通知（`rights`） |
| [crates/auction-application/src/ports/public](src/ports/public) · [crates/auction-application/src/ports/admin](src/ports/admin) | 公开端规则/黑名单/补偿池/履约进度（`crates/auction-application/src/ports/public/fulfillment/` 的事实模型与闭集状态判定 `public_fulfillment_view`）/会话；Admin 拍卖与 lot 管理、装备录入、邮件状态、规则、runtime 配置与出站通知模板、凭据、用户、世界、审计 |
| [crates/auction-application/src/ports/mail](src/ports/mail) · [crates/auction-application/src/ports/delivery](src/ports/delivery) | 邮件轮询/处理/维护、诊断与敏感字节清零（`mail::zeroize_bytes`）；投递 outbox、发送节奏、Admin 投递证据与动作守卫 |
| [crates/auction-application/src/ports/settlement](src/ports/settlement) · [crates/auction-application/src/ports/recovery](src/ports/recovery) · [crates/auction-application/src/ports/forum](src/ports/forum) | 结算命令与履约、资金证据、寄售资金（`consignment_funding`）、退件案件（`returns`）、报表；付款超时恢复与外部历史核对；论坛同步、回帖导入、私信 |
| [crates/auction-application/src/ports/reconciliation.rs](src/ports/reconciliation.rs) | 装备持有与偿付能力对账（`AssetReconciliationStore`、`AssetInventoryReader`） |
| [crates/auction-application/src/ports/observability](src/ports/observability) | SLI 快照、影子运行共享契约、Sent 发送基线、通知指标（`notification_metrics`）、外发与客户端指标闭集、`log_filter`、`otlp_headers` |
| [crates/auction-application/src/ports/operations](src/ports/operations) · [crates/auction-application/src/ports/realtime](src/ports/realtime) · [crates/auction-application/src/ports/lot_watch](src/ports/lot_watch) · [crates/auction-application/src/ports/mail_templates](src/ports/mail_templates) · [crates/auction-application/src/ports/runtime_switches](src/ports/runtime_switches) · [crates/auction-application/src/ports/scheduling](src/ports/scheduling) · [crates/auction-application/src/ports/external_accounts.rs](src/ports/external_accounts.rs) | 运维告警与 readiness、Worker control 端口；实时回放/消费；提醒私信与关注列表提醒；通知模板修订与开关指令；周/早鸟排期；外部账号观测 |

### 主要服务

| 服务 | 职责 |
| --- | --- |
| `CompetitionService` / `AuctionLifecycleService` | 出价、代理与生命周期：锁内快照 → 领域规划 → 原子写入事实、审计与 realtime |
| `SettlementService` / `SettlementFulfillmentService` | 认领到期场次、计算结算计划与义务；履约 prepare → activate → reconcile |
| `MailProcessorService` / `MailboxMaintenanceService` | 按主题路由邮件；周期观察草稿、受控丢弃与 Sent 观察 |
| `RealtimeRelay` / 会话服务 | 持久事件转发到 WebSocket Hub；Public/Admin 会话签发与校验 |
| Admin 系列服务 | 凭据、用户、规则、runtime 配置、录入、世界与排期命令；通用前置条件在 `crates/auction-application/src/services/admin/envelope.rs` 的 `valid_command_envelope` |
| `SettlementEquipmentLossPort` / `DeliverySentConfirmationPort` | 人工装备损失与人工 Sent 的 preview/confirm；冻结命令、身份与时窗，契约见[docs/contracts/database.md#结算资金恢复与投递](../../docs/contracts/database.md#结算资金恢复与投递) |
| `DepositCommandService` / `DispositionMaintenanceService` / `QuarantineRecheckService` / `PurchaseCommandService` / `ManualRelistService` / `OrderAdminService` / `LossCaseAdminService` / `PositionLossConfirmService` / `RightsService` | 寄售 v2 收件、购买、本人重列、运营订单复核/处置、损失案件与灭失确认、受限权利与通知、Take/Return 处置维护与隔离重检；端口与状态见[docs/architecture.md#寄售市场](../../docs/architecture.md#寄售市场)与[docs/contracts/database.md#寄售市场](../../docs/contracts/database.md#寄售市场) |

## 维护约定

- 新功能先定义端口与值对象，再在适配器 crate 实现；本 crate 不引入 I/O 依赖。
- 新增命令必须定义稳定的命令种类字符串与请求摘要输入，一经发布不可修改。
- 投影与 DTO 映射放 `auction-http`；端口类型不直接成为对外协议。
- `ExternalWriteLifecycle` 是控制进程内取消的窄端口，不决定持久租约、完成状态或重发资格；登记不授权外写，仍须确认围栏提交。
