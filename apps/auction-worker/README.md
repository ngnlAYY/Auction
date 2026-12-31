# auction-worker

[docs/README.md](../../docs/README.md) · [crates/auction-jobs/README.md](../../crates/auction-jobs/README.md) · [docs/guide/settlement.md](../../docs/guide/settlement.md) · [docs/guide/mail-flows.md](../../docs/guide/mail-flows.md) · [docs/guide/forum.md](../../docs/guide/forum.md)

后台任务进程：拍卖生命周期、慢速代理、排期、结算与履约、邮件投递、付款恢复、MoogleMail 收件与维护、论坛同步与回帖、装备私信、运维告警与本机 Worker control。本 crate 只做装配（读取配置、连接数据库与外部服务、取得运行时所有权），把端口交给[crates/auction-jobs/README.md](../../crates/auction-jobs/README.md)的调度运行时。未配置数据库时以“骨架”运行（仅 control 与指标），不领取任务、不伪造就绪。

## feature

| feature | 作用 |
| --- | --- |
| （都不启用） | 标准后台任务构型；`[consignment].enabled` 默认开启（须通过 `RECEIPT.v1` 校验），可通过 `[consignment].enabled = false` 软关闭 |
| `consignment-dev-preview` | 只用于本地调试构建跳过 `RECEIPT.v1` 页面栈回执校验；发布构建即使误带也拒绝开启 |

## 启动

`AUCTION_CONFIG_FILE=/etc/auction/worker.toml auction-worker`（本地开发 `cargo run --locked -p auction-worker`，优先读 `ops/config/worker.toml`；仓库模板在[ops/config/examples/worker.toml](../../ops/config/examples/worker.toml)）。

加载角色配置后先检查寄售市场的制品能力和所需的数据库配置。开启寄售时，Worker 与 Public、Admin、CLI 使用同一个校验器 `process_consignment_activation`：用 `auction-observability` 计算的本进程构建号与本程序摘要核对页面栈回执 `RECEIPT.v1`，缺 `[web].mount_root`、缺回执或任一项不符即拒绝启动；整个进程只在这里判定一次，结果向下传给邮件轮询。关闭寄售时不读回执，`consignment-dev-preview` 的本地调试构建也不要求回执，规则见[ops/config/README.md#页面静态挂载](../../ops/config/README.md#页面静态挂载)。通过后初始化日志、指标和信号，再连接数据库。启用了 MoogleMail、论坛、告警邮件或告警 Webhook 时也须配置数据库，否则按配置运行骨架。持久装配先同步寄售市场的准入代次，再装配生命周期、慢速代理、论坛与邮件轮询；同时启动开关刷新（`start_runtime_switch_refresh`）、通知模板刷新（`start_mail_template_refresh`，供 `LiveMailTemplates` 热更新）以及 runtime 文件每 30 秒热读取任务（`apps/auction-worker/src/bootstrap/hot.rs`，热字段无需重启）。实际装载外部凭据时，以 PostgreSQL session advisory lock 取得该种凭据的唯一 owner（每秒检查，失效即排空并非零退出）。完成后才绑定已启用的 Worker control、发布进程心跳并启动持久任务。

MoogleMail 默认 `poll_isolation_enabled = true`：每个世界独立运行收件与维护，维护按自己的日程先 `sweep` 再按最小间隔观察完整 Read Mail；省略维护日程时跟随 Admin 接管后的收件日程，两世界用启动时冻结的相位平移。该 TOML 值是在线开关 `mooglemail_poll_isolation_enabled` 的基线（`auction-cli switch set` 切换，clear 回落）；切换在下一轮或下一次维护门复读后生效，不重写 `mail_poll_state.next_poll_at`。见[ops/config/README.md#mooglemail-收件与维护](../../ops/config/README.md#mooglemail-收件与维护)。

## 外部能力的启用条件

| 能力 | 配置 | 依赖 |
| --- | --- | --- |
| MoogleMail 收件、投递、履约 | `[worker.mooglemail] enabled = true`（默认关闭；默认仅 main，isekai 加入 `additional_worlds`） | 凭据、`equipment_data_key` 与 `user_login_data_key`；数据库凭据另需 `credential_data_key` |
| 论坛同步、回帖与装备 PM | `[worker.forum] enabled = true`（默认关闭） | `equipment_data_key` 与论坛凭据；装备 PM 不依赖 MoogleMail 开关 |
| 运维告警 | `[worker.operations_alert]`：`scan_enabled`（默认 true，只写告警台）、`notify_enabled`（默认 false，MoogleMail 告警邮件）、`webhook_enabled`（默认 false，独立 Webhook）；见[ops/config/README.md#worker](../../ops/config/README.md#worker) | 扫描只需数据库；邮件通知需收件人，告警世界必须在已启用的 MoogleMail 世界内；Webhook 需 `operations_alert_webhook_url` |
| 邮件诊断归档 | `[worker.mooglemail.diagnostics]`（默认启用） | `credential_data_key`，否则用 `equipment_data_key` 作加密父密钥 |
| 寄售市场解析 | 共用 `[consignment] enabled = true`（默认开启） | PostgreSQL、装备域当前数据密钥及按需保留的旧钥、固定装备来源，以及 `[web].mount_root` 下的 `RECEIPT.v1`（仅 `consignment-dev-preview` 本地调试构建免回执） |

诊断归档目录默认在 Worker 配置文件旁的 `mail-diagnostics/`，按保留天数（默认 7）与总字节上限（默认 256 MiB）清理；用 `auction-cli mail export-evidence` 离线导出。收件窗口在详情 GET 之前整体读取 `mail_poll_operator_skips`（查询失败整页失败关闭）：清单内且列表投影不是寄售形状的邮件不再 GET 详情，改写 `mail_operator_skipped` 的 rejected 入站事实并推进游标；整页读取因某封邮件中止时日志带 `external_mail_id`（不含正文、发件人、主题），供 `auction-cli mail skip-message` 定位。周排期与早鸟期分别由 `[auction.schedule] enabled`、`[auction.schedule.early_bird] enabled` 控制，默认关闭。关闭邮件或论坛不会停用生命周期、慢速代理与结算；外部履约缺证据时保持等待，不能当作已完成。凭据不是逐项回退：配置完整的 `credential_data_key` 时只读数据库 active 凭据，未配置时邮件用 `keyenv_file` 或敏感配置 `mooglemail_cookie`、论坛用 `ehentai_cookie`。需要联合账号身份证据的流程还依赖论坛目标资料读取端口（仅论坛启用时装配）。

## Worker control 与指标

`[worker.control]` 默认关闭；启用后 Worker 在 Unix socket（默认 `/run/hv-auction/worker/control.sock`，组 `auction-worker-control`）上提供 HTTP/JSON 控制面，连接按 `SO_PEERCRED` 检查 `allowed_peer_uids`/`allowed_peer_gids`。路径、方法与就绪判定见[docs/contracts/routes.md#worker-controlunix-socket](../../docs/contracts/routes.md#worker-controlunix-socket)，socket 与授权实现见[crates/auction-jobs/README.md#worker-control](../../crates/auction-jobs/README.md#worker-control)。Admin、`auction-cli` 与 `auction-server` 都经该 socket 判断 Worker 状态；Admin 与 CLI 需要的外部只读读取（含 Admin 邮件 Cookie 在线检查）也经它交给 Worker 执行，不在本地直连；邮件凭据检查需要 Worker 启用 MoogleMail 并配置 `credential_data_key`，否则该路由报告能力不可用。

附加指标出口由 `metrics.worker_loopback_listen_address` 选择（示例 `127.0.0.1:19102`），独立于 control socket 上的 `/metrics`；行为见[docs/contracts/routes.md#三角色附加指标出口loopback-tcp](../../docs/contracts/routes.md#三角色附加指标出口loopback-tcp)，字段校验见[ops/config/README.md#commontoml](../../ops/config/README.md#commontoml)。

## 寄售市场

启用时，解析循环按数据库全局许可领单，空闲时至多等 5 秒，复用 Worker 的外部访问暂停与共享排空。固定来源读取的字节上限和本次领取的硬截止由 `[consignment]` 提供。维护循环每 30 秒补扫活动挂单，逐单核实碰撞、资格、停用或到期事实，并在开启时回收过期的解析租约。准入同步失败即启动失败。

在准入同步后读取 `has_consignment_work`：单一只读快照检查两类存量，一类需要邮件能力才能收口（非终态挂单、active 预约、未终态处置投递、queued/leased 重检、无证明的起写、非终态 position、未完成的季通知），另一类只需数据库（待执行的处罚账号工作与恢复循环的未决待办）；寄售关闭时任一类存量都会启动寄售任务。寄售装配全集（`apps/auction-worker/src/bootstrap/persistent/consignment.rs`）在 `ConsignmentWorker` 上按依赖阶段依次接入：只依赖数据库的处罚执行（`with_sanctions`）与恢复处置（`with_recovery`）在任何邮件依赖检查之前接入；随后另读只计第一类的 `has_consignment_mail_work`，并在已装配 MoogleMail 读取器/处置传输与当前 Credential 数据密钥环时构造与 Public/Admin 相同的 `DepositSettings`、`ConsignmentReservationCrypto`、`ConsignmentRightChallengeCrypto` 及可选处置证明验证密钥环（`consignment_proof_signing_key_ring`），并接入处置维护（`with_disposition`）、隔离重检（`with_quarantine`）、季任务（`with_seasons`）、权利通知（`with_right_notices`）、派发/补寄/下游首轮/退件 Take/订单复核/收款确领（`with_dispatch`、`with_redispatch`、`with_downstream_rounds`、`with_return_takes`、`with_order_rechecks`、`with_collections`）与收件就绪心跳（`with_mail_readiness`）；寄售关闭但仍有存量时照常启动收口（权利通知按持久准入开关停止对外发码）。缺邮件能力或密钥环时，有需要邮件能力的存量则启动失败，不能静默跳过；只剩处罚与恢复存量则照常启动，由已接入的两条数据库循环收口。

登记准入心跳每 10 秒重新核对数据库及 schema，并依赖已装配的开封器、装备密钥环与来源端口；核对通过后续期至数据库时刻后 30 秒。收件就绪心跳另按 10 秒节拍核对数据库与 schema，读取器签收详情能力时为每个已配置世界续期 `mail_evidence_sessions` 与 `consignment_mail_readiness`（当前有效期 120 秒）；启动时读不到认证会话的世界保持未就绪，每 60 秒重读一次（外部访问暂停期间不读），读到后开始续期。当世界满足 `detail_ready` 且已装配处置证明签名密钥环（`consignment_proof_signing_key`）时，`apps/auction-worker/src/bootstrap/mail/consignment/readiness.rs` 将 `take_ready` 与 `return_ready` 置为 `true` 并登记已签收验证器版本 `mooglemail-consignment-disposition-v1`；缺签名密钥或未配置有效发件人白名单时保持 `false`，需要取得或退回的整封在首决时即记 `take_unproven` / `return_unproven` 并隔离，零资产外写，由运营处理，业务判定见[docs/business-rules.md#寄售市场](../../docs/business-rules.md#寄售市场)。指标固定循环名为 `consignment-resolve`、`consignment-maintenance`、`consignment-readiness`，处置、重检、季任务、处罚、权利、恢复、派发/补寄/下游/退件 Take/订单复核与收款确领计入 `consignment-maintenance`。各循环共用持久任务的监督与停止预算。

**打开 `take_ready` 与 `return_ready` 的运行前置**：（1）`secrets.toml` 已配置独立的 `consignment_proof_signing_key_id` 与 `consignment_proof_signing_key`；（2）allowlist 含系统发件人 `MoogleMail` 与实际 Bot（或显式放行）；（3）就绪心跳 120 秒续期正常、Admin 隔离页与解除止售页可用。见[docs/architecture.md#寄售市场](../../docs/architecture.md#寄售市场)与[ops/README.md#寄售市场的停用与恢复](../../ops/README.md#寄售市场的停用与恢复)。

**寄件装备补证。** 收件首判与隔离重检在整封能否接受取决于装备页时，经本进程唯一的装备页来源（与邮件请求共用账号许可与节流）逐件顺序读取，并按凭据域密钥封装装备 key；寄售启用而未配置当前凭据数据密钥时启动失败。读取在数据库事务之外：首判受邮箱批次预算（`batch_timeout_seconds`）约束，超时或暂时读不到时不写任何事实、游标停在该信之前；重检只在解除为接受只差装备页结论时读取，已有完整结论时沿用、不重复读；重检租约取 `lease_duration_seconds` 与 300 秒中较大者，时限内读不完或暂时读不到时按持久退避重试，第 8 次领取仍读不到则不带装备页结论完成，可由 Admin 再次发起。停机时放弃进行中的重检，租约到期后重读。业务结论见[docs/business-rules.md#寄售市场](../../docs/business-rules.md#寄售市场)。

**季任务循环。** 仅在寄售装配完成（启用，或关闭但有存量）后运行；它与处置维护、隔离重检并排，空闲 60 秒一轮，失败按 1–30 秒退避，内存定时器只负责唤醒。每轮按顺序：① 寄售启用且日历可用时，用与换季提醒同源的 `schedule_calendar().early_bird()` 经 `ConsignmentCalendar::from_early_bird_config` 加 `isekai_preclose_days` 计算当前季窗并首次冻结，已有 `(world, season_id)` 行原样保留；日历未启用或构造失败只记结构化警告，不冻结也不退出。② 对预停已到、季末未到的冻结季窗，列出该季窗内仍非终态且尚无 `preclose_withdrawal` 通知的 `(position, seller)`，逐条排队通知；预停后新取得的代管件在下一轮补上。③ 对已有通知但无工作的行，在同一事务写入通用 Send 投递与 `mail_disposition_work(action='send')`，投递、工作与 `external_mail_id`/`origin_id` 都由通知 ID 派生，重复调用幂等。④ 季末已到且该季残留集合非空时调用 `close_season`：本进程对每个季先提交一次全服关闭，之后每轮按残留集合的摘要执行残留遍；执行后集合不变即不再重发，并按每季每小时至多一次输出 warn 日志码 `season_close_residual`，集合变化后恢复执行。残留集合的范围见[docs/business-rules.md#寄售市场](../../docs/business-rules.md#寄售市场)的“季末残留收口”；冻结界不因迟跑延长。所有到期判定读数据库墙钟，季窗、通知、工作与投递均以数据库为唯一事实来源。

**处罚执行与权利通知循环。** 处罚执行只依赖数据库，在任何邮件依赖检查之前接入；寄售关闭时，存量探针已含待执行处罚账号工作，只剩这类工作（即使未装配邮件）也会启动寄售任务收口。循环空闲 60 秒一轮，失败按 1–30 秒退避，每轮按 `(创建时间, 工作 ID)` 键集分页（每页 64 项）走完全部未收口工作，矛盾或失败的工作不会饿死排在后面的工作，同一处罚至多一次账号效果。处罚的持久事实自相矛盾（如工作已完成却没有效果）时失败关闭：不补写、不重试执行，记错误日志“寄售处罚账号工作的持久事实自相矛盾，已失败关闭，需人工对账”并按失败退避；只要存在这类事实，即使寄售已关闭，Worker 也会一直常驻退避，直到人工对账处理。权利通知循环只在 MoogleMail 读取器/传输与凭据域密钥环都已装配时接入：外部访问暂停期间不领取新工作，领取提交后才解封挑战码并经纯文本发信入口发出；结果未知与租约过期后重领的工作记 `unknown` 转人工，不重发；空闲 30 秒一轮，租约 300 秒。两条循环的指标计入 `consignment-maintenance`。上线后对存量合同补刷一次权利状态，见[ops/README.md#升级](../../ops/README.md#升级)。

**恢复、派发、补寄、下游首轮、退件 Take 与订单复核循环。** 恢复循环（退回处置、自动重列与付款提醒）只写数据库，提醒经通用投递正规入队、外发不在本循环；它与处罚执行一样在任何邮件依赖检查之前接入，自动重列开关与 `[consignment]` 段摘要只在装配根读取一次、重启生效，决定时冻结落库。派发、补寄、退件 Take 三个 executor、下游首轮消费端与订单复核消费端在 MoogleMail 读取器/传输与凭据域密钥环都已装配后接入，与通用投递共用同一个发信传输。下游首轮消费端为已放行、尚未建轮的 isekai 原件交割、卖款与退款义务备好首轮投递并授权首轮（只写数据库，起写与 POST 仍只经派发 executor）。寄售关闭时这六条循环都照存量收口运行：已成交订单的首次派发、补寄与交割、卖款、退款首轮是续办旧权利，新购买已在购买入口截止；存量探针已包含恢复循环的未决待办，只剩这类工作（即使未装配邮件）也会启动寄售任务。外部访问暂停期间派发、补寄、退件 Take 与订单复核不领取新工作。派发与退件 Take 空闲 5 秒一轮，补寄、下游首轮、恢复与订单复核空闲 30 秒一轮，失败按 1–30 秒退避；六条循环的指标都计入 `consignment-maintenance`。恢复（三类待办）、补寄与下游首轮每次扫描按 `(排序键, 主键)` 键集分页（每页 64）走完全部待办：评估后不写任何行的项（自动重列未就绪、提醒尚不需要、确定拒绝、来源不符）下一轮仍会被选中，分页让它们不会占满整页、饿死排在后面的项；游标只活在本次扫描里，不跨轮、不作事实来源，读不满一页即结束。派发在领取之后、起写提交之前的任何失败（衔接被拒、传输暂不可发、登记尝试或起写被拒、存储不可用）都按持有的 token 与 fence 释放履约 claim，并按 15、30、60、120、240、480 秒、之后封顶 900 秒写持久退避（停机让出只释放、不计退避）；领取按义务创建顺序先到先服务，失败项因此不会在租约轮换后回到队首挡住排在后面的交割。起写提交结果未知时不释放。起写之后，只有发信传输能证明本次许可没有发出任何写信页请求（许可或凭据不符、达到截止、写信页预检未通过、请求没有越过发出边界、装备准备阶段失败）时，executor 才以同一命令 ID 有界重试（至多 5 次）提交作废：原件腿的投递回到待领取，至少 120 秒后以新 fence 重新起写同一封信，同一投递累计第 5 次作废转人工；现金腿不作废。作废在重试内没有结论（日志码 `dispatch_void_unconfirmed`）或被拒时按结果未知收口。其余派发结果未知只记未知、留在“已起写、无终局证据”，不重发，只凭 Sent 得证收口：订单复核循环在没有待领取的复核工作时做自动只读补证，按 `(起写时刻, 尝试 ID)` 游标每轮取 16 条“投递停在 `sending`、租约已过、未作废、无 Sent 绑定”的当前尝试，对到期项按原 attempt 冻结的 Send 身份只读查 Sent（每轮至多 4 次远端读取；同一尝试首次立即，之后从 5 分钟起翻倍、封顶 1 小时），查到即经既有证据写口补记 Sent 绑定，查不到的原样停在未知；游标与节拍只在进程内存里，重启后从头再读一遍。这项读取与人工订单复核共用一条独立的只读 Sent 枚举：从最新页读到早于该尝试起写所在分钟的行或真实末页，不读取也不推进邮箱维护的 Sent 扫描水位与每日完整校验，同账号之后的发信与巡检不影响它能否查到；页数上限或时间预算内没有读到起写所在分钟之前、或列表顺序与分页异常时，本次读取按“无法确定”处理。早于迁移 000172 登记时刻起写的存量尝试不参加自动补证，进程的首个空闲轮以日志码 `dispatch_legacy_unbound` 报告其条数，只经人工触发的订单复核处理。订单复核与收款确领的只读观察只要求当前会话是起写时同一凭据的同一版本，不比较运行代次，Worker 重启后照常可用；凭据 ID 或版本已变时不读 Sent、保持待确认。退件 Take 与寄售处置共用同一条写前重读：冻结清单带所引观察行持久的主题摘要，重读按它精确比对。退件 Take 的写前准备失败按结论来源分三路，重领时刻持久在投递上、由下一次领取读取（内存定时器只用于唤醒）：暂时性失败（会话、限流、账号忙、Worker 侧准备超时）放回并按 5 秒起翻倍、封顶 300 秒重试，日志码 `return_take_retry`（info）；没读到可判定的页面（协议漂移、页面的世界声明读不出、动作区或清单解析不出、身份证据没证明出来；仍有附件却不可领取的退件也归在这一类）放回并按 15 分钟起翻倍、封顶 6 小时重试，永不自动终局，日志码 `return_take_unreadable`（warn）；页面读得出来并给出否定结论（清单变了——含附件已被领走、收件人不是 Bot、原信 COD 不为 0）转人工核对、不再领取，日志码 `return_take_reconciled`（warn）。已有起写事实的工作不会被放回。寄售系统退件沿用原邮件 MID：收件轮询的首次决定仍一律隔离，只有装备腿的退件经 Admin 解除隔离为接管后才建立退件 Take 工作，现金腿的退件仍只隔离，这条循环领取的只有前者。派发不起写的两种情形（会话没有持久凭据、冻结身份带 Credits）与订单复核的结果口径见[ops/README.md#寄售市场的停用与恢复](../../ops/README.md#寄售市场的停用与恢复)。

**收款与确领推进循环。** 与派发 executor 同条件接入（MoogleMail 读取器/传输与凭据域密钥环都已装配），寄售关闭但仍有存量时照常运行。它对已成功派发、已绑定 Sent 的寄售轮只读 Sent 详情（不 POST、不 Take），读到已领取时经既有写口记录证据并推进：main 原件 COD 先 `certify_cod` 再 `prove_handoff`，isekai 载体 COD 只做付款认证，isekai 原件交割与撤回寄还只确领，卖款与退款记现金确领（同事务 `claimed`）。当前已签收 `consignment_dispatch_collected_v2` 验证器，满足条件时自动读取与推进；遇到未签收旧观察或外部访问暂停时不读远端、保持等待；严格现金模式的收款认证先经 Worker 已装配的同一 MoogleMail gateway 的内部证据入口（用途 `ConsignmentCollection`，绑定已绑定 Sent 的那次起写尝试）取同 UID 的新鲜 main 现金观察：认证 UID 与收据 UID 不符、用途不符、缺现金或已过期时只等待，余额是否覆盖占用由存储认证事务在 UID 账户锁内复验。每次扫描按页（32）走完全部待办，空闲 300 秒一轮，失败按 1–30 秒退避；指标计入 `consignment-maintenance`。

## 退出

第一次终止信号：关闭入口，立即取消未登记交接的工作且不释放 claim；已登记交接或关键段共享一次默认 60 秒截止，之后普通收口默认 10 秒，PM 与主 runner 一起等待。超时或第二次信号强制非零退出，跳过可选 tracing 刷新。独立邮箱维护任务同样受监督：停止后不开始新 `sweep` 或 Read Mail 观察。运行时故障（control 停止、PM 循环停止、持久化循环退出、凭据所有权失效）同样触发排空并**总是非零退出**，由 systemd（`Restart=on-failure`）或 `auction-server` 重启；已领取任务靠持久租约恢复，发送中的外部写入只读对账，不因退出重复发送。

delivery/PM/discard 在持久围栏调用前登记交接，围栏开始即受保护；登记不授权外写，只有围栏确认提交才执行外部操作。论坛在持久 claim 下的第一个实际 POST 前登记。未收口 drop 只减少活动计数并记录未知边界，不补写持久状态、不授权重发。配置、unit 与完整回退见[ops/config/README.md#排空与停止预算](../../ops/config/README.md#排空与停止预算)。

## 数据库与 SLI

启动装配向 `RuntimeSwitches` 注入 TOML 就绪/SLI/邮件隔离/指标转发拒绝基线以及 `DispositionReadMode::Shadow` 告警读侧基线并启动开关刷新任务，Worker 另负责为已到期的覆盖追加 expire 事实；策略、开关与刷新语义见[ops/config/README.md#就绪策略](../../ops/config/README.md#就绪策略)与[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)，操作见[ops/README.md#运行时开关](../../ops/README.md#运行时开关)。profiled 模式使用 `auction-worker`，`[database_pool]` 默认物理上限 16、长期预留最坏 3（邮件与论坛 Cookie 所有权、投递 LISTEN）；服务超时见[ops/config/README.md#数据库连接分档](../../ops/config/README.md#数据库连接分档)。

有数据库且 `metrics.enabled = true` 时建立独立 SLI 任务：`metrics.sli_snapshot_enabled` 默认 false，经 Worker 专用开关 `metrics_sli_snapshot_enabled` 在线覆盖；每 60 秒至多借一个空闲连接、两秒预算只读轮次，失败只降级指标、保留旧快照。见[ops/README.md#sli-基线与容量观察](../../ops/README.md#sli-基线与容量观察)。

## 部署

unit 示例见[ops/deploy/systemd/auction-worker.service.example](../../ops/deploy/systemd/auction-worker.service.example)（`RuntimeDirectory=hv-auction/worker` 管理 control socket 目录）。每个部署只运行一个 Worker 实例。
