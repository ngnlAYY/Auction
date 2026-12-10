# auction-jobs

[docs/README.md](../../docs/README.md) · [apps/auction-worker/README.md](../../apps/auction-worker/README.md) · [docs/architecture.md](../../docs/architecture.md)

Worker 的调度运行时与本地控制面：把应用层的持久化端口编排成相互独立的循环（领取 → 执行 → 落库），负责轮询间隔、抖动、租约续期、单项超时、有界并发、优雅排空与指标，以及 Worker control 的 Unix socket 服务端。业务状态迁移全部由应用端口决定，本 crate 不复制业务规则。

## 循环

`PersistentWorker::run_with_consignment_until_shutdown` 按下表组织循环（装备 PM 除外，由装配根启动）。排期 bootstrap、生命周期、慢速代理与标记/被超提醒共享拍卖主循环，结算是独立任务；邮件按世界独立运行收件与维护；论坛发布与回帖导入共享论坛循环；每个循环保留自己的持久化结果与错误边界。

| 循环 | 职责 |
| --- | --- |
| 拍卖主循环 | 每轮依次执行：排期 bootstrap（按周排期与赛季早鸟建立后续草稿场次，早鸟期暂停/恢复对应世界收件）、预览/开拍/Final/结算到期的生命周期推进、到期 Slow 代理的幂等反超、出价后的标记/被超提醒（按 lot 版本顺序处理，失败退避、事件不删除）；按生命周期与慢速代理的下一个最早到期时刻提前唤醒，常规轮询为上限 |
| 结算 | 独立任务，只领取并执行结算 claim；按最早结算到期提前唤醒，节奏不受拍卖主循环影响，两者只共享数据库租约与锁 |
| 结算履约 | 领取义务，执行 prepare → activate → reconcile，生成投递 |
| 投递 outbox | 先做只读准备，再在 sending fence 内调用 MoogleMail transport，续租并写回终态；结果未知转人工对账。只读准备与单次外部发送各用一份 `request_timeout_seconds` 预算；准备未完成（含超时 `preflight_timeout`）只释放 claim。sending fence 对业务门未满足返回 `Deferred`（释放 claim 并正常延期），对 SQL/冲突耗尽/证据结构或绑定的内部故障（`evidence_request_invalid`、`dependency_mismatch`、`evidence_expired`）返回 `Faulted`（释放 claim 并记未持久化错误），提交结果未知保持隔离并撤销原会话 |
| 恢复 | 余额/证据健康刷新、资产对账（每 6 小时一次、单轮预算 300 秒），以及付款超时的提醒、退回、重新上架与退款；在消费退件后推进结算退件案件（按 Worker 心跳声明的 `settlement_return_take_worlds` 与 `settlement_return_recheck_worlds` 激活持久 Take、收口 Take/补寄证明与只读核验未绑定退件），结果未知 Take 交由邮箱维护在原会话收口或重排 |
| 邮件轮询 / 邮箱维护 | 每个世界一个收件循环与一个维护任务；维护先运行 Sent/Take 恢复与 compose 清理，再按最小间隔观察已读列表。隔离模式（`poll_isolation_enabled = true`，在线开关 `mooglemail_poll_isolation_enabled`）下两者互不等待；兼容非隔离模式在同一轮内并行执行。两种模式共用“先批量许可、后维护锁”的固定顺序，维护日程与相位由 Worker 装配根注入，见[ops/config/README.md#mooglemail-收件与维护](../../ops/config/README.md#mooglemail-收件与维护) |
| 论坛同步 / 回帖 | 发布与刷新拍卖主题、导入回帖命令；两阶段错误互相隔离。Final 阶段按最早有效截止收紧导入节奏（剩余时间 / 6，夹在 5 秒与常规轮询之间），跨轮记住各 Final 主题的最新排期并按最早者提前唤醒；未知写入（`write_unknown`）维持常规轮询；固定楼层编辑前先持久化写前意图，只有存在意图的过期租约才被固定为 `write_unknown`，对账通过时把已证明内容同事务采纳为镜像，规则见[docs/guide/forum.md#写入安全](../../docs/guide/forum.md#写入安全)；创建/布局同步与回帖周期在每次领取前复核外部访问暂停，回帖在领取后外呼前再复核（不写库、保留租约） |
| 玩家通知 | 赛季提醒与卖家小结扫描并幂等入队，单轮预算 60 秒；在本 crate 的任务组内监督并排空 |
| 寄售收件与代管 | `ConsignmentWorker` 编排已上线的寄售循环：准入与存量维护（`maintenance`）、装备解析（`resolve`）、收件就绪心跳（`heartbeat`）、Take/Return 处置维护（`deposits`）、隔离重检（`quarantine`）、季任务（`seasons`）、处罚执行（`sanction`）、权利通知（`rights_notice`）、恢复处置（`recovery`）、派发/补寄/下游首轮/退件 Take/订单复核/收款确领（`dispatch`、`redispatch`、`downstream_rounds`、`return_take`、`order_recheck`、`collection`）；寄售关闭但仍有存量时照常按存量收口。详情见[apps/auction-worker/README.md#寄售市场](../../apps/auction-worker/README.md#寄售市场) |
| 装备 PM | 超价提醒私信队列；由装配根监督，主停止信号一到即停止新领取，不等其他循环排空 |
| 运维告警 | 扫描、分发、对账三个告警循环；未启用主动通知时不运行分发 |

每个循环使用 `batch_limit`、`concurrency`、`poll_interval`、`jitter`、`lease_duration`、`item_timeout` 等边界（来自 `[worker.*]`，可由 runtime 热读取或重启字段覆盖）。预算与发送 `request_timeout`/租约失效到期时对 MoogleMail 读写的放弃行为见[crates/auction-integrations/README.md#关键行为](../auction-integrations/README.md#关键行为)。停止信号后不再领取新任务，在途任务有界排空；常驻任务意外退出会把 control 标记为 draining 并触发非零退出，由进程管理器重启。

## 外部账号观测

Worker 经应用层 `ExternalMetricsObserver` 记录邮件与论坛的阶段预算（同步、无 I/O、无 `.await`），关闭指标时只更新进程内外部账号快照、不注册 Prometheus 指标族；记录不改变领取、租约、重试、排空、取消或写入 fence。回帖导入延迟只观测“首次新命令账本提交确认”，`pending` 重试与重放不采样，缺样只记录原因、不填零。完整契约与指标口径见[crates/auction-observability/README.md#外部账号客户端指标](../auction-observability/README.md#外部账号客户端指标)。

## Worker control

`[worker.control]` 默认关闭。显式启用后 Worker 在 Unix socket 上提供 HTTP/JSON 控制面（协议 `v1`），路径与方法见[docs/contracts/routes.md#worker-controlunix-socket](../../docs/contracts/routes.md#worker-controlunix-socket)。

socket 由 Worker 装配根经 `auction-http` 的 `UnixHttpListener` 在受信运行目录绑定：目录链校验、单实例锁 `<runtime_directory>/.worker-control.lock`、stale socket 清理、owner/group/0660 权限与退出时按身份删除都与 Public/Admin 的 Unix listener 共用同一实现，`group` 可写组名或数字 GID。本 crate 只在其上叠加 peer 过滤与路由：连接时用 `SO_PEERCRED` 检查 UID/GID 是否在 `allowed_peer_uids`/`allowed_peer_gids` 中，不在名单内直接断开，每次拒绝后有界退避 10 毫秒以免本地恶意连接使 accept 空转。Admin 经 `auction-integrations` 的 `WorkerControlClient`（5 秒超时）读取状态与触发轮询、经 `WorkerRemoteReadClient` 代读外部只读页面并转交邮件 Cookie 在线检查（协议常量与线上 DTO 由 `auction-application` 拥有）。`auction-cli service` 与 `auction-server` 直接向该 socket 发送 `GET /v1/health/ready` 判定就绪，其运行账号同样要在 allowlist 中。

## 通知模板刷新

`start_mail_template_refresh` 由三个角色的装配根启动，按五秒周期把生效模板整体替换进进程内快照；定时器只负责唤醒，刷新与失败语义见[docs/contracts/database.md#出站通知模板](../../docs/contracts/database.md#出站通知模板)。

## 运行时开关刷新与 SLI

`start_runtime_switch_refresh` 启动即限时读取，此后按五秒周期刷新，开关闭集与刷新语义见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)。`start_sli_snapshot` 是独立六十秒唤醒任务，跳过漏掉的 tick、不追赶不重试；每轮检查 `metrics_sli_snapshot_enabled`，禁用不查询，总预算两秒且只借一个空闲连接，失败保留旧快照。口径见[crates/auction-observability/README.md#sli-与容量基线](../auction-observability/README.md#sli-与容量基线)。

## 源码结构

| 路径 | 内容 |
| --- | --- |
| `crates/auction-jobs/src/control/` | Worker control 服务端（peer 过滤 listener 与路由）与邮件进度快照；socket 绑定在 `auction-http`，客户端在 `auction-integrations` |
| `crates/auction-jobs/src/worker/` | 循环装配、通用停止/轮询控制原语（`crates/auction-jobs/src/worker/loop_control.rs`）与各 owner：`auction/`、`settlement.rs`、`forum/`、`mail/`、`recovery/`、`runtime/`（投递、恢复动作、通知、资产对账、热快照）、`consignment/`（全部寄售循环、心跳与派发/收款执行器）、`lot_watch_pm/`、`operations.rs`、`player_notifications.rs`、`diagnostics.rs` |
| `crates/auction-jobs/src/runtime_switches/` · `crates/auction-jobs/src/mail_templates/` · `crates/auction-jobs/src/sli/` | 五秒开关刷新、五秒通知模板刷新与六十秒只读 SLI 汇总任务 |

## 维护约定

- 新循环必须持久化领取与结果，不能用内存队列或“空端口成功”代替；超时与租约必须满足“单项超时 < 租约”。
- 批量与维护循环共享连接配额；同时需要配额许可与其他进程内互斥锁时，一律先取许可、后取锁，持锁期间不得等待许可。
- 论坛公开链接只接受无凭据、无路径和无查询的 HTTPS origin，或回环 HTTP origin；运行时与配置预检使用相同边界。
- 错误只以安全分类进入日志、指标与 control，不透传数据库、凭据或外部响应正文；未持久化错误口径见[crates/auction-observability/README.md#未持久化错误](../auction-observability/README.md#未持久化错误)。
- 停机新路径由装配根注入 `ExternalWriteLifecycle`：外写前登记并在确认提交后继续；交接与关键段阻止排空结束，父 JoinSet 不按活动快照 abort。详见[ops/config/README.md#排空与停止预算](../../ops/config/README.md#排空与停止预算)。
- 固定 `item_panic` 阶段用 `SafeErrorKind::TASK_PANIC` 并计数 `auction_worker_task_panics_total{loop,owner}`；取消不增加。邮件、论坛、PM 与告警直接执行路径的 panic 仍使常驻任务退出并触发排空，见[ops/README.md#panic-排障](../../ops/README.md#panic-排障)。
