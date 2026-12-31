# 数据库契约

[docs/README.md](../README.md) · [migrations/postgres/README.md](../../migrations/postgres/README.md) · [crates/auction-storage/README.md](../../crates/auction-storage/README.md) · [ops/deploy/retention-policy.v2.json](../../ops/deploy/retention-policy.v2.json)

唯一支持的数据库是 **PostgreSQL 18**。运行期 SQL 由 `auction-storage` 拥有，schema 由[migrations/postgres](../../migrations/postgres)中的追加式迁移定义（最高版本见[migrations/postgres/README.md#索引](../../migrations/postgres/README.md#索引)，另有 SQLx 管理的 `_sqlx_migrations`），编译期内嵌进各原生程序。

## schema 身份与版本

- `auction_schema_identity` 是单行表，记录应用名与基线版本，用来区分“Auction 的库”与其他库（备份与恢复都会核对它）。迁移只在空库或已有迁移记录的库上执行；没有迁移记录却存在当前数据库用户对象的库被拒绝。对象盘点只计算目标数据库内对象，集群级 foreign data wrappers、servers 与 user mappings 不使目标库失去空库状态。
- `_sqlx_migrations` 记录已执行的迁移。已知版本逐条核对完整序列、成功状态及 checksum，少数历史摘要仅接受[migrations/postgres/README.md#执行兼容层](../../migrations/postgres/README.md#执行兼容层)显式允许的值。readiness 默认保持完全匹配；仅显式兼容模式允许下述已登记的未来后缀。恢复预检、备份、盘点及迁移执行的严格版本边界不放宽。
- 普通启动**从不**隐式迁移。迁移只能通过 `auction-cli db migrate`（或 `service start/restart`）以及合并部署首次初始化执行，见[apps/auction-cli/README.md#数据库](../../apps/auction-cli/README.md#数据库)。迁移与建库、重建、恢复一样必须用迁移 owner 凭据（`--owner-secrets`）；服务运行账号没有 DDL 权限。
- 迁移只向前，不提供回滚；已发布的迁移文件永不修改。

### 迁移兼容登记与就绪

`public.schema_migration_compatibility` 由迁移 owner 拥有：`version bigint` 为主键且必须大于 74；`level text` 非空、默认 `breaking`，闭集为 `compatible` / `breaking`；`recorded_at timestamptz` 非空、默认 `CURRENT_TIMESTAMP`，表示登记事务时间。迁移名仍由 SQLx history 提供，不重复存储。UPDATE、DELETE 与 TRUNCATE 均由触发器以 `55000` 拒绝；不得改写旧等级，修正只能新增迁移。该表永久保留，不授权清理。

001–074 不回填，**缺行即 breaking，绝不视为 compatible**；075 建表并登记自身为 `breaking`。此后每个迁移在自身 SQLx 事务内、以末尾唯一一条规范 INSERT 登记本版本。SQLx 随后在同事务写入本版本成功记录，因此不建立即时外键。登记编写与分类依据见[migrations/postgres/README.md#兼容分级与登记](../../migrations/postgres/README.md#兼容分级与登记)。

令 `E` 为二进制内嵌最高版本、`D` 为数据库最高版本：

| 数据库状态 | schema 就绪判定 |
| --- | --- |
| `D < E` | 所有模式均拒绝，不能用兼容登记补足未执行迁移 |
| `D = E` | 所有模式均要求完整历史严格匹配，失败记录、缺项及未知摘要均拒绝 |
| `D > E` | `strict` 拒绝；`shadow` 实际仍拒绝、同时观测兼容判定；`compatible` 仅在已知前缀严格匹配且 `E+1…D` 连续、全部成功、每个版本均登记为 `compatible` 时通过 |

超前判定以 `_sqlx_migrations` 实际记录 LEFT JOIN 登记表驱动，在同一个有界可重复读只读快照中完成；缺表、缺行、未知等级、breaking 或查询失败均拒绝。旧二进制无法核对未来文件的内嵌 checksum；未来后缀依据同事务成功记录与兼容声明接受，不能据此放宽已知版本摘要校验。

模式配置见[ops/config/README.md#就绪策略](../../ops/config/README.md#就绪策略)；回退前必须显式切换 `compatible`，且目标旧程序须已包含本逻辑，详见[ops/deploy/RECOVERY.md#程序回退](../../ops/deploy/RECOVERY.md#程序回退)。审计、Public relay 等其他就绪条件继续生效；Worker control `/v1/health/ready` 使用同一数据库就绪判定。

## 表分组

分组与[ops/deploy/retention-policy.v2.json](../../ops/deploy/retention-policy.v2.json)的数据族一致。审计、资金、业务历史、身份与配置族仍是 `retain_forever`；只有运行态族带期限：`service_heartbeats` 过期后 30 天、`realtime_events` 30 天、已解决的 `realtime_failures` 90 天、已注销或截止过期满 30 天的会话、加密邮件诊断文件普通 7 天/写入未知证据处置后 90 天。`auction-cli db inventory` 只统计、不授权任何归档或删除；`auction-cli db retention-dry-run` 只读统计候选行与文件数并写带 run id 的回执，实际删除必须另行批准。

### 运行态保留清理

`auction-cli db retention-purge` 是唯一执行删除的入口，只覆盖代码内闭集：`service_heartbeats`、`realtime_events`、`realtime_failures`、`public_sessions`、`admin_sessions` 与加密邮件诊断文件。审计、资金、结算、拍卖历史、身份与配置表没有删除路径。

- 前置绑定：只接受 15 分钟内、由当前编译制品政策（版本与 SHA-256）生成的 `db retention-dry-run` 私有回执；数据库名、run id、迁移前缀（当前最高版本）与政策身份必须一致，否则在变更前拒绝。
- 逐数据族批准：预览输出每个族的 `approval_token`，令牌是 SHA-256 摘要，绑定数据库、演练 run id、政策摘要、族名、候选行/字节与表级候选计数。`--execute` 必须逐族提供 `--approve <family>=<token>`、逐字确认 `PURGE <database>` 与不可覆盖回执路径。
- 边界与保护：心跳按 `expires_at <= 演练快照时间 - 30 天`；事件按 `created_at <= 快照 - 30 天` 且跳过被失败记录或重放关系引用（RESTRICT）的行；已解决失败按 `resolved_at <= 快照 - 90 天`，`resolved_at IS NULL` 永不删除；会话只删除已注销或有效截止过期满 30 天的记录，有效与永久会话（两个截止为 NULL）永不删除；文件只删除普通过期证据，写入未知证据（含超过 90 天保全窗）永不自动删除。
- 有界执行：每批一个独立事务，默认 500 行（1–5000）；每批使用 `statement_timeout=30s`、`lock_timeout=2s`。删除谓词与只读演练一一对应，批准计数是硬上限；候选在演练后增加时只删除上限内最旧的行，其余报告为 `remaining_candidate_rows`，终态 `partial_limit_reached` 并须重新演练。执行顺序先清理已解决的失败，再清理事件，使同轮解除引用的事件也能在上限内收敛。
- 失败与回执：批次失败时已提交批次保留；回执（`auction-retention-purge-receipt.v1`）精确记录每表批准/删除行数、`pg_column_size` 行载荷字节、批次数、剩余候选与阻断行，以及文件族实际 unlink 数与字节；顶层 `deleted_rows`/`deleted_row_bytes` 只汇总数据库行，文件计数只在 `filesystem` 与文件族结果中报告。无论成功、部分完成或失败，都追加一条只追加审计 `auction.retention.purge`（`entity_type=retention_purge`，`actor_type=system`、`actor_id=auction-cli`、`source=system`；metadata 含演练 run id、政策摘要、各族计数、终态与回执备注（含跳过的数据族与剩余计数失败的表），CLI 执行时另并入主机身份 `entrypoint=cli`、`os_uid` 与可选 `sudo_user`）；审计写入失败本身使终态为 `failed`。文件族先于数据库行删除，删除前要求演练回执距到期还剩至少 60 秒。artifact 读取/绑定预检失败时，CLI 写本地失败回执（`outcome=failed`、`execution=null`、实际文件结果与固定错误码）；artifact 消费失败时数据库行族全部跳过，存储层返回 `filesystem_artifact_audit_failed` 失败回执并尝试追加审计；审计追加失败时终态为 `failed`，此前没有失败码时记 `audit_append_failed`，已有失败码保持原值，备注写明审计未追加。已消费摘要拒绝重放。
- 文件族结果必须引用 CLI 在实际 unlink 后 create-new 的 `auction-retention-filesystem-purge-artifact.v1` 私有 JSON 证据，SHA-256 覆盖精确 `serde_json::to_vec` 字节；数据库端只接收 artifact path 与摘要，再核对 execution/dry-run UUID、数据库、族、批准 token 摘要、政策版本/摘要、批准上限、根身份摘要、时间、终态与逐项计数。`outcome` 闭集为 `complete`、`partial_limit_reached`、`failed`；`filesystem_root_identity_sha256` 必须匹配批准 dry-run 中绑定的配置目录身份。计数/终态不一致、未知字段、过期证据或已消费 artifact 摘要均失败关闭。
- 本命令不新增迁移；删除只使用迁移已授予运行账号的 `DELETE` 权限。文件族要求目录为 0700、文件为 0600 且单链接，持锁扫描后按修改时间从旧到新删除。

### 配置与 schema

| 表 | 内容 |
| --- | --- |
| `auction_schema_identity` | schema 身份（单行） |
| `schema_migration_compatibility` | 迁移兼容声明，只追加、永久保留；缺行失败关闭 |
| `worlds` | 业务世界（`main`、`isekai`）及启用状态 |
| `rules_documents`、`rules_admin_commands` | 站点文档（`kind`：`rules` 规则、`about` 关于）与发布命令账本；表名是历史名称。文档身份为（`kind`，`locale`），每篇独立做版本 CAS；账本记录带 `document_kind`，同一 `command_id` 不能跨文档种类重放。迁移 `000107` 为还没有规则的语言预置五种语言的规则文档（版本 1，发布者 `system`）；迁移 `000169`（`compatible`）只对正文与 `000107` 原文逐字节相同、版本 1 且发布者为 `system` 的行更正措辞并升到版本 2，不改结构与权限；迁移 `000179`（`compatible`）按同样口径为韩语文档补上漏掉的半句并升到版本 3 |
| `runtime_config_admin_commands` | runtime 配置更新命令账本（文件写入的恢复依据）。`digest_version` 为 2 的行，`request_digest` 是原始请求的摘要：请求省略兼容字段与显式写出该字段（含显式写出默认值）是不同请求，落成的候选只经 `new_fingerprint` 绑定，同一 `command_id` 只有原样重试才返回原结果。升级前写入的 1 版行摘要按落成候选计算，不改写、不回填，同 ID 重试仍以该行候选补回请求省略的字段后比较。迁移 `000110` 把版本闭集放宽为 1、2。账本里同时至多一条结果未定的命令（`pending` 或 `unknown`，由唯一索引保证）。开始替换文件前命令先记为 `unknown`/`replace_unknown`，应用后转 `applied`，确定没写成时退回 `pending`；所以 `pending` 表示没有写成过。锁内文件仍是旧内容、且候选确定通不过校验的 `pending` 命令记为 `unknown`/`candidate_rejected`：这是终态，不再占用该名额，同一 `command_id` 重放固定返回未生效（迁移 `000182`）。其他 `unknown` 命令可能写过文件又被改回，不改为该分类。部署配置读不到或已变化时无法判定，照常重试。需要人工处理的情况见[ops/deploy/RECOVERY.md#runtime-配置命令需要人工核对](../../ops/deploy/RECOVERY.md#runtime-配置命令需要人工核对) |
| `runtime_switch_events` | 行为开关的只追加事实兼命令账本；最新事实解析、期限与重放见下文 |
| `mail_template_events` | 出站通知模板的只追加修订事实兼命令账本；生效规则与重放见[出站通知模板](#出站通知模板) |

### 拍卖与竞价

| 表 | 内容 |
| --- | --- |
| `auctions` | 场次：世界、期号、状态、冻结的经济/结算/恢复策略快照、计划/有效截止、`state_version`、早鸟窗口内场次的最早收件时刻 `intake_opens_at`（赛季开始，也是旧赛季装备不能重列的边界；迁移前的场次保持 NULL，不回填）。身份字段（世界、期号等）由触发器禁止修改 |
| `lots` | lot：装备、编号、状态（pending/live/sold/unsold/withdrawn）、起拍价、当前价、领先者、有效截止、慢速代理到期、`state_version`；再次上拍已登记装备的 lot 另存本次读到的 `equipment_attributes` 与 `equipment_collected_at`（迁移 `000184`，`compatible`；同空同非空，写入后不改，恢复重列照原 lot 复制），为空时沿用 `equipment` 的值，读取一律 `COALESCE(lots.…, equipment.…)`，所以装备升级后再拍不会改变以前场次的显示 |
| `equipment` | 装备公开属性（世界内按外部装备 ID 唯一）；`attributes.stats` 保持名称到 value/Base 的对象，HTML 新快照按[crates/auction-integrations/README.md#关键行为](../../crates/auction-integrations/README.md#关键行为)保留完整属性键，历史键不改写；迁移 `000128` 以复合外键约束 lot 分类快照，已有 lot 引用时禁止变更装备分类 |
| `equipment_secrets` | 加密保存的装备 key（`equipment_data_key` 信封） |
| `auction_commands` | 竞价与生命周期等命令的幂等账本（命令 ID、种类、聚合、请求摘要、结果） |
| `bids` | 被接受的出价事实：金额、机制（ordinary/proxy）、接受后的截止与版本；**只追加**，同一命令内事实序号连续 |
| `bid_proxy_authorizations` | 代理授权当前状态 |
| `bid_proxy_authorization_transitions` | 代理状态转换事实，只追加、序号连续 |
| `auction_submissions` | 经邮件投稿进入场次的装备来源（邮箱、邮件 ID、卖家） |
| `auction_intake_targets`、`auction_preview_items` | 各世界当前接收投稿的草稿场次；预览目录项 |
| `scheduled_rounds` | 周排期与早鸟场次的轮次身份（`early-bird:YYYY-MM-DD:N`，N 为 0 时是赛季前场次）。迁移 `000170`（`breaking`）起唯一性只约束 `status = 'active'` 的行：常规周按世界+本地周（`scheduled_rounds_weekly_active_key`）、早鸟按 `slot_key`（`scheduled_rounds_slot_active_key`）最多一个 active 轮次，已取消（`missed`）的轮次不再占住该周或槽位；按身份读取时 active 行优先，其次取最新一行。`phase_command_key` 只在同一周（槽位）已有轮次时于插入时写入（值为本轮次 ID），之后不可修改（触发器 `scheduled_rounds_phase_command_key_immutable`，SQLSTATE `23514`）；它非空时 Preview/Open 命令 ID 由它派生，为空的轮次（全部历史行与每周首个轮次）沿用按周或槽位的派生。开拍或取消时建立的后继，其轮次、场次与创建命令 ID 由前驱场次 ID 派生 |
| `auction_forum_sync`、`forum_sync_admin_commands`、`auction_forum_bid_commands`、`auction_forum_catalog_pages` | 论坛主题同步状态（含租约与 fencing）、人工授权、回帖竞价命令、目录分页帖 |

论坛回帖导入游标不单独建表：增量扫描以 `auction_forum_bid_commands` 中该主题 `post_number` 最高的行作为“已处理到的最大帖子 ID”，页号由楼层与每页 20 楼换算。每轮仍读取固定楼层所在页，并先核对游标页仍包含该 `post_id`；帖子被删除或楼层前移时回退完整扫描；主题仍有 `pending` 行或场次已停止接收回帖时直接完整扫描。

`auction_forum_bid_commands` 同时记录从未执行的命令：身份不可用（`identity_unavailable`）与 lot 不可竞价（`lot_mapping_missing`）的行由回帖 Worker 直接以 `rejected` 写入，不经过 `pending`，自然键已有行时保持原结果，之后的扫描读到该行即不再执行；已收口的行（`applied` 且附带的 `notify` 也已收口，或 `rejected`）不再逐条调用登记入口重放；`start` 这类没有写明金额的行 `amount` 记 0。失去执行条件的 `pending` 行以 `command_abandoned` 收口：同一事务先在 `auction_commands` 插入同 `command_id` 的作废记录（`command_kind = 'void_forum_bid'`、`result_code = 'voided'`、聚合为场次 ID），插入冲突且既有行是已接受的 `place_bid`（结果 `OK` 或 `accepted`）时改记 `applied`，其他既有结果失败关闭；迟到的同 ID 出价因此只会得到命令冲突。`notify` 行不写作废记录。

`auctions.policy_snapshot` 的竞价版本在创建场次时冻结：既有 `schema_version=4` 解码为竞价 v1；新建场次写入 `schema_version=5`、数值 `bidding_version=2`，统一最低增量并允许代理用尽上限反超。迁移 `000069` 仅放宽快照 CHECK，拒绝 v5 缺少版本、版本非数值 2 或未知 schema，不回填或改写任何旧场次。普通竞价、慢速到期、Final 与账户代理降额能力共用该版本；历史事实和命令结果保持原样。竞价规则字段缺失或为 JSON null 时，竞价、结算快照与账户代理读取一律失败关闭，不按常量兜底；Public 当前场次与实时预检读取的 `proxy_default_mode` 同样如此。价格语义见[docs/business-rules.md#代理竞价](../business-rules.md#代理竞价)。

### 寄售市场

寄售表由 `auction-storage` 的寄售与密钥维护模块拥有。外键均拒绝删除被引用的行。既有 `equipment`、`lots` 只用作历史证据，旧装备编号保留原文。

| 表 | 内容 |
| --- | --- |
| `consignment_listings` | 挂单投影：卖家（本站账户或匿名自填游戏名，迁移 000138）、世界、装备正十进制编号、不可变模式、标价、冻结的计价版本与费率、状态版本、启用代次、登记时拉黑历史 ID 集合与计数、当前快照与期限 |
| `consignment_listing_lot_baselines` | 两种模式各自在首笔登记命令事务中已见的 lot 集合，只追加。由数据库写入的登记事务标识与首版命令校验共同约束写入 |
| `consignment_listing_auction_conflicts` | 基线外已提交的 lot 关联，按挂单与 lot 去重，只追加；每条关联绑定观察事实的命令 |
| `consignment_snapshots` | 同一挂单每个解析代次最多一份只追加的安全观察，绑定世界和装备编号。当前快照使用延迟复合外键，必须属于本单 |
| `consignment_registration_secrets` | 用固定且独立的 AAD UUID 密封登记凭证。退休时同一次更新清空密文、nonce、密钥标识和指纹，保留身份与退休时间，禁止恢复信封 |
| `consignment_replay_keys` | 加密包装的登记重放 HMAC 比较密钥，最多一项可供新登记写入；旧项继续验证既有命令。轮换装备数据密钥时重包，账本保持原样 |
| `consignment_commands` | 跨操作与目标全局唯一的命令 ID，保存 actor、规范输入摘要、首次结果和安全回执，只追加。仅登记引用比较密钥；内部重放保留冻结期限、终态原因或下次调度时刻及安全失败分类 |
| `consignment_events` | 每个挂单版本的一条内部迁移事实，只追加；挂单写入须在提交前持有本事务创建的最终命令和匹配的同版事件 |
| `consignment_lookup_work` | 每个挂单与代次一项持久解析工作，计次上限六次。排队有下次时刻，领取有完整租约、正计次与围栏，完成或取消有完成时间。`network_deadline timestamptz` 保存本次领取的网络硬截止，在 `leased` 时必填、有限且不晚于 `lease_until`，其他状态为空。续租沿用本次网络硬截止，租期上界为该时刻加五秒。Worker 重启后的回收和关停也使用持久化的期限 |
| `consignment_lookup_control` | 服务共用单例。保存准入代次、全局许可与冷却、Worker 就绪期限和扫描游标。初始化关闭，初始代次为 1，四个许可持有者字段同时为空或同时存在 |

- 模式为 `direct` / `consigned`，世界为 `main` / `isekai`。标价为 1–1000000000 Credits，计价版本为 1，费率为 0–9999 bps，`direct` 固定为 0。活动态为 `resolving`、`displayed`、`awaiting_deposit`，同卖家、世界与装备在活动态最多一条。任何卖家在同世界与装备上最多占用一个已核验名额，适用于后两个状态。两个部分唯一索引仅以持久状态为谓词。
- 解析中无快照，展示仅接受非寄售，待寄仅接受寄售，两种发布态均须有快照。拒挂按原因区分能否保留待核观察。关闭与过期保留已见快照和截止，已终结的行禁止继续迁移。业务事务同提交写回执、挂单版本、事件以及 `audit_records`。审计关联命令、actor、动作、挂单及安全处置。玩家与 Admin 写命令只在首次审计保存 `request_id`，重放沿用原回执和审计。已仲裁的确定性拒绝也写回执与拒绝审计，无版本变化时不新增挂单事件。解析重排记录工作事实。审计与快照只写安全事实，登记请求的原始装备链接、装备 key、来源响应原文及领取 token 不进入回执、快照或审计。运营下架说明属于私有审计，由应用过滤后提交。应用映射数据库错误时只读取 SQLSTATE 与约束名，不记录也不转发 PostgreSQL 的 `DETAIL`。
- 比较本次写入的 `updated_at` 与旧 `expires_at`，恰好相等即到期，发布、改价与主动关闭均被拒。允许按旧状态到期，拍卖碰撞、卖家失格与服务停用等优先的系统强制关闭仍可写入。
- 寄售写命令按 UUID 版本划分命名空间。玩家（`public_user`）与 Admin（`admin`）只接受 UUIDv4，应用拒绝其他版本并返回 `400 invalid_command_id`，无需调用命令仓储。Worker（`worker`）的解析提交与系统（`system`）的清退使用应用层按挂单或工作身份及规范输入派生的 UUIDv5。数据库按 actor 检查版本，防止客户端占用解析或清退命令的 ID，导致后台提交回滚。
- 寄售命令、挂单、事件与基线必须在同一个顶层事务内写入，不得使用保存点。登记、改价生效、关闭、解析发布、拒挂及到期等新增挂单版本的成功回执，须匹配本事务事件的命令、挂单、版本及种类。`unchanged`、确定拒绝、仅解析重排和仅追加碰撞关联不要求挂单版本事件。`lease_lost` 是迟到解析提交的围栏结果，不进入命令账本。活围栏遇到强制终止时，系统 `auto_close` 的事件与 Worker `apply_lookup` 的 `409 listing_not_active` 拒绝同提交。拒绝回执只带挂单 ID，版本、状态与标价均为空；v2 命令的挂单目标不存在时回执外键无法引用它，确定拒绝不落回执也不写审计。
- `consignment_eid_alias(text)` 对全串 ASCII 数字去前导零，全零或非法输入返回 NULL。按世界与规范 EID 匹配 lot，比较留在文本域。基线和碰撞对同一挂单互斥。目录、计数、本人有效状态、发布与清退用同一个基线差集检测已提交 lot。新读快照看到差集时立即隐藏，不等写侧收口；流拍不恢复旧挂单。`equipment_consignment_eid_alias_idx` 支持按世界和规范 EID 查装备，`lots_equipment_id_idx` 支持按装备查 lot，两者服务于历史读取、碰撞和有效活动额度查询。
- 登记事务持有卖家锁，从同一快照冻结该卖家的 `blacklist_baseline_ids` 与历史计数。数组不含 NULL 元素，元素个数等于计数，登记后由状态触发器冻结，运行账号无列级更新授权。独立清退要求拉黑事实归属本单卖家，且事实 ID 不在该数组中。业务时刻与 UUID 大小均不代表提交顺序。
- 公开读取还要求准入代次匹配、当前时刻早于截止、卖家有效且无生效黑名单、拉黑历史计数等于登记值，并使用属于本单的当前快照。补扫逐单重读证据，按挂单 ID 分页并回绕；游标只决定扫描起点。解析领取与全局许可由同一事务更新，取消可保留在途许可的时间栅栏。
- `consignment_history` 永久保留全部挂单、解析与收件代管历史事实，`consignment_key_material` 永久保留登记、重放、预约与证据信封四张凭证表并按敏感备份制度管理，工作和许可归 `ephemeral_current_projections`。保留策略不授权删除，凭证退休按列清空。

#### 收件、代管与处置表（迁移 000134）

迁移 `000134` 新增 29 张表。分族：`mail_provenance` 为认证会话、原信 K、观察、首次决定、隔离、终局与解除；`consignment_history` 为季窗与季通知、预约、逐件接受、实物、代管 position/代/事件/控制与交接；`settlement_compensation_recovery` 为交给恢复流程的接管以及处置 work/attempt/起写/证明；`mail_evidence_envelopes` 与 `consignment_reservation_secrets` 归 `consignment_key_material`；`consignment_mail_readiness` 与 `mail_quarantine_rechecks` 归 `ephemeral_current_projections`。既有 `equipment`、`lots`、`inbound_mail` 的结构、旧键与旧解码不变，不新增 UID、不回填。

| 表族 | 表 | 职责与关键约束 |
| --- | --- | --- |
| 证据会话与收件就绪 | `mail_evidence_sessions`、`consignment_mail_readiness` | 会话绑定当前 active 的 `mail_cookie` 凭据（种类、作用域、版本）与运行代次；每个世界一行就绪，`valid_until > checked_at`，记录允许发件人、校验器版本与 detail/take/return 能力。 |
| 原信 K、观察与派生事实 | `mail_originals`、`mail_original_links`、`mail_envelope_observations`、`mail_observation_conflicts` | 原信键为 `(bot_uid, world_id, external_mid)`；链接按 `(mailbox_key, external_mid)` 唯一并同时绑定旧 `inbound_mail` 与认证观察；观察按远端观察 ID 唯一，冲突只追加。`derived_facts` 只保存安全闭集事实（含 `legacy_*`、逐件 `world/tradeable/history_ok`）。迁移 `000167`（`compatible`）给观察表新增可空 `body_code_digests`：正文预约码摘要按正文顺序拼接（每件 32 字节，1–20 件），隔离复制行原样带过；NULL 表示未证明（正文读不出、不合规或为此前写入的行），不得据此接受。不存正文与原码。 |
| 首次决定 | `mail_initial_decisions` | 每封原信最多一条首决，种类为 `accepted`/`return_decided`/`archived_empty`/`quarantined`；隔离决定必须有隔离 ID。 |
| 隔离与重检 | `mail_quarantines`、`mail_quarantine_rechecks` | 隔离按原信唯一，状态 `active`/`released`，原因与重读定位为安全闭集；重检按 `(隔离, 请求版本)` 至多一条 queued/leased 工作，状态 `queued`/`leased`/`done`/`cancelled`，租约、围栏与完成时间形状匹配。 |
| 终局槽与解除 | `mail_final_dispositions`、`mail_quarantine_releases` | 每封原信一个终局槽，种类为 `accepted`/`return_decided`/`archived_empty`/`acquire_return`/`auction_return_case`/`auction_recovery_return`；解除按隔离唯一，版本与终局种类匹配，旧 owner 两支分别绑定原退件案件或恢复接管，互斥。 |
| 处置工作、起写与证明 | `mail_disposition_work`、`mail_disposition_attempts`、`mail_disposition_write_starts`、`mail_disposition_proofs` | 每个终局/季通知至多一个工作（Take/Return/Send）；尝试按投递与 fence 唯一；每工作至多一次起写许可；证明按 `(工作, 资产腿)` 只为 `take_proven`/`return_proven` 建唯一槽，`evidence_quarantined` 可追加。 |
| 预约与逐件接受 | `consignment_deposit_reservations`、`consignment_reservation_secrets`、`consignment_deposit_items` | 每个挂单至多一个 active 预约；令牌摘要唯一，状态 `active`/`retired`/`consumed`；密文信封退休时同一次更新清空四列。每封接受信的每个 item 逐件绑定原信 K、预约、卖家、listing 版本与实物，`(decision, ordinal/canonical_eid)` 与预约均唯一。 |
| 实物身份与强占用 | `consignment_custody_assets`、`consignment_equipment_claims` | 实物按 `(world, canonical_eid, season)` 唯一并绑定首次观察；强占用行按 `(world, canonical_eid)` 唯一，持有人只能是预约或 position 之一，revision 随事实推进。 |
| 代管位置与控制 | `consignment_custody_positions`、`consignment_disposition_generations`、`consignment_custody_events`、`consignment_custody_controls` | position 有八种状态，每个 item 一项；处置代按 position 与代次唯一，000134 只允许首代且非 `withdrawal_only`；事件按 position 版本唯一并约束状态迁移；控制只追加，每 position 至多一个 active `withdrawal_intent`。 |
| 交接历史 | `consignment_equipment_handoffs`、`settlement_recovery_return_handoffs` | 交接按装备身份绑定实物与季（`season_id` 为空时由触发器核对），来源恰为 lot 或 position 之一；交给恢复流程的接管按原信与退件邮件唯一，绑定恢复记录与付款/交付义务。 |
| 季窗与季通知 | `consignment_season_windows`、`consignment_season_notices` | 季窗只用于 isekai，`start < end` 且 `admission_cutoff < end`，季前天数 1–90；`(world_id, season_id)` 唯一，首次冻结后不因日历版本或预停天数变化改写（不变量 10）。季通知按 `(position, seller, kind)` 唯一；Worker 在预停点后逐 position 排队，并为每份通知在同一事务建立 `mail_disposition_work(action='send')` 与 `deliveries` 一行。 |

- 寄售处置投递的载荷还要求受保护 `mail_key`，其 world/MID 必须等于投递的 world/external_mail_id。
- 隔离首次写入时同事务追加系统 `recheck_quarantine` 命令（应用层派生的 UUIDv5）与 queued 重检工作；`legacy_subject` 只在同一条 `derived_facts` 里已有非空 `legacy_obligation_id` 时允许出现，交还旧 owner 时按 `legacy_obligation_id`、`legacy_subject` 与旧字段集补写。
- `auction_return_case` 的回执不另存 `obligation_id`：读取方经 `mail_quarantine_releases.case_return_mail_id`（以及同一 `return_mail_id` 的 `case_evidence_id`）回查原退件证据的 `obligation_id`，该值可为空；`mail_quarantine_releases` 表结构不变。旧拍卖直达路径不要求 K 映射成功，见[邮件流程](../guide/mail-flows.md#寄售寄件来信)。
- 交还旧 owner 时在同一事务补写兼容 `inbound_mail`、`mail_original_links` 与旧 `mail_commands` 完成事实；同键冲突失败关闭、不覆盖历史行，列与唯一键见[邮件来源](#邮件来源)，交接语义见[隔离邮件交还原 owner](../guide/settlement.md#隔离邮件交还原-owner)。
- `mail_envelope_observations.manifest` 逐项可带页面显示名 `name`（不超过 256 字节），处置证明按该显示名配对系统 marker；`reread_locator` 只保存邮箱键等重读定位，不编码观察事实。
- `consignment_listings` 的状态闭集扩展为全部持久态与 `held_off_market` 七种原因；000134 守卫允许 `awaiting_deposit→deposit_accepted`、`deposit_accepted→available/held_off_market/withdrawal_pending`、`available→held_off_market/repriced/withdrawal_pending`、`held_off_market→withdrawal_pending` 及 `held_off_market→held_off_market` 的 review 同态增版，`sale_pending` 与新增关闭原因由触发器拒绝。取得后的 `withdrawal_pending` 边只接受 `apply_mail_proof` 回执同时列出该件的 `listing_changes` 与 `custody_changes`（`held_reason` 为空）。旧 `resolving/displayed/awaiting_deposit` 的截止、快照与价格规则保持。`consignment_commands` 增加 `schema_version`（1/2）与类型化目标列；v1 的 actor/target/status/receipt 分支原样保留，v2 只接受 000134 的操作与命名回执形状。000134 的 10 个命令外键为 `DEFERRABLE INITIALLY DEFERRED`，允许逐件业务事实先于 `DepositWriter::finish` 写入、提交时统一校验。`consignment_events` 增加 `(command_id,listing_id,state_version)` 关联键。
- `mail_evidence_sessions` 只接受当前 active 的 `mail_cookie` 凭据；隔离观察的 `quarantine_version` 在写入时对齐当前隔离投影，历史观察不因后续版本抬升失效；`mail_quarantine_releases.kind` 与终局 kind 同名以服务复合 FK，wire 的 `decision_kind`（`accept`/`return`/`archive_empty`）由应用层映射。
- 整封接受的结构由 `DEFERRABLE INITIALLY DEFERRED` 触发 `c4_final_disposition_envelope_guard` 在提交前校验：原条数＝规范 EID 数＝消费预约数＝item 数＝新 position 数，逐项同 K/卖家/listing 版本事件/强占用且恰一个 Take；Return 恰一个，空信零工作，旧 owner 交接恰一个相容 owner 且零寄售资产工作。业务判定以[寄售市场](../business-rules.md#寄售市场)为准。`acquire_return` 保留协议值，但 000134 起任何成功行都以 `c4_acquire_return_intake_required` 拒绝。`lots` 的插入与装备身份变更触发 `c4_lots_equipment_guard`，对同一 `(world_id, canonical_eid)` 条件写 `consignment_equipment_claims`；强占用时拒绝，空闲行推进 revision。`c4_claim_transition_fact` 在提交前核对持有人变化：取得预约须有同事务同物 active 预约，预约换 position 须有同事务 item/position 与 consumed 预约，释放须有同事务 retired/consumed 预约或 position 终止代管事件及证明；无事实的换主或清空以 `c4_claim_transition_fact_ck` 失败。`consignment_equipment_handoffs` 的资产 FK 绑定非空 `(equipment_id,world_id,canonical_eid)`，季由 `c4_handoff_edge_asset_season` 核对，避免 `MATCH SIMPLE` 在 `season_id` 为空时跳过整条引用。

#### 寄售合同、义务来源与季末终态（迁移 000135）

迁移 `000135` 新增三张只追加表，都归 `consignment_history`：`consignment_contracts`（合同头：来源命令、挂单、position 与处置代、实物、世界、季窗、卖家与冻结身份）、`consignment_sales`（买家、冻结身份、成交价 P、费用 F、卖家所得 S、策略与资金边界）与 `consignment_withdrawals`（撤回子项；没有买家与金额列）。`consignment_sales` 的金额由 `c5_sale_quote_ck` 守恒：`F = floor(P * fee_bps / 10000)`、`S = P - F` 且 `S > 0`。运行账号对三表只有 `SELECT`、`INSERT`，授权入口再包装 `apply_auction_runtime_privileges_000134()` 并每次执行都收回两个入口的 PUBLIC/非 owner `EXECUTE`。`consignment_custody_positions` 新增 `UNIQUE (listing_id)`，一个挂单至多一个 position。

- **义务来源**：`settlement_obligations` 的 `auction_id`、`lot_id`、`origin_command_id`、`equipment_id` 放宽为可空，并新增 `contract_id`、`contract_kind`、`custody_equipment_id`。`c5_obligation_origin_ck` 要求来源恰有一个：拍卖行四列全有、合同三列全空；寄售行四列与 `submission_id` 全空、合同三列全有。寄售行的 kind 矩阵为 Sale 对应五种付款与结款类、Withdrawal 只有 `withdrawn_return`；世界与实物经复合外键绑定合同。来源与合同列在 `UPDATE` 时由触发器 `c5_obligation_origin_immutable` 拒绝。
- **图完整性**：延迟约束触发器 `c5_contract_graph_*` 在提交前核对每个被触及的合同：恰有同 kind 的子项；Sale 付款期限晚于创建时间；合同季窗与 position 一致；义务集合恰为固定形状（Sale main 3 条、Sale isekai 4 条、Withdrawal 1 条，含状态、金额、`carrier_credit`、收款人与前置）；每条义务恰有一行 `pending`/`send` 的初始履约，`dispatch_world` 与 `dormant` 同拍卖规则。库内不复算 v5 义务 ID，由应用层复核。
- **季末终态与占用释放**：`c4_guard_position` 允许 `in_custody` 与 `reconcile` 在季窗 `end_utc <= transaction_timestamp()`（等号即失效）时进入 `season_ended`，且不替换处分代；`committed`、`in_transit`、`handed_over`、`lost` 仍被拒绝。`consignment_custody_events` 的事件种类闭集为 `accepted`、`in_custody`、`reconcile`、`season_ended`，季末事件没有邮件证明。`c4_claim_transition_fact` 的“position → 空”分支对 `season_ended` 免邮件证明，改为要求同事务写入的季末事件与 position 终态、事件无 `proof_id`、占用的 `last_fact_id` 指向该 position 且季窗已结束；`handed_over` 与 `lost` 仍须同事务邮件证明。季末终态是既有 `season_close` 命令的同事务子事实，不新增命令操作码。

#### 寄售购买、资金、退件与拒收（迁移 000136）

迁移 `000136`（breaking）新增 23 张表，都归 `consignment_history`。事实表只追加，运行账号只有 `SELECT`、`INSERT`；五张可变投影表另有列级 `UPDATE`，且每个状态迁移由触发器限定为前进一步、身份列不可改：`consignment_refusal_cycles`（`state`、`closed_at`、`close_reason`）、`consignment_sanctions` 与 `consignment_account_work`（`state`、`version`）、`consignment_cash_return_blocks`（`state`、`cleared_by`、`cleared_at`）、`consignment_funded_sales`（`disposition`、`version`）。授权入口再包装 `apply_auction_runtime_privileges_000135()` 并每次执行都收回两个入口的 PUBLIC/非 owner `EXECUTE`。

- **购买状态机**：`consignment_guard_listing` 放开 `available→sale_pending`（同事务必须已有本挂单的 Sale 合同与 `committed` position）与 `sale_pending→closed(sold)`（同事务 position 已 `handed_over`）；`withdrawn_delivered`、`loss_confirmed`、`sale_pending→held_off_market` 仍被拒绝。`c4_guard_position` 新增 `in_custody→committed`（同事务 Sale 合同）、`committed→in_transit`（同事务原件腿派发尝试）、`in_transit→committed`（同事务原件腿退件消费）、`committed|in_transit→handed_over`（同事务确领证明）、`in_custody|committed|in_transit→reconcile` 与 `reconcile→committed|in_transit`，以及 `awaiting_take→season_ended`（季窗已结束、无处分代、取得工作无起写事实、同事务写入 `consignment_work_closures`）；`committed|in_transit|reconcile→season_ended` 与 `lost` 留待 000137。三个函数都以 000134 / 000135 的原文为底，差异只有这些分支。
- **确领证明与占用释放**：`consignment_handoff_proofs` 对 `(合同, 义务)` 唯一，绑定原件义务（`winner_equipment_cod`、`winner_equipment_handoff`，或迁移 `000180`（`breaking`）起撤回合同的 `withdrawn_return`）、处分代与原 Send 尝试；`consignment_custody_events` 增加 `handoff_proof_id`，`handed_over` 事件必带它且 `proof_id` 为空；`c4_guard_claim_fact` 的 `handed_over` 分支改认该证明（同事务写入、`last_fact_id` 指向它），`lost` 仍认邮件证明。`consignment_equipment_handoffs` 放宽 `consignment_delivered`。
- **确领写口 `prove_handoff`**（worker 命令，目标种类 `obligation`，命令 ID 由原物义务加原轮派生）：一个事务写入确领证明一行、position `handed_over` 与同版本 `handed_over` 代管事件、释放实物占用（`last_fact_id` 指向确领证明）、`consignment_delivered` 交接边（原卖家 → 买家，`proof_ref` 为 `consignment-handoff:<证明 ID>`）、挂单 `closed/sold` 与同版本 `closed` 挂单事件、`consignment_funded_sales` 由 `funded` 前进为 `original_claimed`、isekai 原件交割履约行满足（`proof_kind = mooglemail_sent_collected`）、卖款义务 `blocked → ready`、订单阶段事件，以及 `original_claimed` 回执。缺确领证据、验证器未签收、实收未认证或 position / 挂单不在可交付态时整笔回滚且不写账本；同轮原件已有退件接管时确定拒绝 `evidence_conflict`。撤回寄还件走同一写口：没有资金锁与实收认证，要求寄还履约仍为 `enqueued` 且衔接在本轮投递、position `in_transit`、挂单 `withdrawal_pending`；同事务写确领证明、position `handed_over`、释放占用、`consignment_withdrawn` 交接边（卖家 → 卖家）、挂单 `closed/withdrawn_delivered` 与同版本 `withdrawn_delivered` 事件、寄还履约满足、订单阶段事件和 `original_claimed` 回执。领取待办只列挂单仍在撤回中的寄还轮，季末已关闭的不再读取。退款转换（`convert_refund` 与 `convert_refund_in_tx`）同事务把 `buyer_refund` 由 `contingent` 转 `ready` 并清除履约行 `dormant`。
- **账本**：`consignment_commands` 的目标种类增加 `dispatch_round`、`dispatch_attempt`、`return_intake`、`obligation`、`receipt_key`、`buyer_cycle`，v2 操作增加 `purchase`、`reprice`（public_user）与 `authorize_dispatch`、`start_attempt`、`mark_write_started`、`record_evidence`、`acquire_return`、`start_return_take`、`consume_return`、`register_opening_attribution`、`certify_cod`、`prove_handoff`、`settle_cash`、`convert_refund`、`open_sanction`（worker），`acquire_return` 另可由 system 发出；结果码增加 403 `self_purchase`、404 `listing_not_found`、409 `price_changed/funding_boundary/opposite_payment_open/lease_lost`、503 `funding_unavailable`。`c4_valid_v2_receipt` 整函数替换，覆盖新分支的处置与字段；`purchased` 回执与同版本 `purchased` 挂单事件、Sale 合同（`origin_command_id` 等于命令）同事务绑定。
- **资金**：`settlement_funding_allocations` 新增 `consignment_contract_id`，唯一键改为 `UNIQUE NULLS NOT DISTINCT (uid, purpose, lot_id, consignment_contract_id)`（拍卖只带 lot、寄售只带合同，二者互斥，账户用途两者皆空），`purpose` 增加 `consignment_transit`、`fee`、`carrier_writeoff`，后三者只属于合同行；`settlement_funding_entries.kind` 增加 `claimed`；累计 issue 上限触发器（131 版）整函数复制并新增跨 source 守卫：贷入合同分配的 issue 只能来自绑定了收据的付款 source 或 `record_carrier`。寄售 `record_carrier` 只认 isekai 载体义务在 main 的冻结派发轮（1 Credit、COD P+1），“无附件”判据对投递载荷的 `equipment_ids` 与 `equipment_secret_refs` 都适用：至少出现一个，出现的都为空数组（000137 重建 `settlement_record_carrier_consignment_valid_000136`）。`consignment_sales` 追加 `funding_boundary_source_id`、`funding_account_version`。
- **资金命令账本**：寄售资金写端复用 `settlement_funding_commands`（同 UID、同命令 ID、同请求重放原结果，异请求冲突），`action` 与目标键为：`consignment_cash_reserve`、`consignment_cash_in_flight`、`consignment_cash_unknown`、`consignment_cash_spent`、`consignment_cash_claimed`、`consignment_cash_retained`（载体本金、卖款与退款三条现金腿的状态迁移，目标为原 delivery）；`consignment_return`（精确 Take 消费后的现金回补与解除阻断，目标为退件消费）；`consignment_refund_convert`（卖款 S 与手续费 F 转为买家退款 P，目标为退款义务）；`consignment_entitlement_retain`（Admin `retain_entitlement` 把已回补的现金转入同权利的 retained 用途，目标为退回处置）；`consignment_cod`（`certify_cod` 实收认证，目标为付款义务）；`register_opening_attribution`（opening 份额登记，目标为实收业务键）。
- **COD 实收**：`consignment_cod_receipts` 以 `source_id` 为主键并复合绑定通用收据、Sent MID 与付款义务，经济键 `(uid, world_id, sent_mid, cod_leg)`、付款义务、付款 delivery、远端流水各自唯一，`c6_cod_receipt_split_ck` 守恒 `G = A + U`、`0 ≤ A ≤ G`；`consignment_opening_slices` 不可变，同一 opening 发行分录的份额区间由触发器串行化后判定不相交，`consignment_opening_slice_uses` 令每段至多被一个实收业务键消费一次；延迟触发器 `c6_cod_receipt_balance` 在 COMMIT 前核对重分类合计 `=A`、新发行合计 `=U`、过渡用途贷借合计 `=G` 且付款 source 额度 `=U`。`consignment_funded_sales` 按冻结手续费 F 判 `consignment_fee_facts` 行数（F>0 恰一条 `earned`、F=0 零条），`consignment_principal_facts` 对 `(合同, 载体义务, 原 delivery, 轮)` 只有一个本金结论。
- **现金退件阻断**：`consignment_cash_return_blocks` 随现金 Take 的起写写入（`opened_in_write_start` 绑定 `mail_disposition_write_starts`），`(intake, leg)` 唯一；`settlement_funding_sources` 的 BEFORE INSERT 触发器在同 UID 有 `open` 阻断时拒绝 `reconciliation` 与 `record_opening` 来源（零额建界也拒绝）；阻断只能随同事务写入的 `consignment_funding_returns`（金额、原 delivery、UID 与阻断一致）解除。
- **派发与退件接管**：`consignment_dispatch_rounds` `PK(contract, obligation, round)`，首轮无授权来源、新轮必须引用上一轮已消费的 `return_intake` 与 `return_consumption`；`consignment_dispatch_attempts` 复用 `delivery_send_attempts`，`consignment_dispatch_evidence` 只追加；`consignment_return_intakes` 按 RTS 的 K 唯一并绑定 `acquire_return` 终局、原轮、原 Sent MID 与 fence，`(合同, 义务, 原轮, 腿)` 唯一；系统退件沿用原邮件 MID，`c6_intake_mail_same_ck` 要求 `external_mid = sent_mid`（迁移 `000177`，`breaking`：摘除方向相反的 `c6_intake_mail_distinct_ck`，新约束以 `NOT VALID` 加入、不回头校验存量行；旧程序的接管判定只放行两个 MID 不同的形状，这类写入被库拒绝；不能就地换回旧程序，回退只能恢复升级前备份，旧程序在此库上的行为见[ops/README.md#寄售市场的停用与恢复](../../ops/README.md#寄售市场的停用与恢复)）；第二个不同 MID 主张同一轮同一腿时写入 `consignment_return_conflicts`（`PK(bot_uid, world_id, external_mid)`，引用原 intake 与信封观察）作冲突案，不接管；冲突案行只随提交的事务保留——当前首判策略（`SystemRtsFirstDecision::CURRENT`）下接管只经 Admin 隔离解除，解除遇到这一冲突返回处置冲突并整笔回滚，冲突案行不落库，只有开启首判接管或直接调用接管端口（生产当前没有调用方）时才会写入；`consignment_return_consumptions` 唯一 K、唯一 intake、唯一原轮资产腿，复合引用起写（复用 `mail_disposition_write_starts`）与同事务 `take_proven` 证明；首次消费在同一事务把这次 Take 的投递由 `claimed` 收口为 `succeeded`（按 `id`、起写 fence 与来源条件更新，写 `completed_at`、`external_reference` 取证明摘要的小写十六进制、清空租约，并追加一条 `delivery.succeed` 审计），投递不在该状态与 fence 时整笔消费失败关闭；同命令重放不再写投递或审计，此前已消费而仍停在 `claimed` 的存量投递不回填。`c4_reject_acquire_return_without_intake` 不再恒拒：终局或解除为 `acquire_return` 时须有同事务 intake。
- **派发锁序**：授权（`authorize_dispatch`）、起写（`mark_write_started`）与确领（`prove_handoff`）先在事务外无锁预读合同的卖家与规范实物身份，在 Serializable 快照之前依次取命令、卖家与规范实物会话锁（与购买同键，同一实物上的购买、授权、起写与确领因此串行），事务内重读身份，锁键集合已变即退出、重新规划；登记尝试（`start_attempt`）与追加证据（`record_evidence`）只取命令锁，轮衔接（`lease_dispatch_round`）只取以轮 ID 为键的命令锁。合同行对运行账号只追加、不可加行锁，行锁因此从挂单开始：挂单 → position，之后的后缀照结算全局顺序 `users → obligations → allocations → deliveries → fulfillments`。授权为履约行；起写为 active 凭据 → 受益用户（`FOR SHARE`）→ 义务（仅现金腿）→ 投递 → 履约行，再做收件授权判定；衔接为受益用户 → 投递 → 履约行，再做收件授权判定；确领为合同全部义务（按 UUID）→ funded 投影（仅成交合同）→ 履约行。起写的第一把行锁是邮件运行时 generation；现金腿起写与成交合同的确领在挂单之前另取资金锁前缀（funding worlds → UID 账户），撤回寄还件没有资金事实，确领不取。
- **派发起写与激活**：`mark_write_started` 在命令账本仲裁之后先要求凭据绑定（缺失按 `action_not_allowed` 拒绝，不取任何行锁），再以第一把锁取邮件运行时 generation（换代后的旧绑定同样按 `action_not_allowed` 拒绝、不发起写许可），之后按上条派发锁序加锁；判定为首次起写时，履约行已处于 `manual_reconcile` 的按 `action_not_allowed` 拒绝、不占用资金（重放与“已提交”的回答不变）。履约行衔接寄售轮投递（`lease_dispatch_round`）时，`prepared` 投递的激活命令 ID 为 `legacy_natural_key_uuid("consignment.dispatch-activate.v1", round_id)`：由轮 ID 确定派生，重放得到同一值，命名空间不得改名。
- **派发轮的现金腿**：isekai 载体本金 1、卖款 S 与退款 P 三条现金腿在起写事务里先取资金锁前缀（funding worlds → UID 账户，早于任何业务行锁），同事务经 `consignment_cash_reserve`、`consignment_cash_in_flight` 预留并转在途；Sent 绑定与证据同事务记 `consignment_cash_spent`。余额不足、账户未就绪或任一资金写失败时整笔回滚：不写账本回执、不发起写许可、零外写，也不占死该命令 ID。原件与原件交割腿没有现金，不经这一步。载体被系统退回时，退件接管把载体尝试映射为现金本金腿 `CashPrincipal`（不是装备腿）：Take 起写同事务为该 UID 开 `consignment_cash_return_blocks` 阻断，精确消费经 `consignment_return` 回补原载体用途并记本金结论 `rts_principal`（与付款本金 `payment_principal` 互斥），同事务解除阻断；同一合同的载体新轮可以再次预留。
- **补寄新轮**：Admin 的 `redispatch_original` 排队后，由存储为新轮备好 `prepared` 投递。新轮键是处置引用的已消费原件接管所封闭的那一轮加一，派生轮 ID 必须等于处置记下的 `dispatch_id`；只处理未付 COD 原件腿，上一轮之后已有更新的轮或来源缺失时不列、不备。投递与投递命令 ID 由新轮 ID 派生，同一新轮至多一封，重放返回原投递与原冻结身份。新轮冻结身份在备好事务里确定：权利人为义务受益人（合同冻结买方），Bot UID、世界、Credits、COD 沿用上一轮；D0 = 备好事务的数据库时刻 + 合同冻结的付款期限（与首轮 D0 = 成交时刻 + 同一期限同口径），且不得早于上一轮。原轮正文的 D0 与每合同一次的付款提醒键不变，补寄不再触发第二次提醒。`authorize_dispatch` 建立新轮的同一事务把履约行放回可领取的初始 `pending`（不指向投递，清除上一轮的衔接、证明与领取），由派发领取与衔接改指新轮投递；履约行已不在上一轮时拒绝，不留任何事实。授权命令 ID 由轮键派生，同一轮被确定拒绝后不能以不同请求再次授权，只能人工处理。
- **通用过期回收不处理寄售轮**：通用投递的过期 `sending` 回收排除寄售轮投递（`origin_kind = 'settlement'` 且载荷带 `identity_digest`），不为它推进 fence 或改成人工对账；寄售轮起写后的结果未知由寄售派发路径承担（已起写、无终局证据即未知派发），同样绝不自动重发。
- **派发作废（迁移 `000172`，`compatible`）**：只追加表 `consignment_dispatch_voids`（`PK(attempt_id)`，`(attempt_id, delivery_id, fence)` 复合引用 `consignment_dispatch_attempts`，`(delivery_id, fence)` 与 `command_id` 各自唯一，带 32 字节 `request_digest`；归 `consignment_history`）记录“已起写但系统证明未写信”的事实。`basis` 闭集为 `executor_no_write`（发信执行器证明本次许可没有发出任何写信页请求）、`compose_discarded`（残留草稿已被本系统在一次 POST 中确认丢弃）与预留的 `admin_attested`（现行写端不接受，表内不会出现）；`basis_code` 是小写蛇形固定词。插入守卫 `c9_guard_dispatch_void` 拒绝已有 Sent 绑定的尝试（`c9_void_not_sent`）与不在该 fence `sending` 的投递（`c9_void_current_sending`），行级与语句级触发器拒绝 `UPDATE`/`DELETE`/`TRUNCATE`；运行账号只有 `SELECT`、`INSERT`，授权入口再包装一层（前驱改名为 `apply_auction_runtime_privileges_000165()`），只追加本表与守卫函数的授权。写端是一个 Serializable 事务，锁序同上一条“派发锁序”的起写再加履约行：先插作废行，再把投递从 `sending` 退回 `pending`（清租约并清空 `claimed_at`、`sending_at`，fence 不变；各次起写的时刻留在 `delivery_send_attempts` 与 `consignment_dispatch_attempts`；寄售领取同样不携带旧 `sending_at`）、追加 `delivery.release` 审计（metadata 带 `consignment_void`、`basis_code`、`attempt_id`）、释放履约 claim 并写不短于 120 秒的退避、记订单阶段事件；同一投递累计第 5 次作废时履约转 `manual_reconcile`（`consignment_dispatch_void_limit`），不再自动重试。幂等由本表的 `command_id` 与摘要承担，不进 `consignment_commands`。**只作废原件腿**（轮 Credits 为零）：现金腿（载体本金、卖款、退款）一律拒绝，占用与分录不动，仍只有 Sent 得证一个出口。作废只授予同一轮、同一投递以新 fence 重新起写的资格：起写判据由“该投递有过起写”改为“该投递存在未作废的起写”，其余口径不放开——“未知派发”在同一投递的更高 fence 取得 Sent 绑定之前一直为真，position 留在 `in_transit`，重新上架、撤回、灭失路由与 Admin 处置继续被拒。唯一例外是 Admin 季末退款（`refund_season`）的原件核对：position 已 `season_ended`，原件轮投递停在 `prepared` / `pending` / `claimed`，每条起写都有依据为 `executor_no_write` 或 `compose_discarded` 的同 fence 作废行，没有 Sent 绑定、证据行与退件接管，履约未终结或只因 `consignment_dispatch_void_limit` 转人工，且 `consignment_commands` 里没有指向这些尝试的 `record_evidence` 命令时，视为从未寄出；判据只读，不写任何表，也不改库内 `c7_sale_original_back`。已作废尝试的迟到证据一律 `evidence_conflict`、不绑定不落证，投递尚未重新起写时同事务把履约转 `manual_reconcile`（`consignment_dispatch_sent_after_void`）；履约处于 `manual_reconcile` 时 `mark_write_started` 的首次起写按 `action_not_allowed` 拒绝（零起写事实、零资金占用），被拒的投递停在 `claimed`，由 Admin Release 退回 `pending`，履约不变、不再重发。履约已因作废上限转人工、或同一投递正以更高 fence `sending` 时，迟到证据只在 `consignment_commands` 留一条 `record_evidence` 拒绝行，不改履约。履约带这一标记（`manual_reconcile` / `consignment_dispatch_sent_after_void`）期间，或 `consignment_commands` 里存在指向该投递已作废尝试的 `record_evidence` 命令（不论结果码、不论履约状态）时，Admin 对该投递的重试、对账重试与判失败一律按 `delivery_sent_sighted` 拒绝（预览与提交同源，判据只读，Release 不受影响），这类行目前没有系统内出口。恢复后外部核对对“最新起写已作废、尚未重发”的轮投递仍取该已作废尝试的冻结预期（证据等级不降为 payload 重建）。Admin 订单证据不把已作废的尝试列为 `attempt` 条目。旧程序在新库上不读不写本表，对“投递 `pending` 但已有旧起写事实”的行仍回答“已提交”（零 POST）。
- **拒收与处罚**：`consignment_refusal_cycles` 买家同时至多一个 `open`；`consignment_return_facts` 不可变，`consignment_return_fact_verdicts` 只追加且每个事实至多一次 `qualified`；`consignment_refusals` 的 `return_fact_id` 唯一并核对合格裁决；`consignment_sanctions` 对 `(买家, 周期)` 唯一，`consignment_sanction_members` 的返回事实全局唯一，延迟触发器保证处罚、恰 threshold 个构成项与唯一 `consignment_account_work` 同事务成形；`pending` 处罚即新购阻断，`consignment_sales` 的 BEFORE INSERT 触发器兜底拒绝。
- **季末取得工作关闭**：`consignment_work_closures` 只追加，且该工作确无起写事实。关闭事务把该工作仍待发的投递置为 `failed/season_ended`（围栏加一），并在新的当前 fence 上追加统一处置 `season_closed`（迁移 `000137`，种类说明见下文 `delivery_dispositions` 行），这条从未外写的取消因此不计入告警的未处置失败。“仍待发”含 `prepared`、`claimed`，以及从未起写、从未进入发送围栏就转了 `manual_reconcile` 的投递（后者原有的 `failure_code` 与 `completed_at` 被本次关闭覆盖）；已起写的取得工作不关闭。`season_close` 命令的目标除 `world`、`listing`、`position` 外另有 `residual`（季末残留收口），回执 `target` 为 `{"kind":"residual","world":…,"digest":<64 位十六进制>}`，`digest` 是提交时残留集合的摘要、只作幂等键，其余回执字段与既有目标相同，不新增操作码。

#### 寄售损失、受限权利与通知（迁移 000137）

迁移 `000137`（breaking）新增 24 张表（独立表段 19 张、共享替换段 5 张），均归 `consignment_history`（保留策略已登记）。除 `consignment_right_notice_outbox` 与 `consignment_order_rechecks` 的列级 `UPDATE` 外全部只追加：运行账号只有 `SELECT`、`INSERT`，触发器拒绝 `UPDATE`、`DELETE`、`TRUNCATE`，无 `REFERENCES`、`TRIGGER`。授权入口再包装 `apply_auction_runtime_privileges_000136()`，每次执行都收回两个入口的 PUBLIC/非 owner `EXECUTE`。下表是独立表段的 19 张表；共享替换段（既有守卫、命令账本闭集的整函数 / 整约束替换，及另 5 张表）见[共享替换段](#寄售共享替换段迁移-000137)。

| 表 | 内容 | 运行账号 |
| --- | --- | --- |
| `consignment_loss_proofs` | 损失证据：position、世界、季（main 为空，isekai 取自 position 绑定的季窗，可空）、规范 EID、最后已知引用、移动与排除摘要、来源种类与观察引用；`(position_id, source_kind, observation_ref)` 唯一 | `SELECT`、`INSERT` |
| `consignment_loss_facts` | 损失事实：一个 position 至多一条（`c7_loss_fact_position_uq`），一份证据至多一条，绑定处置代 | `SELECT`、`INSERT` |
| `consignment_loss_cases` | 人工损失案件，绑定事实与卖家；没有任何金额、付款或发行列 | `SELECT`、`INSERT` |
| `consignment_loss_case_outcomes` | 案件结果链（`opened`、`reviewing`、`closed`），`(case_id, case_version)` 唯一，每个命令至多一条 | `SELECT`、`INSERT` |
| `consignment_loss_receipts` | 卖家可见的案件回执，每个结果至多一条 | `SELECT`、`INSERT` |
| `consignment_loss_reconciles` | 灭失“无法查清”的核对记录，按 position 持久：确认命令因当前代权责或相反外写读不清而被拒（`evidence_conflict`）时同事务追加一条，`command_id` 主键并外键到命令账本（可延迟），`position_id`、`recorded_at`；不迁移任何状态；延迟触发器 `c7_reconcile_command_binding` 核对命令确为该 position 上被拒为 `evidence_conflict` 的 `confirm_position_loss`；`position_id` 上有索引 | `SELECT`、`INSERT` |
| `consignment_rights` | 受限权利：定位符只存摘要（`locator_digest` 全局唯一）、受益用户与冻结身份、世界、种类（`continue_order`、`claim_equipment`、`claim_payment`、`withdraw_held`、`loss_case`）、合同与 position 至少其一；`(beneficiary_user_id, kind, contract_id, position_id)` 在 `NULLS NOT DISTINCT` 下唯一 | `SELECT`、`INSERT` |
| `consignment_right_states` | 权利状态版本链：`active`、`fulfilled`、`expired`、`revoked` 与动作范围（可为空，元素限四个领取或续办动作） | `SELECT`、`INSERT` |
| `consignment_right_challenges` | 挑战：真实目标绑定权利版本与三个摘要，虚拟目标（`is_virtual`）这些列全空，二者同形可查；`expires_at = created_at + 10 分钟` | `SELECT`、`INSERT` |
| `consignment_right_challenge_attempts` | 挑战尝试：`attempt` 为 1–5，`failed` 至多五次，`consumed` 由部分唯一索引限制至多一次 | `SELECT`、`INSERT` |
| `consignment_right_sessions` | 会话：一次挑战至多换一个会话，动作范围与浏览器绑定摘要冻结，截止不晚于签发后 10 分钟 | `SELECT`、`INSERT` |
| `consignment_right_session_tokens` | 会话令牌轮换：`generation` 为 1–1000，`token_digest` 全局唯一；轮换不延寿 | `SELECT`、`INSERT` |
| `consignment_right_notice_outbox` | 权利通知专用 outbox（不进 `deliveries`）：`locator_guide` 与 `challenge` 带密文三元组 `sealed_payload`、`nonce`（12 字节）、`encryption_key_id`，其余种类三列全空；租约列 `claim_token`、`claim_fence`、`lease_expires_at`。守卫 `c7_guard_notice_outbox` 只放行两类更新：只动租约列（围栏单调且每次至多加一，已有结果的工作不得再领），或凭据域 `keys reencrypt` 的整体换钥（密文三列换新、钥标识与 nonce 都变、载荷长度不变、其余列含租约逐字不变，已有结果的行也可换钥）；带密文的行计入凭据域旧钥引用统计。Worker 只领取并投递 `locator_guide` 与 `challenge`；`loss_receipt` 与 `right_notice` 是保留值，没有投递方：灭失确认不再写入 `loss_receipt` 行，此前写入的历史行没有结果行、永不发送也不补发，`right_notice` 从未有写入方 | `SELECT`、`INSERT`，租约三列与密文三列另有列级 `UPDATE` |
| `consignment_right_request_hits` | 找回预算命中：每个受理的浏览器 / IP 请求一行（`command_id` 主键，外键可延迟），只存浏览器绑定与客户端 IP 的摘要和时刻；两个 `(摘要, occurred_at)` 索引供窗口计数 | `SELECT`、`INSERT` |
| `consignment_right_notice_results` | 通知结果（`sent`、`unknown`、`suppressed`），每个工作至多一条 | `SELECT`、`INSERT` |
| `consignment_payment_reminders` | 付款提醒决定，每个 Sale 合同一次（`queued` 必带投递，`void_paid`、`void_cancelled`、`void_round` 不带）；`queued` 的投递在进入 sending 前被派前复验作废时，由领取前扫描在同一事务内退役为 `failed`（`failure_code='consignment_notice_invalidated'`、`reason_code='payment_reminder_voided'`）并追加 `preflight_retired` 处置，决定行本身不改写 | `SELECT`、`INSERT` |
| `consignment_return_dispositions` | 退回处置的决定，每个精确 Take 消费一条（`consumption_id` 唯一）；逐列保存买方权利、退款、本金、挂单效果、再售资格与决策时冻结的 `auto_relist_enabled` / `config_digest`；`relist` 不为 `forbidden` 时挂单效果不得为 `unchanged`。效果（取消购买与挂单下架）与处置行、成功回执同事务写入，下游读取处置而不重算 | `SELECT`、`INSERT` |
| `consignment_relist_decisions` | 未付收回后的重列决定，每个退件消费一次；冻结自动重列开关，`auto` 只在开关为开时合法，`relisted` 必带新处置代 | `SELECT`、`INSERT` |
| `consignment_sale_closures` | Sale 封闭事实，每个 Sale 合同至多一条（`contract_id` 主键）：`cancelled_unpaid`（买家从未付款、从未确领，购买被取消；由处置执行方在取消购买的同事务写入，要求没有 funded 投影）与 `refund_closed`（已付款且资金写端已把卖款与手续费转为买家退款；由 Admin 退款类处置在同事务 `convert_refund_in_tx` 转换成功后写入，退回处置的 `refund_p` 效果共用同一写法但在“原款在账”读口就绪前留案，要求 funded 投影为 `refund_converted`）；撤回与重列据此核对“旧买方交割已封闭”，购买据此放行重列后的新代；回库事件 `uncommitted` 的 `proof_id` 指向它。自迁移 `000137` 起 `consignment_funded_sales` 的 BEFORE INSERT 触发器 `c7_funded_after_unpaid_closure` 拒绝为已有 `cancelled_unpaid` 的 Sale 写 funded 投影（与 `c7_sale_closure_paid` 反向的纵深防御）；应用层 `certify_cod` 在资金账户锁之后先查到该封闭即确定拒绝，不写收据、funded 与分录，钱若已实收则留作该 UID 的未归属实收，由既有现金对账转人工 | `SELECT`、`INSERT` |

- **outbox 的可变面**：触发器 `c7_notice_outbox_guard`（函数 `c7_guard_notice_outbox`）只放行上表的两类更新：领取只改租约列，围栏单调、每次至多加一，该工作已有结果（含 `unknown`）时拒绝再次领取（约束名 `c7_notice_finished`），结果未知因此永不自动重发；凭据域 `keys reencrypt` 只整体换钥密文三列，明文、AAD 与其余列不变（操作见[ops/keys/README.md](../../ops/keys/README.md)）。身份列不可改，`DELETE` 与 `TRUNCATE` 被拒。
- **命令外键**：各表对 `consignment_commands` 的外键为 `DEFERRABLE INITIALLY DEFERRED`，命令事实与业务事实同事务提交时统一校验。
- **约束命名**：000137 全部约束显式命名为 `c7_<表缩写>_<含义>`，后缀 `_pk`、`_fk`、`_ck`、`_uq`；触发器为 `c7_<表名>_append_only`、`c7_<表名>_no_truncate` 与 `c7_notice_outbox_*`。
- **回填**：迁移时为既有合同登记权利：Sale 买家 `continue_order`、Sale 卖家 `claim_payment`、Withdrawal 卖家 `claim_equipment`；状态版本 1 为 `active` 且动作范围为空（失败关闭）；`locator_digest` 取不可逆占位值，持有人经本人页或冻结邮箱重新申请。
- **权利登记点**：权利与产生它的事实同事务登记。合同权利在合同写入的事务里登记（购买的 Sale：买方 `continue_order`、卖方 `claim_payment`；撤回代的 Withdrawal：卖方 `claim_equipment`），`right_id` 用与 `c7_right_id` 相同的派生；同 ID 已有行（重放或回填）时受益人、冻结身份、种类与合同必须逐项一致，否则失败关闭。整封接受建立 position 时登记卖家 `withdraw_held`，损失开案时登记卖家 `loss_case`（只读，动作恒空）；这两种以 position 为目标、ID 随机，`c7_right_identity_uq` 保证同卖家同 position 同种类只有一行。登记点的 `locator_digest` 同样取不可逆占位值（与回填的域前缀不同）。
- **状态刷新**：状态只追加新版本，离开 `active`（`fulfilled`、`expired`、`revoked`）后不再改动，状态与动作子集都不变时不追加。动作子集由领域 `allowed_actions` 对锁内事实求出：合同权利看对应义务（买方 `winner_equipment_cod`、`winner_payment_carrier_cod`、`winner_equipment_handoff`、`buyer_refund`；卖方 `seller_payout`；撤回 `withdrawn_return`），有业务态 `ready` 且履约未终结的义务时开放动作，非休眠义务全部终结且至少一条已满足时转 `fulfilled`；`withdraw_held` 在 position `in_custody` 时开放、`handed_over` 时 `fulfilled`、`season_ended` 或 `lost` 时 `expired`。订单阶段变化只经存储的唯一入口同事务写入：先占住并按同一份投影重写该合同的[订单持久行](#寄售订单持久行迁移-000156)，再追加一条[订单阶段事件](realtime.md#寄售订单阶段事件)，最后按 `right_id` 升序取齐该合同的权利 advisory 锁并逐个刷新（锁序：业务行 → 订单持久行 → 流计数行 → 权利锁）；购买、撤回合同建立、派发的授权 / 衔接 / 起写 / 证据 / 作废、领取时来源不一致转人工与已作废尝试的迟到证据转人工、恢复核对把寄售轮投递隔离或阻塞为人工对账（整批投递处理完、提交前按合同升序逐个调用）、Admin 投递重排（对账重试 / 失败重试）重置寄售履约行、退件接管与消费、退回处置效果、Admin 订单处置与资金写端都走这个入口。`PgRightsStore::refresh_contract_rights` 与续办共用同一把权利锁，供 `auction-cli consignment refresh-rights` 对存量合同补刷；回填的版本 1 动作为空，首次刷新时才追加版本。以 position 为目标的 `withdraw_held` 没有订单阶段写口（改写 `consignment_custody_positions.state` 的各写口都不取权利锁）：续办在权利锁内先看 position 当前状态，已到终态（`handed_over`、`season_ended`、`lost`）时追加 `fulfilled` / `expired` 版本，再沿用既有拒绝码（`stale_version` / `right_expired`，已 `fulfilled` 为 `200 already_completed`）；`committed`、`in_transit`、`reconcile` 还会回到 `in_custody`，这些状态不追加版本，续办按 `403 action_not_allowed` 拒绝，回库后原版本照常可用；`GET /current` 是只读事务，只实时核对 position，不在 `in_custody` 时把动作置空，不追加版本；`PgRightsStore::refresh_position_rights` 供 `auction-cli consignment refresh-rights` 补刷存量。
- **outbox 密文布局**：`locator_guide` 与 `challenge` 行的 `sealed_payload` 是“AES-256-GCM 密文 ‖ 64 字节小写十六进制明文指纹”（指纹供解封时认证），`nonce` 与 `encryption_key_id` 各占一列；以凭据域当前数据钥封装，按 `encryption_key_id` 解封。行里没有明文码、挑战 MAC 或定位符，`locator_guide` 的密文也是可核验的挑战码而不是定位符。两种通知按冻结身份（世界 + 身份文本）共用 10 分钟一封的额度。通知结果行与 `deliver_right_notice` 账本回执（worker，UUIDv5，业务键为工作 ID 与通知种类）及审计同事务追加。
- **权利命令审计**：`locate_right`、`challenge_right`、`verify_right`、`claim_right` 与命令账本同事务追加 `audit_records`，审计写入失败时整笔回滚。action 为 `consignment.right.locate|challenge|verify|claim`；actor 归入既有分类 `public_user`、source 为 `public`，`actor_id` 为 `right_holder:<right_id>`（续办）或固定的 `browser`（浏览器绑定摘要不进审计）；能确定权利时 `entity_type` 为 `consignment_right`、`entity_id` 为 `right_id`，否则为 `consignment_command` 与命令 ID；`result` 为 `success` 或 `rejected`；metadata 只含 `command_id`、`result_code` 与可确定时的 `right_id`，不含挑战码、定位码或收件信息。

##### 寄售共享替换段（迁移 000137）

共享替换段接在独立表段之后、授权重放之前；整函数与整约束以 `000136` 的最终文本为底，与底本的差异只有下列新增分支，旧行逐字节不变（升级测试逐表比对处分代、代管事件、挂单事件、交接边与命令行）。

| 对象 | 新增内容 |
| --- | --- |
| 命令账本 actor | `browser`（`actor_ref` 为 64 位小写十六进制的浏览器绑定摘要）与 `right_holder`（`actor_ref` 为 `right_id` 文本），命令 ID 都是 UUIDv4（`consignment_command_uuid_version`） |
| 命令账本操作 | player `relist`；admin `confirm_position_loss`、`record_loss_case_outcome`、`record_position_loss_proof`（在 `000137` 中从 worker 移到 admin，见下文“损失证据录入”）、`recheck`、`resolve`；worker `fulfill_withdraw_intent`、`resolve_return`、`auto_relist`、`remind`、`apply_sanction`、`deliver_right_notice`；system `reset_cycle`；browser `locate_right`、`challenge_right`、`verify_right`；right_holder `claim_right` |
| 命令账本目标 | `position`（损失三操作，`target_id` 为 position）、`right`（`claim_right`）、`browser`（`target_id` 为空，`request_target` 为 64 位十六进制）、`contract`（`remind`、`recheck`、`resolve`）、`sanction`（`apply_sanction`）、`notice_work`（`deliver_right_notice`，`target_id` 为通知工作）；`resolve_return` 的目标是 `return_intake`，`reset_cycle` 的目标是 `000136` 的 `buyer_cycle`（`target_id` 为买家）；`relist`、`auto_relist` 与 `fulfill_withdraw_intent` 的目标仍是挂单 |
| 结果码 | 403 `challenge_invalid`、409 `right_expired`（`equipment_committed`、`custody_unproven`、`operations_hold`、`listing_limit_reached` 已在 `000136` 收录） |
| 回执形状 | `c4_valid_v2_receipt`：`relist` `200 relisted`（带新代序号）；`withdraw` 与 `fulfill_withdraw_intent` 的 `202 withdrawal_accepted`（带 `contract_id`、`equipment_id`，不带意愿）；`confirm_position_loss` `200 position_loss_recorded`（不得带合同、义务、退款、金额或新代字段）；`record_loss_case_outcome` `200 case_outcome_recorded`；`record_position_loss_proof` `200 loss_proof_recorded`；`locate_right` 与 `challenge_right` `202 request_received`；`verify_right` `200 right_verified`；`claim_right` `202 claim_accepted` 或 `200 already_fulfilling / already_completed`；worker 的 `resolve_return` `200 disposition_recorded`（转下架时另带 `listing_changes`）、`auto_relist` `200 relisted / held`、`remind` `200 reminder_queued / reminder_voided`；admin 的 `recheck` `202 recheck_queued`（带 `work_id`）与 `resolve` `200 resolution_recorded`（五个非补寄动作，带 `resolution_id`）或 `202 redispatch_queued`（`redispatch_original`，带 `dispatch_id`），两者都带 `contract_id`、`contract_version`；`apply_sanction` `200 sanction_applied`（带 `sanction_id` 与 `effect_state` 三态，`account_command_id` 当且仅当 `applied` 时出现）；`reset_cycle` `200 cycle_opened`（带 `buyer_user_id`、`opened_cycle_id`，`closed_cycle_id`、`closed_sanction_id` 可为 null，有关闭的处罚必有关闭的周期）；在 `000137` 中 `decide_envelope` 的接管分支 `200 return_acquired`（与直接接管的 `acquire_return` 同形：带 `decision_id`、`return_intake_id`、`original_round`、`take_work_id`、`take_delivery_id`，`listing_changes` 为空、`quarantine` 为 null 或缺省）；`deliver_right_notice` `200 notice_sent / notice_unknown / notice_suppressed`（只带 `work_id` 与 `notice_kind`：`locator_guide`、`challenge`、`loss_receipt`、`right_notice`，后两种是闭集里的保留值，没有投递方、不再产生这类回执；不得带 `challenge`、`locator`、`token`、`sealed_payload`、`body` 键）。新分支缺字段一律失败关闭 |
| 挂单迁移 | `held_off_market → available`（重列：价格、快照、期限不变且清空原因；`available` 件的重列是同态增版，见下行）；`available / held_off_market → closed(loss_confirmed)`（同事务损失事实已把 position 推到 `lost`）；`withdrawal_pending → closed(withdrawn_delivered)`（同事务 `consignment_withdrawn` 交接边）；移除对后两个原因的恒拒；`sale_pending → held_off_market`（未付收回，原因固定 `unpaid_recovered`；同事务必须有本挂单 Sale 的处置行〔`close_at_limit` / `terminate_unpaid`、挂单效果 `held_unpaid_recovered`〕与 `cancelled_unpaid` 封闭事实） |
| 挂单事件 | `relisted`（绑定 `relist` 命令与同事务 g+1 重列代；起态为 `held_off_market`；迁移 `000181`（`breaking`）起另允许卖家本人的手动重列自 `available` 到 `available`，仅用于登记的服务代次或拉黑历史已过时的在售代管件）、`withdrawal_accepted`（绑定 `withdraw` 或 `fulfill_withdraw_intent` 命令与同事务 Withdrawal 合同）、`loss_confirmed`（绑定 `confirm_position_loss` 命令与同事务损失事实）、`withdrawn_delivered`（绑定 `prove_handoff` worker 命令）、`hold_set` 自 `sale_pending`（worker、原因固定 `unpaid_recovered`，绑定 worker 的 `resolve_return` 命令，其回执带本挂单的 `listing_changes`）；`relisted`、`withdrawal_accepted` 的成功回执同样须与同版本事件同事务 |
| 处分代 | `first_sale` 仅限首代；g+1 的 `purpose` 只能是 `relist` 或 `withdrawal_only`（`c7_generation_purpose_ck`）；延迟触发器 `c7_generation_successor` 要求同事务的成功命令（重列代对 `relist`，撤回代对 `withdraw` 或 `fulfill_withdraw_intent`），撤回代还须同事务建立挂在该代上、带前驱代引用的 Withdrawal 合同，且同事务把 position 的当前指针推进到本代（`c7_generation_successor_pointer`）；跳代由 `c4_generation_number_ck`、重复后继由主键与 `c4_generation_successor_uq` 拒绝 |
| `consignment_withdrawals` | 追加 `predecessor_generation`、`closure_proof_ref`（同空同非空；非空时合同所在代必须是以该代为前驱的 `withdrawal_only` 代，`c7_withdrawal_chain`） |
| position 状态机 | `in_custody / committed / in_transit / reconcile → lost`（指针不变，同事务须有绑定当前代的损失事实，`c7_position_loss_fact`）；`committed / in_transit → season_ended`（与既有季末终态同一前置）；指针换代：`in_custody / committed` 状态不变时 `current_generation` 只能前进到 g+1，且同事务写入 `(position, g+1)` 代行（`predecessor=g`，`purpose` 为 `relist` / `withdrawal_only`）与其成功命令，跳代、回退、无后继一律拒绝（`c7_position_generation_pointer`）；`committed → in_custody`（未付收回或退款封闭后回库：当前处分代 Sale 已有封闭事实、原件未离库或已由精确退件接管收回〔`c7_sale_original_back`〕，且同事务先写引用该封闭事实的 `uncommitted` 事件，处分代不变）；撤回件派发：`in_custody → in_transit` 要求当前代合同为 Withdrawal 且同事务写入其原件腿派发尝试（`c7_position_withdrawal_transit_fact`），`in_transit → in_custody` 要求当前代合同为 Withdrawal 且同事务写入其原件腿退件消费（`c7_position_withdrawal_return_fact`），回库事件以该次精确 Take 证明为 `proof_id`；既有 `committed ↔ in_transit` 两边限定当前代合同为 Sale。撤回写端与 Withdrawal 同事务写入撤回件首轮（键 `(contract, withdrawn_return, 1)`，模板 `consignment_equipment_withdrawal`，收件人即合同冻结卖家，零 Credits、零 COD，标的为规范装备） |
| 代管事件 | 放开 `lost`（来源态限于上述四态）；`proof_id` 对 `lost` 是同 position 的损失证据，其余事件仍是邮件证明——原外键 `c4_custody_event_proof_fk` 改为延迟触发器 `c7_custody_event_proof`；触发器同时覆盖 `UPDATE OF proof_id / event_kind / position_id`，被引用一侧（邮件证明、损失证据）由 `c7_custody_mail_proof_ref`、`c7_custody_loss_proof_ref` 在被引用时拒绝删除与改键（`c7_custody_event_proof_ref`，原 `ON DELETE RESTRICT` 的效果） |
| 占用释放 | `c4_guard_claim_fact` 新增 `lost` 分支：`last_fact_id` 是同事务写入的损失事实，事件的 `proof_id` 是该事实引用的损失证据；`handed_over` 仍认同事务确领证明，其余终止事件仍认同事务邮件证明 |
| 交接边 | 放开 `consignment_withdrawn`（与 `consignment_delivered` 同样必须来自 position） |
| 损失命令原子性 | 延迟触发器 `c7_command_loss_fact`：成功的 `confirm_position_loss` 回执须同事务有损失事实与案件，`record_position_loss_proof` 须同事务有证据行，`record_loss_case_outcome` 须同事务有结果行 |
| 通知投递载荷 | `c4_delivery_consignment_notice_payload_ck` 放宽：`consignment_season_notice`（仅 isekai）与 `consignment_payment_reminder`（main 与 isekai），其余形状不变 |

共享替换段另有 5 张表：其中 4 张只追加表（运行账号只有 `SELECT`、`INSERT`），`consignment_order_rechecks` 另有租约三列与两个快照列的列级 `UPDATE`：

| 表 | 内容 | 运行账号 |
| --- | --- | --- |
| `consignment_sanction_effects` | 处罚的账号效果：`sanction_id` 主键并复合引用处罚；`state` 为 `applied`（必带 `user_admin_commands` 中该买家的拉黑命令，且该命令唯一）、`cycle_closed`（无命令）或 `already_blacklisted`（账号已因其他途径被禁：不引用拉黑命令、不追加黑名单历史，处罚投影记 `applied`，触发器核对账号当前确为 `blacklisted`）；延迟触发器核对其与处罚状态一致 | `SELECT`、`INSERT` |
| `consignment_sanction_work_results` | 账号工作的终态结果：`work_id` 主键引用 `consignment_account_work`，`sanction_id` 引用效果；`applied` 与 `already_blacklisted` 对应工作 `completed`、`cycle_closed` 对应 `cancelled`，延迟触发器核对 | `SELECT`、`INSERT` |
| `consignment_order_rechecks` | Admin 订单复核工作：`work_id` 主键，`contract_id` 引用合同，`contract_version`、`requested_by`、`command_id`（唯一，引用账本 `recheck` 命令）与请求时刻；`(contract_id,requested_at,work_id)` 有索引。新增租约列 `claim_token`、`claim_fence`、`lease_expires_at` 与领取时冻结的待核对项快照 `pending_dispatch_attempts`（已起写、无 Sent 绑定的派发尝试 ID）、`pending_take_works`（已起写、无结论性证明的 Take 工作 ID）：守卫 `c7_guard_order_recheck` 只放行新领取（身份列不变、换新 token、fence 恰好加一、旧租约已过期、尚无结果），删除与 TRUNCATE 被拒 | `SELECT`、`INSERT`，租约三列与两个快照列另有列级 `UPDATE` |
| `consignment_order_resolutions` | Admin 订单处置记录：`resolution_id` 主键，`action` 为六个动作的闭集，`evidence_id` 的含义见[docs/contracts/routes.md](routes.md)的订单 resolve 行，`dispatch_id` 仅补寄且唯一，`command_id` 唯一引用账本 `resolve` 命令；退款类每合同至多一条、`cancel_unpaid` 每合同至多一条、`retain_entitlement` 每个退回处置至多一条（部分唯一索引）；AFTER INSERT 守卫核对数据库前置：退款类要求 `refund_converted`，`cancel_unpaid` 要求同一处置的 `cancelled_unpaid` 封闭事实，`retain_entitlement` 要求现金腿处置已有资金回补，补寄要求上一轮退件已消费封闭且尚无更新的轮；只追加 | `SELECT`、`INSERT` |
| `consignment_order_recheck_results` | 订单复核结果：`work_id` 主键引用复核工作，`result` 为 `bound`、`still_unknown`、`nothing_to_check`，`claim_fence` 与 `completed_at`；每个工作至多一条、只追加。BEFORE INSERT 守卫 `c7_guard_order_recheck_result` 要求由当前有效租约写入，`nothing_to_check` 当且仅当快照为空，`bound` 要求快照里每一项都已有终局证据；结果由存储推导，复核不写证据、不产生起写或外写许可 | `SELECT`、`INSERT` |

- **处罚账本**：`open_sanction`（worker，`000136`，目标 `buyer_cycle` 为被处罚的周期，回执 `200 sanction_pending` 带 `cycle_id`、`sanction_id`）在退件接管的同一事务随拒收事实写入。`apply_sanction`（worker，UUIDv5，业务键为处罚 ID、摘要含买家）由处罚执行器在买家用户锁下与效果、工作结果同事务追加，同一处罚至多一次账号效果；处罚所属周期已被解禁关闭时效果为 `cycle_closed`。`reset_cycle`（system，业务键为解禁命令 ID）只在已有寄售拒收周期的买家解禁时、在解禁事务内持买家锁写入：关闭旧周期、开启新周期，旧周期待执行的处罚收口为 `cycle_closed`；没有周期的用户解禁不取寄售锁、不写任何寄售行。
- **损失证据录入**：`record_position_loss_proof` 自迁移 `000137` 起只由 Admin 发出（UUIDv4）。请求不含任何摘要；`movement_digest`、`exclusion_digest` 与证据摘要由存储在锁内从代管事件、交接证明、未知派发与派发轮推导，不信任请求输入。

##### 权利 ID 派生（`c7_right_id`）

`right_id = UUIDv5(NAMESPACE_URL, "auction.consignment.right.v1" ‖ 0x00 ‖ contract_id 的 16 个原字节 ‖ role)`，其中 `NAMESPACE_URL` 为 `6ba7b811-9dad-11d1-80b4-00c04fd430c8`，`role` 的 UTF-8 文本只能是 `buyer` 或 `seller`（其他值抛 `22023`）。SQL 函数 `public.c7_right_id(contract_id uuid, role text)` 由库内 `c7_sha1` 按 FIPS 180-4 实现（库内无 pgcrypto）；Rust 侧派生放在领域 `consignment::rights`，登记新权利必须使用同一派生，并以 PG 测试与 SQL 函数对照。字节格式冻结，改变须以新的域前缀版本表达。

#### 匿名非寄售登记（迁移 000138）

- `consignment_listings.seller_user_id` 改为可空，新增 `seller_game_name`：两者恰有一个非空（`consignment_listing_seller`）。只有自填名的挂单是未登录登记人的匿名挂单，必须是非寄售，名称为不超过 128 字节、不含装备链接、key 与行分隔符的原样文本；登记后不可修改（`consignment_guard_listing_seller_name`）。
- 命令账本 v1 新增 `actor_kind = 'anonymous'`：只允许 `register`，`actor_ref` 是原样自填名，命令 ID 为 UUIDv4。匿名登记的 `registered` 事件要求挂单无账户且 `actor_ref` 与 `seller_game_name` 逐字节相等；改价仍要求账户 ID，匿名挂单因此无法改价。v2 撤回关闭匿名挂单时，命令的账户必须与自填名 lower 等值。
- 匿名审计行沿用 `actor_type = 'public_user'`，`actor_id` 为 `anonymous:<自填名>`，来源 `public`。
- 新增索引：`consignment_listings_anonymous_active_idx`（同自填名 lower、同世界、同装备的未终结匿名挂单唯一）、`consignment_listings_anonymous_seller_idx`（按自填名计数与列出）、`consignment_listings_anonymous_resolving_idx`（全站匿名 resolving 计数）。业务规则见[docs/business-rules.md](../business-rules.md)。

#### 寄售订单持久行（迁移 000156）

迁移 `000156`（breaking）新增 `consignment_order_heads`，归 `ephemeral_current_projections`：每份寄售合同至多一行，`contract_id` 主键并引用合同，`order_state` 为订单态 8 值闭集（`awaiting_payment`、`awaiting_handoff`、`awaiting_payout`、`refunding`、`withdrawing`、`completed`、`cancelled`、`reconcile`），`projection_version` 不小于 1，`(order_state, projection_version)` 有索引。运行账号只有 `SELECT`、`INSERT` 与这两列的列级 `UPDATE`；触发器拒绝 `DELETE`、`TRUNCATE` 与改 `contract_id`（`consignment_order_heads_contract_immutable`）。授权入口再包装 `apply_auction_runtime_privileges_000155()`。

- **写入**：只有订单阶段唯一入口（见上文“状态刷新”）与 `auction-cli consignment refresh-order-heads`。两者都先以 `INSERT … ON CONFLICT DO UPDATE` 无条件占住该合同的行，再在同一事务里用读侧同一份投影重写订单态与程序当前的投影口径版本：READ COMMITTED 下同一合同的并发写者在这一行上排队，后到者读得到先到者已提交的事实；REPEATABLE READ / SERIALIZABLE 下得到序列化失败，交调用方重试。补齐命令不追加事件、不刷新权利，订单的 `version` 与 `updated_at` 不变。迁移不回填。
- **读取**：带订单态筛选的订单列表在同一快照内先看范围内是否每份合同都有当前口径的行：是则按 `order_state` 与当前口径版本在 SQL 里计数、排序与分页，页内订单仍即时投影，与请求的订单态不一致时整页失败关闭；否则回退为逐份投影过滤。行只是候选入口，不决定金额、资格、幂等、锁或审计；行缺失或口径过期只让读侧回退，不影响正确性。
- **投影口径**：改变“同一组已存事实投影出的订单态”的改动（义务腿事实与判定、受认可的证明验证器清单、领域投影规则）必须递增程序里的投影口径版本，旧行随即不被信任，升级后执行 `refresh-order-heads` 重算，见[ops/README.md#升级](../../ops/README.md#升级)。用 SQL 直接改写投影输入事实（义务腿事实、证明版本等的回填或更正）的数据迁移不经过入口，迁移之后必须执行 `refresh-order-heads` 或递增投影口径版本。

### 装备标记

| 表 | 内容 |
| --- | --- |
| `lot_watches` | 用户对 lot 的标记；`channel` 列只是兼容占位，实际提醒渠道由 `users.lot_watch_channel` 决定 |
| `lot_watch_leadership`、`lot_watch_notifications` | 连续领先周期与“被超价”提醒记录。账号的提醒渠道偏好（`users.lot_watch_channel`）是闭集 none/mm/pm/both；每条提醒来源与待定事实只属于一个渠道，唯一性为“每 lot × 用户 × 领先周期 × 渠道一条”（迁移 `000105`），启用两个渠道时同一事件各写一条，同一渠道不重发 |
| `lot_watch_pending_notifications` | 慢速代理等待反击期间的待定被超提醒事实（迁移 `000080`，`000105` 起按 `(lot_id, user_id, leadership_cycle, channel)` 唯一）；状态只从 `pending` 单向进入 `enqueued` / `retired`，代理耗尽时入队，反超、截止或取消标记时退役 |
| `lot_watch_pm_deliveries` | 论坛私信提醒队列（租约、fencing、人工对账） |
| `lot_watch_events` | 已提交竞价/新建代理的提交后处理 outbox：事件身份、`pending`/`processing`/`done` 进度、租约与同 lot `state_version` 顺序屏障；不是业务状态来源 |

出价被超提醒的发送资格只到对应 lot 的有效截止（含软截止延长，`lots.effective_end_at`）为止：截止后尚未开始发送的 MoogleMail 投递在领取预检中退役为 `failed`，`failure_code`/`reason_code` 为 `lot_watch_invalidated` 并带 `outcome_unknown=false`、`preflight_blocked=true`；论坛私信队列对应行退役为 `suppressed`、`failure_code='source_invalid'`。两者都不写 `sending_at`，也不删除来源记录；已经 `sending_at` 非空的行不参与退役，其外部结果仍只由原 sender 对账。提醒保持不合并、不限额。

### 身份与安全

| 表 | 内容 |
| --- | --- |
| `users` | 用户：名称、状态（active/blacklisted）、登录 key 摘要、游戏身份、论坛账号、登录时长偏好 |
| `user_login_key_envelopes` | 加密保存的登录 key（`user_login_data_key` 信封，用于邮件重发） |
| `user_blacklist`、`user_blacklist_history` | 黑名单当前状态与只追加历史。恢复流程重申已拉黑用户时历史照常追加；只有本次记录的时间不早于现有记录，当前状态的公开理由与操作者才被覆盖 |
| `user_renames`、`user_game_identity_history`、`forum_identity_history`、`forum_bidder_identities` | 改名、游戏身份与论坛身份的历史 |
| `user_admin_commands`、`user_mail_commands` | Admin 用户命令与邮件注册/换绑/轮换命令账本；`inbound_mail.mail_kind` 含 `rekey` |
| `credential_keys`、`credential_admin_commands` | 加密保存的邮件/论坛 Cookie（`credential_data_key` 信封）及其命令账本；每种 kind 同时最多一个 active |

### 结算、资金、恢复与投递

| 表 | 内容 |
| --- | --- |
| `auction_settlements`、`lot_settlements` | 场次与 lot 的结算结果（成交价、买方实付、卖方所得、税费、补偿）；迁移 `000126` 的补偿池上限比较使用 NUMERIC 中间值，避免 bigint 加法溢出 |
| `compensation_pool`、`compensation_ledger` | 两个世界共用的补偿池（单行，main Credits）与只追加流水 |
| `settlement_pools` | 迁移 000071 合并前各世界补偿池的期末余额与版本（触发器冻结，只作证据） |
| `compensation_pool_reversals` | 成交撤销后的补偿池冲正（每个恢复记录最多一条，与 `resolution` 落定同事务写入）；迁移 `000131` 以复合外键约束 reversal 的 `world_id`、`auction_id`、`lot_id` 与 recovery 及 auction 一致，升级时既有不一致记录会停止迁移并留待人工核对 |
| `settlement_obligations` | 结算义务（种类闭集、世界、收款人、金额、前置义务、业务状态） |
| `settlement_obligation_fulfillments` | 义务履约执行与证据；`dispatch_no`（迁移 `000115`）是当前派发编号，首寄为 1，结算退件领回后经 Admin 授权的补寄，或资金占用释放（`settlement_unsent_releases`）授权的补寄，逐次加 1；编号决定投递/prepare/activate 身份与补寄正文的派发引用 |
| `settlement_internal_commands` | Bot 内部履约的命令与完整证明 |
| `settlement_funding_scope`、`settlement_funding_accounts`、`settlement_funding_sources`、`settlement_funding_entries`、`settlement_funding_allocations`、`settlement_funding_lots`、`settlement_funding_receipts`、`settlement_funding_returns`、`settlement_funding_commands` | Bot 资金范围、账户、来源、分录、用途占用、lot 绑定、收款绑定、返还与命令账本；账户策略（strict_cash/record_only）由触发器禁止改写。`settlement_funding_returns` 自迁移 `000115` 起只追加：每行以原投递为主键，并唯一绑定退件案件、Take 投递与 `returned_delivery` 来源（新行由 NOT VALID 的 CHECK 强制）；返还只凭精确领回证明写一次，原分配由 `spent` 恢复为 `available`、金额仍为原额，分录种类为 `return`，来源额度按 `issue` 与 `return` 合计消耗。迁移 `000117` 增加 `(uid,id)` 复合唯一键及分录复合外键，确保 `debit_id`、`credit_id`、`source_id` 所指资金对象与分录 `uid` 一致；同一来源可合法拆成多条 `issue` 分录，不按 `source_id` 限定唯一。迁移 `000120` 限制同一来源累计 issue/return 不得超过额度并使资金分录只追加；迁移 `000131` 以来源行的累计 `issued_amount` 在插入时原子更新及校验该上限，并禁止来源已有发行/返还后修改 `amount`；迁移 `000122` 运行账号对分录只授 INSERT |
| `settlement_funding_delivery_bindings` | 出站投递曾占用的资金分配历史（迁移 `000115`，只追加）：reserve 时登记，迁移时补登既有指针；分配指针在退件返还或资金占用释放后换代到补寄投递，旧派发仍按历史绑定定位原账户并受资金保护。退件返还过的旧派发，迟到回调只能重放原“已寄出”结论；被释放的旧投递，迟到回调一律以冲突拒绝，见下文 `settlement_unsent_releases` 行 |
| `settlement_funding_collection_reserves` | 追加额度对在途拍卖 COD 的收款预留事实（迁移 `000176`，`compatible`，只追加，行触发器拒绝 `UPDATE`/`DELETE`、语句触发器拒绝 `TRUNCATE`）：`(source_id, payment_obligation_id)` 主键，列为来源、资金账户 UID、付款义务、投递、寄出时刻 `sending_at` 与面额 `face_amount`；`(uid, source_id)`、付款义务、投递三个外键都是 `ON DELETE RESTRICT`。只在 `funds reconcile` 的追加额度模式下与新的 `kind='reconciliation'` 来源、分录、命令账本同事务写入，预览 `collection_reserve_lots` 的每个条目一行，寄出时刻由服务端从已锁定的投递行复制。插入守卫 `guard_settlement_funding_collection_reserve_000176`（`23514`，约束名依次为 `funding_collection_reserve_source`、`_time`、`_payment`、`_unbooked`）要求：来源是同 UID 的 `reconciliation` 来源；寄出时刻不晚于来源建立时刻；义务是非寄售的拍卖付款（`winner_equipment_cod` / `winner_payment_carrier_cod`）、履约未 `satisfied`，投递是它的当前派发且寄出时刻相同，面额等于 `amount + carrier_credit` 并等于冻结载荷的 `cod`；付款尚无 `settlement_funding_receipts` 或 `settlement_funding_lots` 行。本表不进任何分配、不计入未支出占用，缺行只会让实收被寄出边界拒绝；迁移不回填既有来源 |
| `settlement_unsent_releases` | 资金占用释放事实（迁移 `000175`，`breaking`，只追加，行触发器拒绝 `UPDATE`/`DELETE`、语句触发器拒绝 `TRUNCATE`）：`auction-cli settlement release-unsent` 的命令账本，`command_id` 主键并保存请求摘要（同 ID 同参重放原结果，异参拒绝）、被释放的旧投递（唯一，每个投递至多释放一次）、义务、资金账户 UID、分配、金额、证明档位 `proof_tier`（闭集只有 `system_not_started`）、它授权的补寄派发编号 `released_dispatch_no`（`(义务, 编号)` 唯一）、操作者、原因、原快照与结果。**准入**在同一 Serializable 事务内按人工 Sent 确认的锁序重新读取，任一不满足即拒绝：拍卖结算来源的 main 现金 Send（`credits > 0`、`cod = 0`），义务是非寄售合同的卖方货款或买方退款且 `business_state = ready`；投递 `failed`、无租约、无远端引用，`result_metadata` 的 `write_started` 与 `outcome_unknown` 都是明确的 JSON `false`（缺键、`null` 或非布尔一律按可能已寄出处理），没有 `sweep_retries`、`resolution`、`returned_mail_id`，没有 Sent 绑定、人工 Sent 确认或 Sent 观察，没有被退件案件、资金返还或装备损失绑定；退件案件授权的补寄不单独阻断（被释放后，`resend_pending` 案件从它授权的派发出发，沿“被退役投递的释放事实 → 该事实授权的后继派发”的链走到没有被释放的链尾，以链尾投递的可信 Sent 证明转为 `resent`；最多跟随 32 次连续释放，超过即保持待补寄）；恰有一条指向该投递的等额 `unknown` 分配且与历史绑定一致；该投递仍是履约的当前派发、履约停在 `failed` 或 `manual_reconcile`、恢复记录仍允许该义务执行；资金账户为 `ready` 或 `frozen`。**写入**（同一事务）：分配 `unknown → available` 并清空投递指针，追加状态分录 `release`（`settlement_funding_entries.kind` 闭集新增）与资金命令账本 `action = release`（目标为原投递）；旧投递保持 `failed`、失败码改为 `funding_released_unsent`、fence 加一、`result_metadata` 追加 `resolution = operator_released_unsent` 与 `release_command_id`（原失败元数据保留）；履约重置为下一派发编号的 `pending`；审计 `delivery.funding_released_unsent`（审计 ID 即命令 ID）；在退役后的 fence 上追加 `operator_acknowledged` 处置（`reason_code = funding_released_unsent`，来源引用该审计）。历史绑定 `settlement_funding_delivery_bindings` 不动：旧投递此后仍被判为有资金关联，Admin 动作照旧拒绝，迟到回调因 fence 失配不能再改动资金。不接受操作者声明“确未寄出”：结果未知且 Sent 里没有邮件的投递、异世界付款载体与寄售合同义务不在范围内 |
| `settlement_legacy_self_reconciliations`、`settlement_legacy_bot_seller_claims` | 历史 Bot 自交易结算的核对证明（只追加） |
| `settlement_equipment_losses` | 装备损失的人工责任声明与原 owner 快照；command/lot/recovery/payment/delivery/seller/refund 各自唯一，只追加，永久退役原投递 |
| `settlement_recoveries`、`settlement_recovery_actions`、`settlement_recovery_commands`、`settlement_recovery_health`、`settlement_recovery_return_consumptions` | 付款超时恢复的状态、动作、人工确认、健康与 COD 退回计数；迁移 `000129` 要求新建 `buyer_blacklist` action 携带理由，历史 NULL 理由保持原样；迁移 `000164`（`breaking`）为 `settlement_recoveries` 新增可空 `payment_default_at`（付款违约判定时刻，约束：非空时不早于 `payment_deadline_at` 且 `stage <> 'awaiting_payment'`），并把 `settlement_recovery_actions.kind` 闭集新增 `payment_recall`（约束 `ordinal = 3`、`source_mail_id` 与 `reason` 为空），规则见[docs/guide/settlement.md#4-恢复付款超时与拒收](../guide/settlement.md#4-恢复付款超时与拒收)；迁移 `000173`（`compatible`）为 `settlement_recoveries` 新增可空 `refund_released_at`（买方退款放行时刻），见下表“重挂阻断时的买方退款放行”。`settlement_recovery_actions.retry_count` 记连续失败释放次数：正常等待（等外部结果 `recovery_evidence_not_observed`、买家不可收信而暂不寄提醒 `recovery_recipient_ineligible`）的释放清零，上一次释放是正常等待时失败从 1 重新计起；`settlement_recovery_health.failed_action_count` 计终态失败动作，以及仍在自动重试、连续失败达 10 次的动作，记录已阻断或领取条件已不成立的动作不计 |
| `settlement_return_evidence` | 恢复流程不处理的结算退件的消费事实（迁移 `000111`，只追加）：以入站邮件 ID 为主键，记录处置闭集 `untrusted`（来源无法证明）、`unbound`（无法唯一绑定原派发）、`fulfillment_terminal`（履约已终结，只留证）与 `manual_reconcile`（同事务把未终结履约转人工对账，失败码 `settlement_mail_returned`），以及原因码、原义务、原投递与消费前的履约状态；消费本身不领取、不退回、不重发，不写 `settlement_funding_returns`，不改变资金 |
| `settlement_return_cases` | 结算退件案件投影（迁移 `000114`）：每条退件证据一个案件（含 untrusted/unbound/fulfillment_terminal），主键即退件邮件 ID；记录绑定的原派发（投递与派发编号，同一原派发至多被一个案件绑定）、状态闭集（`quarantined`、`recheck_pending`、`awaiting_decision`、`take_pending`、`take_unknown`、`resend_pending`、`held`、`resent`、`inbox_closed`、`reviewed`）、当前判定原因、领回后计划（`resend`/`hold`）、建案时冻结的补寄上限（领域常量 3，不含首寄）、本案授权的补寄编号与 `case_version`；经重新核验改绑的案件以 `verified_version` 引用改绑所依据的核验事实，此后资产、Take 预期与巡检身份都以该核验事实为当前有效证据，入站证据原文不改写。案件终结只表示本次退件处理完成，不消灭原权利人的权益。Admin 导航待办 `settlement_returns` 与三类退件告警（`settlement_return_pending`、`settlement_return_quarantined` 与按原因分作用域的 `settlement_return_take_unknown`）都只按 `closed_at IS NULL` 计数（含隔离、待核验与 Take 结果未知），不要求存在义务 |
| `settlement_return_commands`、`settlement_return_events` | 退件 Admin 命令账本与案件事件（迁移 `000114`，只追加）：命令按 `command_id` 幂等（同摘要返回原结果、不同摘要冲突），记录动作、摘要、actor、期望与结果版本；事件以 `(案件, 版本)` 为主键，每次案件版本推进恰好一条，Admin 事件引用命令，Worker 事件为空。`take_observed` 只追加邮箱维护在原 Take 会话里的观察（案件状态不变，详情与告警据此给出 `take_unknown_reason`）；`take_retry_requested` 由 Admin 再次领回命令触发，重新排队同一 Take 而不消耗自动重排预算 |
| `settlement_return_actions` | 退件持久 Take 投影（迁移 `000114`）：每案至多一项，冻结来源世界/MID 与精确预期 Credits/COD/附件；`pending` 由 Worker 锁内复核同邮件互斥后经 delivery owner 以受限来源 `settlement_return_action` 准备并激活投递（`enqueued`），终态后凭精确领取证明转 `satisfied`，失败或未知转 `manual_reconcile`（不自动重试）；唯一例外是持久结果证明确定未外写（`write_started` 与 `outcome_unknown` 都是明确的 JSON 布尔 `false`，缺键、null 或错误类型都不算；没有 `sweep_retries` 与远端引用）的失败，案件 owner 在收口时以新 fence 重新排队同一投递、动作保持 `enqueued`（每案最多两次，记在案件事件）。激活前即发现同邮件冲突时不写入投递，动作保持没有投递身份的 `pending`，原因记在案件事件；另一 owner 的意图确定从未执行后案件交接回 `take_pending` 再激活，之后投递台拒绝重新激活那条意图。结果未知之后只由邮箱维护凭原 Take 会话的观察推进：integrations 核对过收件人（执行 Take 的凭据所属账号的预期玩家名，缺失即不成立）、原身份、原退件正文前缀与领取回执的完成证明（`action_recovered_inbox_v1`/`take_receipt_proven`，预期资产逐项一致；只凭附件已为空不接受）与投递收口同事务转 `satisfied` 并按领回证明记账；迁移 `000125` 要求该 `manual_reconcile → satisfied` 转移绑定同一案件、原派发、Take 投递与当前 fencing attempt，只有原邮件领取证明及唯一精确 Take 事实均匹配时才允许。原资产完整仍在则投递重新排队、动作回到 `enqueued`、案件回到 `take_pending`；自动重排用满后，当前 fence 上最近一次观察为 `assets_claimable` 时 Admin 可再次领回同一投递，动作与案件按同一路径重新排队，不消耗也不重置自动重排预算。迁移 `000117` 以延迟约束触发器保证已绑定动作的 `delivery_id` 不可换代或删除，并校验其投递的来源、`settlement_return:<return_mail_id>` 身份、prepare/activate 命令、世界、Take 操作及外部邮件 ID 与动作一致 |
| `settlement_return_verifications` | 未绑定退件只读重新核验读到的完整证据（迁移 `000114`，只追加）：以写入它的案件推进版本为键，记录与入站证据同一严格模型的证据对象、判定（分类与原因码）、唯一绑定的原派发与观察时刻；读不到原退件时不写。改绑时案件引用它，其余结论只留作核验历史 |
| `settlement_return_takes` | 精确领回证明的消费事实（迁移 `000114`，只追加）：案件、Take 投递、原派发投递与（世界, MID）各唯一，记录领回的资产与证明摘要；资金返还、代管责任与对账位置都以它为准，只消费一次 |
| `settlement_fulfillment_dispatches` | 结算义务派发历史（迁移 `000115`，只追加）：`(义务, 派发编号)` 主键、投递唯一；首寄 `authorized_by` 与 `authorized_by_release` 都为空，补寄的授权来源恰为一种：授权它的退件案件 `authorized_by`（每案至多一次），或授权它的资金占用释放事实 `authorized_by_release`（迁移 `000175`，唯一，复合外键要求与释放事实的义务和派发编号一致）；两者并存或都为空由 CHECK 拒绝。履约准备事务登记本次派发，并要求补寄收件人等于被取代派发的冻结收件人；迁移补登既有的首寄 |
| `deliveries` | 出站邮件 outbox：来源、收件人、负载、状态（prepared → pending → claimed → sending → succeeded / failed / manual_reconcile）、租约与 fencing；`payload` 仍是唯一真相，热键 `world`/`operation`/`template` 由迁移 `000094` 提升为只读生成列 `payload_world`/`payload_operation`/`payload_template`（`GENERATED ALWAYS … STORED`，写入方不能也不得直接赋值）。发送类别由 `public.delivery_send_category(origin, payload)` 判定；迁移 `000098` 修复 082 漏回的 `rekey_key`/`rekey_result`，两者仍属 `account` 类别，并重建表达式索引；Admin 列表的 Rust 类别投影由 PostgreSQL 用例对全部模板与来源逐一和该函数比对。通知载荷的模板约束只由 `auction-application` 的 `MailNotificationTemplate::binding` 定义，见[crates/auction-application/README.md#会话与开关](../../crates/auction-application/README.md#会话与开关)的“通知投递约束”条目；普通（非结算）投递的来源 × 操作组合、规范 UUID、附件装备 ID 与 `external_mail_id` 由同一 crate 的 `MailDeliveryShape` 统一判定，入队、发送前解码与资产冲突排除口径一致，见[docs/guide/mail-flows.md#普通投递载荷口径](../guide/mail-flows.md#普通投递载荷口径)。这些口径由写入方保证，表上只以 CHECK 约束 `origin_kind` 闭集与 `payload` 为 JSON 对象。迁移 `000114` 在闭集中加入只做 Take 的受限来源 `settlement_return_action`（`origin_id` 为 `settlement_return:<案件 ID>`，收件人字段匹配系统发件人 `MoogleMail`），它与入站邮件和恢复动作对同一邮件的领取/退回在 world 行锁下互斥，失败与未知不解除。迁移 `000134` 另加入 `consignment_disposition`（只做 Take/Return，载荷 `schema_version=2`；领取、sending 围栏、租约释放、过期回收与邮箱巡检等通用投递路径按来源排除它，Take/Return 只由寄售专用链在一次性起写许可下执行）与 `consignment_notice`（通用 Send，载荷 `schema_version=1`，支持 `template=consignment_season_notice`〔固定 `isekai`〕与迁移 `000137` 新增的 `template=consignment_payment_reminder`〔`main` 与 `isekai` 双世界〕，附件、Credits 与 COD 均为零；`origin_id` 为 `consignment_notice:<通知 ID>`，`external_mail_id` 为 `consignment-notice:<通知 ID>`，发送类别 `settlement`） |
| `delivery_send_attempts`、`delivery_sent_bindings`、`delivery_take_attempts` | 发送/收取尝试的摘要与远端邮件 ID 绑定（只追加），用于结果未知时的对账 |
| `delivery_sent_confirmations` | Admin 与正式 CLI 的人工 Sent 观察命令、请求摘要、接受项、原 owner 快照与结果；只追加，按当前 delivery/fence 和 world/MID 唯一 |
| `delivery_send_cadence`、`delivery_admin_commands` | 同类邮件发送节奏；Admin 投递操作账本 |
| `delivery_external_quarantines` | 恢复后外部核对隔离事实（迁移 `000096`，只追加）：`scan_id`、投递与隔离时 fence、world/MID、Sent 详情完整收件人与标题、`sent_at`/`observed_at`；同一投递/fence 与同一 world/MID 各只允许一条。写入与把 pending/claimed 投递改为 `manual_reconcile` 在同一事务内，不重发、不领取、不改写资金或结算。恢复库没有该投递当前 fence 的冻结发送尝试时（备份点仍是 pending/claimed，旧 Worker 在快照之后才进入 `sending`），身份只能用 `payload` 的世界/收件人/金额/装备重建，`result_metadata.external_recovery_quarantine.match_evidence=restored_payload` 与失败码 `external_recovery_payload_match` 标明这是弱证据。无法唯一归属 Sent（多候选 MID，或多条投递共用同一 MID）时不写本表，只把投递阻塞为 `manual_reconcile`（失败码 `external_recovery_unresolved_send`、审计 `delivery.external_recovery_block`） |
| `delivery_dispositions` | 投递异常终态的统一处置事实（迁移 `000088`）：种类闭集包括 `auto_sent_proof`、`operator_sent_confirmation`、`admin_failed`、`equipment_loss`、`cod_returned`、`recovery_equipment_recovered`、`legacy_self`、`preflight_retired`、`operator_acknowledged`、`season_closed`；每种恰好一个来源引用，预检退役与季末关闭以投递行自身为证；只追加，不改变投递状态、资金、履约或资产。迁移 `000130` 验证 `cod_returned` 引用的 recovery 与投递同属该恢复付款义务、Send 操作及当前 fence，并保护其身份不被后续改写。迁移 `000137` 新增 `season_closed`（寄售季末关闭从未起写的取得工作时取消的投递，写入时固定解除告警）：插入守卫 `c7_season_closed_disposition` 要求投递是某个 Take 工作的 `consignment_disposition` 投递、该工作有 `season_ended` 关闭记录且没有起写事实、投递为 `failed/season_ended` 且从未进入发送围栏、处置作用在当前 fence，否则拒绝 |

Worker 在 `deliveries.result_metadata.mailbox_sweep` 与 `sent_reference_sighting` 中保存 Sent 详情实见的 `remaining_equipment_ids`，与 `remaining_equipment_count` 一并写入。清单由按字典序排列且互异的规范正十进制字符串组成，明确没有装备时为 `[]`。遇到无法规范化的编号时保留目击，清单记为 `null`。同一 MID 的新观测显示已领取时，在原 fence 的更新内把此前实见的非空清单保存为 `pre_collection_equipment_ids`，后续同 MID 的已领取观察继续保留它。不同 MID 之间不转移编号，历史记录不补填猜测值。原有的目击重排门依旧生效。

Admin 判失败后的 `sent_reference_sighting` 补采复用人工 Sent 准入的当前失败条件。投递为 `failed/admin_reconciled_failed`（`admin_reconciled_failed` 存于 `result_metadata.resolution`），最新 `reconcile` 账本结果仍为失败，且 fence 和失败码与当前投递一致。只在原 `mailbox_sweep_cursors` 轮转与预算有余量时，匹配本轮已读 Sent 条目。首次详情读取前按投递与 MID 追加唯一的 `audit_records` 事件 `delivery.sent_failed_detail_attempt`，记录当时的 fence。读取机会在观察被覆盖或换 fence 后仍已用过。只有同 fence 的实见详情写入 `deliveries.result_metadata` 并阻止重排，登记事件不证明邮件内容、不改变投递或履约状态。

人工确认在锁定投递后读取该观察，并在追加式 `delivery_sent_confirmations.original_snapshot` 中保存当时的 `delivery.result_metadata` 与选中的 `sent_observation_reference`（有对应观察时）。Admin 按所选维护证据引用，CLI 按请求 MID 取最新 Worker 观察。确认快照随命令账本永久保存，重放不依赖其后可变的观察。

结算退件只认系统来源：入站邮件的发件人恰为 `MoogleMail`、主题按 ASCII 不区分大小写等于 `[RTS] ` + canonical 结算主题（`auction equipment delivery`、`auction payment request`、`auction seller payout`、`auction buyer refund` 加 `[<义务 UUID>]`）时才记为 `settlement_recovery_returned` 证据；无前缀的结算主题按未知邮件处理。消费时再按入站展示快照中持久化的 `sender`/`subject` 复核同一来源，并把主题绑定到义务种类的 canonical 主题。来源可证明且义务是恢复记录付款或交付义务的退件只由恢复流程消费（`settlement_recovery_return_consumptions`）；其余全部退件（货款、退款、流拍/撤拍寄回、无恢复记录的付款，以及来源无法证明的历史记录）只由 `settlement_return_evidence` 消费，两边分区互斥，同一封邮件只消费一次。来源无法证明的历史退件不计入恢复退回次数，也不改变恢复状态。已认证的退件即使资产异常也照常形成证据，不阻塞收件游标。

能解析系统后缀的退件证据另记原收件人、原正文 canonical 摘要（与发送围栏冻结的 `body_digest` 同一规范）与正文末行的补寄派发引用 `v1/<派发编号>/<补寄投递 ID>`。消费时按派发历史解析原派发：没有引用的只认首寄（编号 1）；有引用的必须属于本义务、解析到同一补寄投递，且原正文摘要等于该投递某次发送冻结的摘要、原收件人等于冻结收件人；派发已被另一案件绑定、已被新派发取代、只登记了后续派发而缺首寄历史时都按 `unbound` 隔离，不默认绑定最新投递。每条证据同事务建立一个案件；只读重新核验改绑时更新案件的绑定与原因，证据原文不改写。

装备损失只能经 `SettlementEquipmentLossPort` 正式运维命令处置。准入为 Main 已结算成交、原 `winner_equipment_cod` 的首次且唯一库存读取失败（`attempt_count=1`、`fencing_version=1`、`not_observed`、`inventory/read/write_started=false`）、无 claim、无 Sent 绑定、无恢复动作或既有处置、无资金 lot 或资产冲突；历史多次尝试缺少逐次未外写证明，失败关闭。账户必须唯一且为 ready/record_only，strict_cash 不支持。

付款履约进入 `manual_reconcile` 后使用当前持久化版本作为围栏。卖方与退款履约必须仍处于未领取的初始待处理状态。

同一 Serializable 事务写入只追加损失事实及审计，CAS 三个期望版本；相同 command ID 同参先重放，异参或其他 ID 重处置拒绝，序列化冲突/死锁最多尝试三次。锁序为 command advisory → runtime generation → worlds → funding scope/account → auctions → recoveries → lots → equipment → users → obligations → recovery actions → deliveries → fulfillments。原 delivery 终结为 failed/equipment_destroyed 并递增 fencing，Admin 所有新动作均拒绝该退休投递。payment 以 `operator_equipment_loss_v1:<command_id>` 及请求摘要满足；这只是人工处置证明。refund 终结为 failed/operator_external_buyer_compensation 并保留同一人工证明，表示其执行责任转由操作者承担，不表示买方已获补偿。

`settlement_funding_lots.source_kind=operator_equipment_loss`；装备损失资金来源 `record_operator_equipment_loss` 只记录操作者承担的冻结 buyer_amount，且须匹配同 UID、付款义务、lot、完整 B/C/S/T 与损失事实摘要；冻结 compensation_amount 由 `record_compensation` 按冻结 B+C=S+T 分配到 seller/tax，不创建 collected_payment 或实收 receipt。相同记录型资金 owner 也允许 `record_internal_purchase` 按冻结 buyer_amount 入账；实收后的 `record_compensation` 必须绑定同 UID、付款义务、lot、冻结 compensation_amount、`collected` 资金 lot 与其 persisted receipt/collected_payment 来源。三类记录型 issue 都只能进入同 UID、同 lot、seller_payout 义务对应的 seller allocation；当前写入还要求该 lot 仍为 seller disposition、allocation 可用，历史迁移校验保留后续改为 retained/refund 的合法发行。Recovery 完成为 completed/resolution=NULL，不触发成交撤销、补偿池冲正、重列或黑名单。卖家只从 blocked 释放为 ready，由原正常 SellerPayout/Worker 流程真实付款；原 lot/auction settlement、补偿账本与冻结策略保持不可变。资金预览仅在损失事实、退休投递、人工证明及资金 lot 完整匹配时识别 refund 的终结和原投递的退休。

人工 Sent 收口只经 `DeliverySentConfirmationPort`，支持 main/settlement 的单件 `winner_equipment_cod`、`unsold_return`、`withdrawn_return` 及已寄出货款的 `seller_payout`。准入二选一且均须当前无租约/claim：结果未知的 `manual_reconcile/write_unknown/write_started=true`，或发送租约过期回收留下的 `manual_reconcile/lease_expired_outcome_unknown` 且 `result_metadata.outcome_unknown` 为 JSON `true`；或 Admin 对账判失败的 `failed` 投递（`result_metadata.resolution=admin_reconciled_failed`，命令账本中最新一条 `reconcile` 命令结果为 `failed`、fence 与失败码仍等于当前行，履约以同一失败码 `failed`），预览以 `corrects_admin_failure` 标明。两者都须具备同 command/hash/sending_at 的不可变当前发送尝试；退休装备损失、已有 MID、其他相同内容未绑定投递或付款提醒以外的恢复动作均拒绝，恢复只允许处于 `awaiting_payment`/`payment_overdue` 且无处置。原凭据必须仍为 active 同版本，sender UID 绑定唯一的 `ready` 或 `frozen` 资金账户（`unreconciled` 或不存在的账户拒绝；阻断项仍叫 `requires_unique_ready_sender_funding_account`，机器可读值不改名），有预期 player_name 时逐字匹配。冻结账户上的确认只把原 `unknown` 占用记为 `spent`，不解冻、不放行新支出，之后仍须[零额复核](../guide/settlement.md#对账模式与解冻)解冻。正文原摘要、世界、完整收件人、主题与冻结资产均核对，历史正文不按当前模板重渲染。

装备分支继续拒绝既有收款、资金 lot 或占用，核对冻结 item_name、零 Credits、精确 COD 与单件 EID。货款分支只接受完整正额 Credits、零 COD 与空 EID：未领取时原额仍在且回执为空，已领取时剩余为零并带唯一原生 `Removed attachment: <千分位冻结金额> Credits` 回执；金额、收件人、payload 必须与冻结卖方义务和结算一致。原资金 lot 必须为 `collected/seller`，原 `seller/unknown` allocation 的 UID、lot、义务、delivery 和金额，以及 reserve command、reserve/unknown 分录均须精确匹配。

`ManualSentEvidence` v1 严格拒绝未知字段；`sent_minute` 为 UTC 整分钟，结果未知时半开区间 `[minute,minute+60s)` 必须与原 `sending_at..completed_at` 相交；Admin 失败更正时须落在投递激活所在分钟至失败结论（`completed_at`）之间，早于当前尝试即要求 `accept_attempt_history`。观察不能早于原发送完成或晚于数据库当前时间。未收取时原/观察正文摘要一致、实际剩余资产精确相等且 receipt 为空；装备已收取时实际资产全零、EID 数组为空，唯一原生 `Removed attachment: <冻结名称>` 及可选精确 `CoD Paid: <千分位金额> Credits` 回执绑定原期待，观察正文摘要必须非零且不同于原摘要。此时须显式 `accept_collected_assets` 承担当前 EID 已不可见的人工关联责任；旧未绑定尝试须另行 `accept_attempt_history`，全部旧尝试及原未知结果保留。货款已领取同样须显式 `accept_collected_assets`；附件现金在发送时已离开账户，领取不改变资金结论。

同一 Serializable 事务按 command advisory → runtime generation → worlds → funding scope/account → auctions → recoveries → lots → equipment → credential → users → obligations → recovery actions → deliveries → fulfillments 顺序锁定，最多三次重试序列化冲突/死锁。同 ID 同参优先重放，异参、旧 fence 或冲突拒绝；追加 confirmation 与审计、引用实际 sending fence 的唯一 MID binding，原 delivery 保持当前 fence 改为 succeeded。独立标签 `sent_operator_confirmed_v1` 带 `external_reference_proven=true`，不产生 `sent_verified=true`。`delivery_has_operator_sent_proof` 必须匹配不可变 confirmation、原 snapshot、当前 attempt、binding、当前 delivery 与原摘要；迁移 `000074` 起原 snapshot 可为上述 Admin 失败结论，此时须在命令账本按命令 ID、结果状态、fence 与失败码找到该失败命令且其后无新命令；迁移 `000174`（`breaking`，只以 `CREATE OR REPLACE` 替换该函数，原有两支逐字保留，不改写任何行）起原 snapshot 还可为上述租约过期的结果未知（`outcome_unknown` 缺失、为 `false` 或不是布尔值都不成立）。确认事务在追加审计与处置事实之后、返回之前对当前投递自检 `delivery_has_frozen_sent_proof`，不为真即整事务回滚：尚未执行 `000174` 的库上，租约过期的确认被拒，不会提交后停在履约。共享 `delivery_has_frozen_sent_proof` 保持原自动证明并接受这一强谓词，履约 claim、内部收款、资金收据与恢复/退货消费方均不可仅凭 operator 标签成功。

统一处置事实只经 `DeliveryDispositionPort` 与存储层单一写入模块追加，写入方必须处在产生该终态的同一事务内：Admin 对账判失败、装备损失退役、`confirm-sent` 人工证明、维护扫描的自动 recovered-send、发送围栏前的预检退役、寄售季末关闭未起写的取得工作，以及操作者确认。`resolves_alert` 在写入时按领域闭集固定，不是读侧派生：交付与通知的失败水位只按“当前 fence 上没有解除计数的事实”过滤，不再按来源拼接专用排除谓词。当前口径沿用迁移 `000088` 之前的排除范围——预检退役中只有 `lot_watch_invalidated` 解除失败计数，改名、投稿场次已开拍与赛季边界已过的退役仍计入通知失败；放开属有意改变判定，须用户批准后新增迁移。寄售季末关闭（`season_closed`）解除计数已获维护者批准，只覆盖这一种类。迁移 `000137` 新增失败码 `consignment_notice_invalidated`（作废的寄售付款提醒，只作用于从未进入 sending 的投递），同样解除失败计数；只在分类口径生效，旧口径仍计入。

携带登录 key 的回信冻结 `deliveries.recipient` 和 `payload.user_key_user_id`。Worker 在构造正文前以及 `sending` 提交后、启动远端发送流程前的最后一次续租中按 UUID 锁读 `users.username`，与冻结收件名精确比较。`username` 是邮件身份的权威字段，`game_player_id` 是允许为空的兼容镜像。不匹配或用户不存在时，原 Worker 经投递结果事务追加 `delivery.fail` 审计并写入确定失败，保留本次 fence。围栏前复用 `invalid_payload` 的时间链，进入围栏后保留 `sending_at` 并使用 `preflight_blocked`。原因写入私有的 `result_metadata.preflight_reason=recipient_renamed`。外部写入开始后，租约不确定仍按原人工对账规则处理。Admin 释放或重排时在原事务内实时锁验绑定，拒绝时保留已有记录。实际 POST 前的等待见[注册与换绑](../guide/mail-flows.md#注册与换绑)。

读侧由运行时开关 `disposition_read_mode`（`legacy`/`shadow`/`classified`，见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)）选择口径，Admin 与 Worker 都按该开关读取同一告警快照。`shadow` 为缺省：旧口径继续持有裁决权，分类口径只用影子样本（`auction_shadow_evaluations_total`/`auction_shadow_mismatch_total`，owner `disposition_reads`）记录逐项差异，不改变告警可见值；`classified` 只有在影子期差异经观察与批准后由操作者显式切换。两条口径必须来自同一语句级快照：存储层用一条语句同时返回旧口径与分类口径的配对计数，禁止先读一条路径、再用连接池补读另一条路径，否则并发投递推进会制造假差异。回退只切换开关，处置事实表只追加、不删除。

履约终态的失败水位同属该口径：`settlement_obligation_fulfillments` 中装备损失的线下补偿（`failed` 且 `last_error_code=operator_external_buyer_compensation`）以 `equipment_loss` 统一处置事实解除计数（同事务写入，缺失时仍计入告警）。COD 退回达到上限后的履约终态由迁移 `000100` 的 `cod_returned` 处置解除：绑定原 COD 投递与当前 fence，来源引用 `settlement_recovery_id`，对同一恢复记录的 payment、交付、seller payout 与 buyer refund 义务解除计数。Admin 确认 `reclaimed`/`cancelled` 成交撤销同样写入 `cod_returned` 处置并收口原付款及未开始的卖方货款与交付（`recovery_reclaimed`/`recovery_cancelled`/`recovery_sale_voided`）；确认 `equipment_recovered` 写入迁移 `000113` 的 `recovery_equipment_recovered` 处置，收口原交付与卖方货款并同事务激活买方退款。确认与 Worker 自动推进共用同一发送与退件唯一归属谓词（计数或 Sent MID 证明），停在待发且未进围栏的原付款投递由恢复 owner 终结为 `failed/recovery_superseded`（不计入缺省列表，也不当成资产不明失败投递）；不成立时的阻断原因闭集为 `return_not_current`、`send_in_flight`、`sends_exceed_returns`、`send_without_sent_mid`、`send_records_incomplete`、`send_after_return`。确认事务锁序为补偿池 → worlds → auctions → recoveries → lots/equipment → obligations → recovery actions → 各义务履约当前指向的 deliveries（UUID 序）→ fulfillments（义务 UUID 序），与 Admin 投递命令同向。成交撤销与恢复接管后的业务判定、退款转换、投递台 `409 settlement_obligation_ineligible` 拦截及 `000112` 历史修复口径见[docs/guide/settlement.md#4-恢复付款超时与拒收](../guide/settlement.md#4-恢复付款超时与拒收)。

结算退件以案件单列（迁移 `000116`）：`settlement_return_pending` 计已绑定、尚未处理完的案件（待决定、领回中、待补寄），`settlement_return_quarantined` 计隔离与待重新核验的案件，`settlement_return_take_unknown` 计 Take 结果未知的案件并以原因闭集为 scope、每个原因一个信号（原因口径与 Admin 详情的 `take_unknown_reason` 相同，不计入 `settlement_return_quarantined`）；三者都按未结案案件计数、不要求存在义务，告警确认或静音不改变案件。已由未结案退件案件接管的人工对账履约不再计入履约人工对账；代管或留箱结案以 `settlement_return_held`/`settlement_return_inbox` 终结的履约，只在同一原派发上的案件已结案（`held`/`inbox_closed`）时于两种读取口径都不计入履约失败，案件缺失或未结案时继续计入。Admin 投递台对受限来源 `settlement_return_action` 的 Take 投递拒绝全部动作：结果未知只认系统可验证证明，不能人工重试或声明结果。这类投递归所属案件，投递水位（积压、失败、人工对账）、通知失败与导航待办的 `delivery_manual_reconcile` 都不计入，由三类退件告警与 `settlement_returns` 待办承担。

`operator_acknowledged` 由操作者命令写入，命令 ID 与请求摘要在该行内保存，同 ID 同参重放返回原结果、异参冲突。准入在最终 Serializable 事务内重新读取：投递必须是 `failed`、不是结算或恢复来源、没有履约义务、冻结载荷中 Credits 与 COD 均为零且没有附件装备；原因必填，操作者来源只能是 `admin` 或 `cli`。该命令不改变投递状态、资金、履约或资产事实，只追加处置事实与同事务审计（审计 ID 是处置的来源引用）。处置表只追加（触发器拒绝 `UPDATE`/`DELETE`），运行账号只获得 `SELECT`、`INSERT`。 资金占用释放（`settlement_unsent_releases`）复用这一种类，但由释放事务自己写入：命令 ID、请求摘要与审计来源同为释放命令，`reason_code = funding_released_unsent`，作用在旧投递退役后的 fence 上；它的准入是释放的准入，不是上面这组“无资金、无义务”的条件。

人工命令复用发送恢复 helper 把原 fulfillment 从 manual_reconcile（Admin 失败更正时从 failed）恢复 enqueued，不创建新投递或收款来源；更正移除投递上的失败标记，原失败结论保留在命令账本、审计与 confirmation 快照中。装备分支随后由 Worker 读取真实当前 Sent：未领取继续等待；已领取由原资金 owner 使用同账号会话证明记录 COD 实收，并按原冻结金额放行卖方付款。货款分支在同事务复用自动 recovered-send 的 `finish_funded_delivery(...Sent)`，将原 unknown allocation 记为 spent，追加一次以原 delivery 身份绑定的支出分录；原金额及资金来源不变，同 ID 重放不重复入账。收件人领取仍由正常履约流程核验，原 Admin 手填引用成功的 Send 禁止保持不变。

#### 资金预览的阻断类别、预留与提示

资金预览（`FundingReconciliationReader::preview_funding`，`auction-cli funds preview`）只读；对账与 record_only 开户在最终写事务内重算同一快照。`blockers` 是首次开户会被拒绝的全部原因。每个阻断项在产生时带一个类别，已有账户按命令意图只看各自的有效集合 `blocks.add_funds`（追加自有或补偿额度）与 `blocks.reverify`（零额复核、解冻），两者都是 `blockers` 的子集；同一阻断码被多处给出时取更严的类别。阻断码不改名，lot 与投递 ID 沿用带 JSON 引号的写法。

| 类别 | 成员 | 首次开户 | 追加额度 | 零额复核 |
| --- | --- | --- | --- | --- |
| structural | `funding_outcome_unknown`、`other_uid_protected_account_requires_reconciliation`、`record_only_account_blocks_cash_opening`、`consignment_cash_return:*`、`lot:*:seller_refund_conflict` | 挡 | 挡 | 挡 |
| proof | 没有列入其他类别的全部阻断项 | 挡 | 挡 | 不挡 |
| attribution | `consignment_sale:<合同>:uncertified`：本 UID、`strict_cash`、尚未认证也未封闭、开户边界链仍完整的寄售成交 | 挡 | 挡 | 不挡 |
| collection | `lot:*:payment_collection_unclosed`（付款投递可定位、有寄出时刻、COD 面额为正整数且等于付款义务的 `amount + carrier_credit`），以及同一 lot 的召回派生项 | 挡 | 不挡，逐笔按面额预留并登记 | 不挡 |
| opening | `lot:*:legacy_seller_unsettled`、`lot:*:legacy_refund_unsettled` | 挡 | 不产生 | 不产生 |

- 在途收款：付款未 `satisfied`、没有 `settlement_funding_lots` 行、未被恢复收口的 lot，其付款投递已外发。恢复收口除履约失败码属于恢复终态码的精确收口外，还包括下面“Admin 判失败后由恢复确认收口的原付款”一条。付款投递定位不到、只有 `succeeded` 状态而没有寄出时刻、COD 面额不是正整数或不等于付款义务的 `amount + carrier_credit` 时，`payment_collection_unclosed` 归 proof，不计预留，照常挡住追加额度。同一 lot 的召回派生项归 collection 的条件：`recovery_action:<动作>:assets_unresolved` 的动作是 `payment_recall`，状态为 `prepared`、`enqueued`，或为 `failed` 且其投递确定未外写；`lot:*:recovery_blocked` 的阻断码是 `recovery_delivery_failed`、没有人工核对指针与 `manual_reconcile` 的动作，且每个 `failed` 动作都是确定未外写的召回或零资产提醒的终态失败。其余一律归 proof。
- 在途收款不挡追加额度：提交时为预览 `collection_reserve_lots` 的每笔在途拍卖 COD 写一行 `settlement_funding_collection_reserves`（与新来源同事务）。COD 实收的寄出边界按“无预留边界”判定：本 UID 全部 `kind='reconciliation'` 来源中，没有为这笔付款登记预留（同一来源、付款义务、投递、寄出时刻与面额）的那些来源的最晚创建时刻；付款邮件必须晚于它寄出，否则以 `funding_receipt_send_before_boundary` 拒绝入账。无预留边界不存在（没有 opening 来源，或全部来源都登记了这笔付款）按 `funding_receipt_opening_source_missing` 拒绝。没有任何预留行的付款，边界就是最近一次来源的创建时刻，与此前相同；record_only 账户不产生预留行。零额复核不写来源，不移动边界。预留只解决补偿额度与寄出边界，实收仍须通过证据、载荷、寄出证明与恢复图的全部校验。
- `collection_reserve` 是追加额度时须从观察现金中先扣除的金额：全部在途收款 lot 的付款 COD 面额，加上已断链寄售成交的付款面额（付款义务的 `amount + carrier_credit`）。取面额上界，不区分买家是否已付。`collection_reserve_lots` 列出其中的在途拍卖 COD（`lot_id`、`payment_obligation_id`、`delivery_id`、`face_amount`，按 `lot_id` 排序），拍卖 COD 的预留合计只由这份清单求和；`facts.collection_reserve_items` 中 `kind='lot'` 的条目同步带 `payment_obligation_id` 与 `delivery_id`，所以含本改动的版本部署后 `preview_digest` 改变，确认短语绑定确切的预留清单。已断链寄售成交的面额只计入容量，不写预留行。`cash_floor.reverify` 等于未支出占用合计，`cash_floor.add_funds_base` 等于未支出占用、隔离增量与预留之和。
- 未注资旧 lot（付款已收、没有 `settlement_funding_lots` 行）的隔离额：退款已离开 Bot 计补偿额；否则货款已离开 Bot 计税额；其余计卖方金额加税额。“已离开”只认履约 `satisfied`、退件留箱结案（`settlement_return_cases.status=inbox_closed` 且履约 `failed/settlement_return_inbox`），或当前派发具备 `delivery_has_frozen_sent_proof` 且没有被退件案件绑定；只是状态为 `succeeded` 的投递不算。没有账户时，目标义务（退款义务已 `ready` 时是退款，否则是卖方货款）既未离开、也未被恢复收口、装备损失或领回代管（`held`）终结的，产生 opening 类阻断。
- 退件结案（`held`、`inbox_closed`，且履约的失败码正是 `settlement_return_held` / `settlement_return_inbox`）是终态处置，不再报 `lot:*:seller_state:unproven` / `refund_state:unproven`。
- 不重复隔离：待寄的结算投递，其义务在本 UID 名下已有 `available`、用途为 `seller` 或 `refund`、金额等于投递现金的分配时不再计入隔离增量；本 UID 已有 `ready` 或 `frozen` 账户时，`ready` 的 `winner_payment_carrier_cod` 义务上现金等于 `carrier_credit` 的待寄载体同样不计。形状不符的仍按旧附件隔离。已经写入的隔离额不回收。
- 领回现金的归属：状态为 `succeeded`、来源不是 `settlement`、带现金的投递报 proof 类 `delivery:*:legacy_generic_cash_unattributed`。结算退件的 Take 投递（来源 `settlement_return_action`、操作 `take`）在 `settlement_return_takes` 有以它为 `take_delivery_id` 的领回事实、且事实的 `credits` 与 `cod` 等于投递载荷时不报：这笔钱在未注资旧 lot 上按卖方金额加税额隔离，在已注资 lot 上原分配已恢复为 `available`。恢复动作的投递（来源 `settlement_recovery_action`）只有 isekai 付款载体的两种带现金：违约召回（`payment_recall`，操作 `return`）与取消领回（`cancel_carrier_take`，操作 `take`）。`settlement_recovery_actions` 有以它为 `delivery_id` 的动作、状态 `satisfied`、动作种类与投递操作对应、`proof_kind` 为 `delivery_recovery_recall_succeeded` / `recovery_recall_return_recorded`（召回）或 `delivery_recovery_take_succeeded`（领回）、且 `expected_credits` 与 `expected_cod` 等于投递载荷时不报：召回只让原邮件退回收件箱，领回的载体现金回到余额后不进任何用途分配、也不计入自有额度。Take 已成功但领回事实尚未写入（未收口，或证明不成立转人工）的，恢复动作未收口、失败、转人工、以 `recovery_recall_payment_observed` 收口或金额不符的，以及其他来源的现金投递，照常阻断。
- 不算结果未知的投递：已严格解码为零资产 Send 通知（闭集来源、`credits=0`、`cod=0`、无附件）且状态为 `failed` 的投递，含 Admin 判失败的；写入前确定失败的付款召回（`failed/recall_unavailable`、无远端引用、`result_metadata` 中 `write_started` 与 `outcome_unknown` 都是明确的 `false`）；资金占用已释放的未寄出投递（`failed/funding_released_unsent` 且 `result_metadata.resolution=operator_released_unsent`）。另有一类不看状态：来源为 `mail_intake` 的普通入站通知（闭集载荷、零资产、带正整数原信 ID），它不带资产，任何状态都不报投递阻断。除此之外 `sending` 不在此列；`manual_reconcile` 只有下面“停在结果未知、已由恢复收口的原付款投递”与“从未起写的退件接管 Take”两种例外。终态失败的零资产 `payment_reminder` 动作不再报 `assets_unresolved`。
- Admin 判失败后由恢复确认收口的原付款：原付款投递当前为 `failed`，当前 fence 上有 `admin_failed` 处置；以它为投递的履约为 `failed`、失败码与投递的 `failure_code` 相同（可同为空），且正是某条恢复记录的付款义务；同一 fence 上有来源为这条恢复记录的 `cod_returned` 处置；resolution 与处置原因码一一对应（`reclaimed`↔`recovery_reclaimed`、`cancelled`↔`recovery_cancelled`）。全部成立时付款按已收口处理：不报 `lot:*:payment_state:unproven` 与 `lot:*:payment_collection_unclosed`，不计 `collection_reserve`，该投递不报 `delivery:*:outcome_unknown` 与 `delivery:*:failed_assets_unproven`。确认不改写人工失败码，判定只读这些只追加事实；只判失败未确认、当前 fence 上没有 `admin_failed` 处置（迁移 `000088` 回填的处置算数，失败码与投递行比较而不取处置上的原因码）、履约失败码与投递失败码不同、处置原因码为 `cod_returned_three_times` 的，照常阻断。未达退回上限、恢复记录带 `cod_delivery_admin_failed` 的成交没有收口处置，`recovery_blocked` 与上述四条都在。收口后投递的 fence 与来源由迁移 `000130` 冻结。本条与下一条只解除成交自身的阻断，不涉及资金占用：isekai 付款载体（main 世界、`credits` 等于 `carrier_credit`）在本 UID 已有账户时于发送前占用 `carrier` 用途的分配，发送结果未知后分配停在 `unknown`；判失败、恢复确认与达上限自动退回都不改分配，释放未寄出占用与退件返还只接受 `seller` / `refund` 用途，因此这类成交收口后仍报 structural 类 `funding_outcome_unknown`（开户、追加额度与零额复核都挡，现金外发的资金门同样拒绝），目前没有系统内出口。没有账户时不产生这笔占用；main 世界的原付款不带现金，不受影响。
- 停在结果未知、已由恢复收口的原付款投递：投递为 `manual_reconcile`，以它为投递的履约为 `failed`、正是某条恢复记录的付款义务，失败码等于当前 fence 上来源为这条恢复记录的 `cod_returned` 处置的原因码，且 resolution 与原因码一一对应（`reclaimed`↔`recovery_reclaimed`、`cancelled`↔`recovery_cancelled`、`returned_after_three_cod_returns`↔`cod_returned_three_times`）时不报 `delivery:*:outcome_unknown`：Admin 确认与达上限自动退回都只收口履约、不改投递状态，此后没有命令能再改这一行。没有处置、失败码或原因码不符的照常阻断。
- 从未起写的退件接管 Take：来源为 `consignment_disposition`、状态 `manual_reconcile`、`sending_at` 与 `external_reference` 均为空，载荷 `operation` 为 `take`，载荷顶层与 `expected_manifest` 中的 `credits`、`cod` 都是 0，它正是某条 `consignment_return_intakes` 的 Take 投递（工作动作 `take`，接管行的工作、投递与决定三项一致），且这条投递与它的工作都没有 `mail_disposition_write_starts` 行（起写许可是唯一的 POST 前置，没有它即没有外写）。全部成立时不报 `delivery:*:outcome_unknown`，改列提示 `delivery:*:return_take_reconciled_unwritten`。已有起写、任一金额不为 0、或不是退件接管 Take 的寄售处置（寄件原信的 Take/Return）照旧按结果未知阻断。
- 重挂阻断：恢复记录的阻断码为 `relist_season_closed` 或 `relist_equipment_held`、阶段 `relist_pending`、没有人工核对指针、有在库证明，且这笔成交的资金事实已全部了结时，不报 `lot:*:recovery_blocked`，改给提示 `lot:*:relist_blocked_settled`。“已全部了结”只有两种形态：其一 `equipment_recovered`，lot 有 `settlement_funding_lots` 行、恢复记录有 `refund_released_at`、付款 `satisfied`、交付与卖方货款按 `equipment_recovered` 精确收口、买方退款履约 `satisfied` 或其退件已领回代管（`held`）；其二 `reclaimed` / `cancelled`，lot 没有资金记录、付款与卖方货款（及 isekai 交付）已由恢复处置收口、买方退款义务仍是 `contingent` 且履约 `pending`、没有投递。退款未付清或留箱结案、没有放行时刻的升级前存量、未注资旧成交上的 `equipment_recovered`、其他阻断码的记录照常归 proof。

`notices` 只提示，不阻断任何意图：

| 提示 | 含义 |
| --- | --- |
| `lot:*:legacy_resend_unfunded` | 没有账户；旧 lot 的目标义务算已结清，但属于领回代管，或已有寄出证明而收件人尚未领取。开户后若被退回或仍在代管，退件台不授权再寄或补寄（`obligation_ineligible`），只能领回代管或留箱结案 |
| `lot:*:legacy_unfunded_after_opening` | 已有账户；旧 lot 没有资金记录、付款已收、目标义务履约未 `satisfied`，这笔货款或退款付不出去 |
| `lot:*:legacy_inbox_liability` | 旧 lot 的货款或退款退件留箱结案：钱在 Bot 收件箱的邮件里，不在观察现金中，只列出不隔离 |
| `lot:*:relist_blocked_settled` | 恢复记录停在重挂阻断（赛季边界或寄售占用），这笔成交的资金事实已全部了结；记录仍没有系统内出口，只列出 |
| `delivery:*:return_take_reconciled_unwritten` | 退件接管的 Take 在写前核对中转了人工核对、从未起写：没有外写也不带资金，邮件仍在 Bot 收件箱，等运营处置；不挡资金操作 |
| `consignment_sale:<合同>:boundary_broken` | 未认证寄售成交的开户边界链已被之后的 opening 来源打破，无法再认证；付款面额计入 `collection_reserve` |

`preview_digest` 只覆盖 `facts`。本节涉及的 `facts` 内容：`lots` 各行增加 `manual_reconcile_delivery_id`、`seller_return_held`、`seller_return_inbox`、`refund_return_held`、`refund_return_inbox`、`seller_sent_proven`、`seller_return_bound`、`refund_sent_proven`、`refund_return_bound`；`deliveries` 各行增加 `resolution`、`obligation_kind`、`carrier_credit`、`obligation_business`、`covered_amount`、`return_take_credits`、`return_take_cod`；新增 `assetless_failed_deliveries`、`verified_unwritten_recalls`、`collection_reserve_items`（`{kind: lot | consignment_sale, id, amount}`）、`legacy_unfunded_lots`（`{lot_id, obligation_kind, execution_state, reason}`，`reason` 为 `return_held`、`sent_unclaimed`、`unsent`）、`legacy_inbox_liabilities`（`{lot_id, obligation_kind, amount}`）与 `consignment.uncertified_sales`（`{contract_id, chain_intact, payment_face}`）。`lots` 各行另增加 `refund_released_at`、`payment_admin_failed_closed`，`deliveries` 各行另增加 `admin_failed_recovery_closed`、`manual_reconcile_recovery_closed`（上面三条判定的结果）与 `return_take_unwritten_reconciled`（“从未起写的退件接管 Take”的判定结果）。facts 增列使摘要变化，升级后须重新预览。

### 邮件来源

| 表 | 内容 |
| --- | --- |
| `inbound_mail` | 每封已处理入站邮件的种类、内容摘要、决定与安全元数据（邮箱 + 邮件 ID 唯一）。隔离邮件交还原拍卖 owner 时按旧公式与旧字段集补写兼容行并关联 `mail_original_links`；列值、逐字段核对与不覆盖历史行的口径见[隔离邮件交还原 owner](../guide/settlement.md#隔离邮件交还原-owner) |
| `mail_commands`、`mail_admin_commands` | 邮件业务命令与 Admin 邮件操作账本 |
| `mail_poll_state` | 各邮箱的轮询游标、暂停状态与租约；`cursor_value` 是 Inbox 的唯一权威游标 |
| `mail_scan_checkpoints` | 按凭据、凭据版本、世界与 endpoint origin 保存 Sent / Read Mail 的最高 MID、水位时间与最近完整校验时间；迁移 `000101` 增加最近一次完整枚举的 Sent 页数、观察时间与当时生效的页数上限（仅服务远端页数告警，不参与发送证明）。只服务增量前缀，不是发送、已读、领取或完成证明，作用域不匹配或损坏时回退完整扫描（迁移 `000083`） |

### 实时与运维

| 表 | 内容 |
| --- | --- |
| `realtime_streams`、`realtime_events` | 事件流与事件（流内序号连续）；非竞价事件（拍卖创建、排期、Admin lot 修改、生命周期、录入、重挂、结算）在业务事务内取号并同事务写入，写入入口只有一个（Admin 重放自行推进流并写引用原事件的副本，不经此入口）；竞价事件与出价同事务写入，`stream_sequence` 在提交后分配，未分配行为 NULL 且不进入回放；按流读取与补读都走唯一约束 `(stream_key, stream_sequence)` 的索引，与它重复的 `realtime_events_stream_idx` 由迁移 `000183`（`breaking`）删除；迁移 `000118` 的历史 recovery 重挂来源经命令账本或 Worker 审计及目标载荷预检后保留原值，`origin_command_id` 的 `auction_commands` 外键为 `NOT VALID`，只约束后续非空来源以保持事件只追加；迁移 `000011` 的 `auction:discovery` 历史发现流只保留、不再写入、没有读者，见[docs/contracts/realtime.md](realtime.md) |
| `realtime_consumer_offsets`、`realtime_failures` | 各 consumer 游标与转发失败记录 |
| `operations_alert_runtime_state`、`operations_alert_signals`、`operations_alert_batches`、`operations_alert_batch_items` | 运维告警的运行状态、信号、批次与批次项；迁移 `000127` 将引用终态 delivery 的旧 pending/claimed 批次按 delivery 收口；只有批次与原始 `operations_alert` delivery 的命令、摘要及身份一致，且 delivery 仍处于未激活、零尝试的 `prepared` 状态时才保留可领取状态，其他非终态关联失败关闭 |
| `operations_alert_webhook_deliveries` | 独立 webhook 通道的持久投递账本；创建时冻结 JSON、每行唯一 `command_id`，lease/fencing 防并发重复发送，结果未知只进入 `manual_reconcile`。新 webhook 领取同时要求 `operations_alert_signals.silenced_until` 已到期，静默只抑制新的重复通知；已存在的 pending 重试按自身状态处理。它不消费 `operations_alert_batches` 或 MoogleMail delivery 状态；`next_webhook_at` 与 `next_notify_at` 分离。迁移 `000103` 增加 `operations_alert_signals.webhook_generation` 与投递 `signal_generation`：generation 只在 signal 从 inactive 变为 active 时递增，open 投递按 `(fingerprint, signal_generation)` 唯一；上一周期的 `manual_reconcile` 保留未知结果，不阻断新事件。迁移 `000122` 保留 INSERT/UPDATE 写入面并撤销运行账号 DELETE 权限 |
| `operations_alert_acknowledgements` | 迁移 `000089` 新增的告警台确认/静默只追加事实：`action`（`acknowledge`/`silence`）、唯一 `command_id` 与请求摘要、操作者、原因、静默秒数与到期时间。BEFORE UPDATE/DELETE 触发器与权限层拒绝改写；不改变 signal 状态、计数、阈值或业务数据 |
| `operations_alert_signals` 的确认/静默投影 | 迁移 `000089` 新增 `acknowledged_at`、`acknowledged_by`、`silenced_until`、`resolution_notified_at`。前三者是当前活动周期的快速投影，观察事务在 signal 从已恢复重新变为活动时清空；`resolution_notified_at` 只标记已恢复的每日摘要类信号已进入下一封摘要，两者都由追加事实表保存历史 |
| `operations_alert_signals` 的 kind / scope / source / identity 闭集 | 迁移 `000005`/`000015`/`000020` 建立，`000085` 扩展为 26 个 kind、9 个 source，`000091` 再扩展为 29 个 kind、11 个 source，`000095` 再扩展为 32 个 kind、12 个 source（新增 `reconciliation` 来源与 `custody_drift`/`solvency_shortfall`/`reconciliation_stale`），`000099` 再新增 `recovery_payment_mail_unsent`（33 个 kind，来源/范围仍为 `recovery`/`auction`），`000101` 再新增 `mail_sent_page_limit_approaching`、`forum_topic_page_limit_approaching` 与 `season_obligations_pending`（36 个 kind；来源/范围为 `mail`/`mail`、`forum`/`forum`、`lifecycle`/`isekai`），`000104` 再新增 `restore_drill_overdue`（37 个 kind；来源/范围均为 `backup`，只由 `alert report --restore-drill-dir` 写入，判定见[apps/auction-cli/README.md#主机侧运维告警报告](../../apps/auction-cli/README.md#主机侧运维告警报告)），`000110` 再新增 `fulfillment_collection_overdue`（38 个 kind；来源/范围为 `fulfillment`/`auction`，并把 `reconciliation` 补进 scope 闭集），`000116` 再新增 `settlement_return_pending`、`settlement_return_quarantined` 与 `settlement_return_take_unknown`（41 个 kind，来源均沿用 `fulfillment`，前两项 scope 为 `auction`，最后一项把九种 Take 结果未知原因补进 scope 闭集）：Worker 扫描的 `process`、`delivery`、`fulfillment`、`recovery`、`mail`、`credential`、`lifecycle`、`forum`、`notification`，以及主机侧 `auction-cli alert report` 报告的 `backup`（`disk_capacity_low`/`backup_failed`/`restore_drill_overdue`，scope `backup`）与 `wal`（`wal_upload_stalled`，scope `wal`）。`000091` 的 `account_busy` 使用 `recovery`/世界，`000095` 的三个对账种类使用 `reconciliation`/世界或 `custody`/`solvency`。迁移均登记为 `breaking` |
| `auction_forum_sync` 的远端页数观察 | 迁移 `000101` 增加 `remote_page_count`、`remote_page_count_observed_at` 与 `remote_page_limit`。只由论坛主题扫描写入，独立于业务 `updated_at`；仅统计可扫描场次（`preview`/`live`/`final`/`settling`，或仍待 terminal refresh 的终态）且观察不超过 7 天的行 |
| `auction_forum_sync` 的固定楼层写前意图 | 迁移 `000159`（`breaking`）增加可空列 `content_write_intent`（jsonb，`kind` 闭集 `contents`/`legacy_unknown`）。固定楼层内容租约的持有者在第一次编辑 POST 前于 claim 围栏下登记打算写入的各楼层内容；领取时只有存在意图的过期 claim 才固定为 `write_unknown`。镜像成功语句与发布证明在同一语句清除意图；对账通过时同事务把已证明的远端内容写入镜像列与续页表并清除（不推进 `content_revision`）；失败时仅在保留 `write_unknown` 时保留。迁移把当时 `content_claim_token` 非空的行写成 `legacy_unknown`。新列随该表既有数据族保留，运行账号的整表授权已覆盖。行为规则见[docs/guide/forum.md](../guide/forum.md#写入安全) |
| 保留期清理查找索引（迁移 `000160`） | 新增 `realtime_events_replay_of_event_idx`（`replay_of_event_id`，部分索引）、`realtime_failures_event_id_idx` 与 `realtime_failures_replay_event_id_idx`（后者为部分索引），使保留期演练/清理里的相关 `NOT EXISTS` 与 `ON DELETE RESTRICT` 外键检查由顺序扫描变为索引探测；另在 `audit_records` 新增表达式部分索引 `audit_records_retention_artifact_consumed_idx`（`metadata->>'artifact_sha256'`，限 `auction.retention.purge.artifact_consumed`）与 `audit_records_retention_purge_artifact_idx`（`metadata #>> '{filesystem,artifact_sha256}'`，限 `auction.retention.purge`），服务 `auction-cli db retention-purge` 文件回执判重，查询文本不变。不改任何可删集合与谓词；部分索引不增加出价热路径的写成本；登记 `compatible` |
| 邮件轮询人工单封跳过清单（迁移 `000161`） | 新增只追加表 `mail_poll_operator_skips`：`id`、`command_id`（唯一）、`request_digest`（32 字节）、`mailbox_key`（外键 `mail_poll_state`）、`world_id`（`main`/`isekai`）、`external_mail_id`、`reason_code`（闭集 `parse_failure`/`allowlist_block`/`other_deterministic`）、`reason`（单行 ≤512 字节）、`actor_id`（≤128 字节）、`operator_identity`（jsonb 对象，有效 UID 与 sudo 用户）、`entrypoint`（固定 `cli`）、`attachments_acknowledged`（恒为真）、`created_at`；`(mailbox_key, world_id, external_mail_id)` 唯一，一封一次。行触发器拒绝 UPDATE/DELETE，语句触发器拒绝 TRUNCATE；运行账号只有 SELECT、INSERT（授权经 `apply_auction_runtime_privileges()` 的改名包装链追加）。只由 `auction-cli mail skip-message --apply` 写入，Worker 只读：拼窗口时对清单内且列表投影不是寄售形状的 MID 不发详情 GET，改写 `decision_code=mail_operator_skipped` 的 rejected 入站事实。表本身即人工跳过的审计事实，数据族 `mail_provenance`，永久保留；登记 `compatible` |
| 读路径排序索引（迁移 `000162`） | 新增 `c5_contract_created_idx`（`consignment_contracts (created_at DESC, contract_id DESC)`）、`c5_contract_world_created_idx`（`(world_id, created_at DESC, contract_id DESC)`）、`consignment_listings_updated_idx`（`consignment_listings (updated_at DESC, id DESC)`）与 `audit_records_occurred_idx`（`audit_records (occurred_at DESC, id DESC)`），分别对应 Admin 订单 / 挂单 / 审计列表的排序，无筛选页与 keyset 页按索引顺序读到页大小即停；只加普通索引，不改任何表、约束与查询结果；每条新合同、挂单更新、审计多一次 B-tree 插入；登记 `compatible` |
| 函数级授权并入授权入口（迁移 `000163`） | 不改表、列、约束、触发器与函数体；`apply_auction_runtime_privileges()` 再包装一层（前驱改名为 `apply_auction_runtime_privileges_000161()`），把 `000093`、`000123`–`000157` 在入口之外写的 19 个函数级 `REVOKE`/`GRANT` 并入入口，使 `backup restore`（`--no-privileges`）与 `db grants` 重放后函数 ACL 与迁移得到的库一致。迁移链得到的库执行前后 ACL 不变；此前从备份恢复的库执行后收回这些函数的 PUBLIC 执行权，运行账号保留原有执行权；登记 `compatible` |
| 付款违约（迁移 `000164`，`breaking`） | 不新增表：`settlement_recoveries.payment_default_at timestamptz` 及其约束，`settlement_recovery_actions.kind` 增加 `payment_recall` 及 ordinal/来源/理由约束；旧程序不认识新动作种类，故为 breaking，保留期数据族不变 |
| 投递未收口部分索引（迁移 `000166`） | 新增部分索引 `deliveries_unsettled_idx`（`deliveries (status, created_at)`，谓词 `status <> 'succeeded'`），服务运维告警快照的投递、通知与配对口径水位，使其不再整表扫描只增不减的 `deliveries`；只加普通索引，不改任何表、约束与查询结果；未收口行的插入与状态变化多一次 B-tree 维护；登记 `compatible` |
| 原信观察预约码摘要（迁移 `000167`） | 原信观察表新增可空列 `body_code_digests` 与长度约束，含义见[收件、代管与处置表](#收件代管与处置表迁移-000134)；登记 `compatible` |
| 履约同装备加锁查找索引（迁移 `000168`） | 新增 `settlement_obligations_equipment_idx`（`settlement_obligations (equipment_id)`）、`settlement_recoveries_lot_idx`（`settlement_recoveries (lot_id)`），以及 `deliveries` 上两个 `jsonb_path_ops` 部分 GIN 索引 `deliveries_attachment_ids_idx`（`payload->'attachment_ids'`）与 `deliveries_equipment_secret_refs_idx`（`payload->'equipment_secret_refs'`），谓词都是对应数组不为空，关闭 `fastupdate`。内部履约、COD 与投递准备/激活/对账在持有 world 行排他锁期间按装备查找同装备的义务、恢复与投递并加锁，改为只读候选行；加锁集合、顺序与上限不变，只加普通索引，不改任何表、约束与查询结果。写入成本：携带装备的投递、义务与恢复行在插入和每次状态推进时，都要在适用的新索引里各多插入一次（这些表已有以状态列为键或谓词的索引，状态更新本来就不是 HOT）。用普通 `CREATE INDEX`（持 `SHARE` 锁），须在停机门禁下执行；本机 81 万条投递（460 MB）、30 万条义务、10 万条恢复的合成数据上四个索引依次耗时约 0.3 / 0.2 / 2.1 / 1.3 秒，合计约 13 MB；登记 `compatible` |
| 资金分录按来源查找索引（迁移 `000178`） | 新增部分索引 `settlement_funding_entries_source_idx`（`settlement_funding_entries (source_id)`，谓词 `source_id IS NOT NULL`），服务两处按来源读分录的核对：退回入账时分录守卫触发器核对“退回来源只发行一次”，使其不再在 Serializable 事务内整表扫描（整表谓词锁会让无关的并发资金事务相互冲突）；寄售实收平衡约束触发器按来源汇总新发行额（它按在途分配核对进出额的一步不经本索引）。来源累计发行上限由来源行的 `issued_amount` 计数把关，不读分录；只加普通索引，不改任何表、约束与判定结果；带来源的分录写入多一次 B-tree 维护；登记 `compatible` |
| 寄售在售件重新上架的事件边（迁移 `000181`，`breaking`） | 只重建 `consignment_events` 的 `consignment_event_edge`：自 `available` 增加 `relisted`（`public_user`，目标仍为 `available`，无原因），其余分支不变；不建表、不动数据、不改权限。挂单行级守卫、事件与命令核对、处分代与 position 守卫原样适用 |
| 寄售 `sale_pending` 出边与季末取消预约（迁移 `000171`，`breaking`） | 不建表、不动数据、不改权限；以 head 定义为底 `CREATE OR REPLACE` 三个函数并重建一个约束，只放宽。**挂单迁移**（`consignment_guard_listing`）：`sale_pending` 在既有 `closed(sold)` 与 `held_off_market(unpaid_recovered)` 之外新增三条出边——`→ held_off_market(paid_returned)`：同事务写入当前处分代 Sale 的 `refund_closed` 封闭事实与 `refund_returned` 处置记录，且 `c7_sale_original_back` 为真（原件从未离库或已被精确收回并消费）；`→ closed(season_closed)`：position 已是 `season_ended`，且本挂单没有仍持有买家付款的 Sale（无 `consignment_funded_sales` 行，或其为 `refund_converted` 并有 `refund_closed` 封闭事实），已收款未退款的成交不能借季末关闭；`→ closed(loss_confirmed)`：`c7_listing_loss_in_xact` 为真（与 `available` / `held_off_market` 同一判据），且当前处分代 Sale 已有 `refund_closed` 封闭事实与 `refund_lost` 处置记录。价格、快照与期限不变的要求照旧。**挂单事件**（`consignment_event_edge`）：自 `sale_pending` 新增 `hold_set`（admin、`paid_returned`）、`season_closed`（worker / system）与 `loss_confirmed`（admin）。**事件与命令核对**（`consignment_check_listing_event`）：`hold_set` 新增一支，只认 admin 对本挂单 Sale 合同的 `resolve` 命令，回执 `action` 为 `refund_returned` 且 `listing_change{listing_id, listing_version, state}` 与挂单新版本逐项一致；`season_closed`（worker 的 `season_close` 回执 `closed_listing_ids` 含本挂单）与 `loss_confirmed`（admin 的 `confirm_position_loss` 回执与同事务损失事实）沿用既有分支。**预约退休**（`c4_reservation_retirement_command_ok`）：`retired / cancelled` 新增一支，认本事务 worker 的 `season_close` 命令且回执 `closed_listing_ids` 含该预约的挂单，供季末关闭待寄挂单时同事务取消预约并释放装备占用。“同事务”按顶层事务号比较，保存点内写入的行不满足。此前已提交的季末关闭与退款封闭不会因本迁移改变，存量行不能据此直接改走 |
| 重挂阻断时的买方退款放行（迁移 `000173`，`compatible`） | 不建表、不回填、不改约束与权限（运行账号对 `settlement_recoveries` 已有表级 `UPDATE`）：新增可空列 `settlement_recoveries.refund_released_at`。只在 `equipment_recovered` 的重挂被阻断（确认事务与 Worker 到期重挂两个入口，阻断码 `relist_season_closed` / `relist_equipment_held`）时同事务写入，已有值不覆盖；其它结论与其它阻断不写。**买方退款放行口径**（履约校验、资产冲突门与资金转换三处共用同一谓词）：`resolution = equipment_recovered`、无人工核对指针、`custody_proof_digest` 非空，并且处于 `refunding` 且无阻断，或处于 `relist_pending`、`refund_released_at` 非空且阻断码为空或属于上述两个重挂阻断码。迁移前已停在重挂阻断的历史行该列为 NULL，不放行，仍由人工处理。**资产冲突门口径**同时收窄为“只算仍可能动到这件装备的事实”：其它 lot 上或有未激活（`dormant`）的义务不算冲突；同一装备（同世界、同外部 ID）更早的 lot 若所在场次已结算、已生成义务、没有未满足且已激活的义务、也没有未完成的恢复记录，其名下已完成的取回投递按闭合来源处理（已整场取消的场次同样算已结束）；随成交撤销收口的失败义务不算未满足，也不算冲突：履约满足 `recovery_closed_fulfillment_sql!`，同一 lot 的恢复记录 `stage = completed`，且其付款或交付义务的原投递在当前 fence 上有恢复来源处置（`recovery_disposed_delivery_sql!`），这些原投递也不算在途外发；其它 `failed`、结果未知与未完成照旧阻断；本恢复记录自己在放行口径内时不算对其买方退款的冲突（未满足的恢复动作不设例外，同一装备的其它义务也不豁免），且放行口径内的买方退款与库存动作一样按精确证明闭合本标的自己的投稿取回投递（载体付款、交付与卖方货款不闭合）；升级前已停在 `refunding`、被这条投稿取回记录误判为冲突的存量退款，升级后由 Worker 自动付出，只读清单见规则文档。**COD 退回候选**：付款履约已被 Admin 判失败（`failed` 且失败码不是恢复流程自己的终态码 `cod_returned_three_times` / `equipment_returned_to_seller`）的 `reclaiming` 记录，退回次数未达冻结上限且未违约时写阻断码 `cod_delivery_admin_failed` 并退出候选，审计 `recovery.cod_delivery_admin_failed_blocked`；已达上限或已违约时不写阻断码，保留 Admin 确认 `reclaimed` 的入口；其中已带 `send_unattributed` 的记录到复核时间按归属判定只解除阻断（不退回卖家）或只推迟复核。候选不分有无阻断，统一按 `updated_at, id` 取队头。这类记录与其余持久事实不符或状态过期的候选不改阶段、阻断与版本，只把 `updated_at` 推到队尾，审计 `recovery.cod_return_skipped`（`error` 为 `invalid_stored_result` 或 `stale_state`，每条记录每小时至多一条）。规则见[docs/guide/settlement.md#4-恢复付款超时与拒收](../guide/settlement.md#4-恢复付款超时与拒收) |
| `service_heartbeats` | 三角色进程心跳（TTL 30 秒），运行态保留语义为 `delete_after_age`（过期后保留 30 天，随 `auction-cli db retention-purge` 按 `expires_at` + 30 天规则清理）；Worker 的 `details` 声明 `forum_sync_enabled`、`settlement_return_recheck_worlds`（能只读核验结算退件的世界，未启用 MoogleMail 时为空，Admin 退件详情据此显示“核验能力不可用”）与 `settlement_return_take_worlds`（能以持久数据库凭据身份执行结算退件 Take 的世界，只配置 Cookie 或未启用 MoogleMail 时为空，Admin 退件详情据此显示“领回能力不可用”；每次发布心跳时按当前凭据重新计算，数据库凭据在运行中失效或邮件运行 owner 被撤销后，下一次心跳不再声明该世界）；最近一次未停止的声明在过期后一个 TTL 内仍算可用，口径见[docs/contracts/routes.md#admin-api](routes.md#admin-api)；`audit_failure_count` 在发布进程为 legacy/shadow 时是全部审计失败累计，classified 时仅为阻断就绪的 permanent + unknown 累计，成功写入不清零、重启归零；结构不变，完整分类计数在进程指标中保留，见[ops/config/README.md#就绪策略](../../ops/config/README.md#就绪策略) |
| `audit_records` | 追加式审计：操作者类型（public_user/admin/worker/system）、动作、实体、结果、来源（public/admin/worker/system/cli）与安全元数据；触发器禁止修改与删除 |
| 资产对账报告事实（迁移 `000095`） | 资产对账的 custody/solvency 报告只追加到 `audit_records`：`action` 为 `auction.custody.reconcile` / `auction.solvency.report`，`entity_type` 为 `custody_report` / `solvency_report`，`entity_id` 为报告 UUID，`metadata` 是带 `format` 版本的完整报告；`asset_actions_authorized` 恒为 false。部分索引 `audit_records_asset_report_idx` 服务“最近一份报告”读取；报告不新建可变表、不授权任何资金或资产动作。solvency 报告按当前有效的 `[worker.recovery].evidence_stale_after_seconds` 复核持久化余额观察的年龄，超过该边界即 `unknown`，不沿用旧的 `fresh` 标签。当前写入 `auction-custody-reconciliation.v2` 与 `auction-solvency-report.v2`，在途只认持久寄出事实：履约操作 `send` 且投递 `succeeded`、义务尚未 `satisfied`；其中履约仍为 `enqueued`（“已寄出、等待领取”）的是在途，寄出后因领取证据不符等转 `manual_reconcile`/`failed` 的是在途待核对，资产位置不随可变的执行态回退为待付或应在 Armory，对应义务仍按履约人工核对或失败处理。custody 不再把已寄出的装备义务（COD、异世界交付、流拍/撤拍退回，含已寄出待付款的 COD）及已寄出的退回投稿算作应持，本轮未在 Armory 观察到、也不因其他来源应持的件数分别记为 `in_transit_count`/`in_transit_reasons`（原因 `obligation_<义务种类>`）与 `in_transit_review_count`/`in_transit_review_reasons`（原因 `obligation_<义务种类>_<履约状态>`），一件装备只计一次，两类并存按待核对计；solvency 只把资金分配与同一投递、义务绑定且已 `spent`，并且寄出时刻（投递完成的 `deliveries.completed_at`）不晚于余额观察时刻（`balance_observed_at`）的货款与退款移出应付，分别记入 `in_transit_seller_payout_*`/`in_transit_refund_*` 与 `in_transit_review_count`/`in_transit_review_credits`/`in_transit_review_reasons`；寄出晚于余额观察（观察到的余额仍含这笔钱）、时刻缺失、分配缺失、未支出或绑定其他投递/义务的仍计入 `pending_*` 与 `required_credits`。成交撤销后装备的去向由恢复记录决定：原投递当前 fence 上已有恢复来源权威处置（`cod_returned`：main 收回、isekai 取消、三次退回；`recovery_equipment_recovered`）的付款或交付义务不再列为在途或在途待核对；被恢复收口精确终结（失败码、处置种类、来源恢复记录与义务角色对应，处置落在被处置投递的当前 fence 上）的原义务不再计入应持，改按恢复去向计入——收回待重列（缺失样本原因 `recovery_relist_pending`）与重列到尚未预展的草稿场次（`relisted_draft`）；重列场次进入预展后由预览分支计入，退回卖家由新的 `withdrawn_return` 义务计入，同一装备只计一次。偿付同样只凭精确收口事实移出已撤销的卖方货款，买方退款照常计入。v1 报告没有这些字段，读侧补 0/空列表，不重算历史报告 |

Worker 心跳的 `details.worker_cold_config` 为 `{"version":1,"sha256":"<64 位小写十六进制>"}`。摘要针对启动时的[非敏感冷配置投影](../../ops/config/README.md#worker-冷配置状态)，每个进程只计算一次，仅在 runner 已进入控制层 `serving` 时随心跳发送。进入排空后按原有频率发布的心跳省略该键。重发观察不会修改已持久化的同序号详情，较旧序号不能覆盖详情或续期。配置 GET 在只读事务中按 PostgreSQL 的语句时钟筛掉过期记录与 `stopping` 实例。未过期的 `starting` 保留为证据不全，比较只使用 `ready` 或 `degraded` 心跳的有效摘要。退件能力的过期宽限独立适用。对外健康响应使用原有安全投影。

### 用户反馈

迁移 `000165`（`compatible`）新增两张只追加表，归数据族 `user_feedback`（`retain_forever`，没有删除路径）。规则见[docs/business-rules.md#用户反馈](../business-rules.md#用户反馈)，接口见[docs/contracts/routes.md#用户反馈](routes.md#用户反馈)。

| 表 | 内容 |
| --- | --- |
| `feedback_submissions` | 已受理的反馈事实：`id`、`command_id`（唯一）、`request_digest`（32 字节）、`submitter_kind`（`user`/`anonymous`）、`user_id`（外键 `users`，`ON DELETE RESTRICT`）、`guest_name`（访客自填、未经核实，规范单行文本 ≤64 字节）、`category`（`problem`/`suggestion`）、`body`、`created_at`（事务时刻）。约束 `feedback_submissions_submitter_shape_000165`：账号反馈必有 `user_id` 且无称呼，访客反馈没有 `user_id`。`body` 为 1–2000 个字符，除 `\n` 外不含控制字符，不含 U+2028/U+2029，无首尾空白，与领域规则 `valid_feedback_body` 同一口径。索引 `feedback_submissions_created_idx`（`created_at DESC, id DESC`，反馈台翻页与访客合计额度）与部分索引 `feedback_submissions_user_created_idx`（`user_id, created_at DESC`，账号额度与外键） |
| `feedback_dispositions` | 处置事实：主键 `feedback_id`（外键 `feedback_submissions`，一条反馈至多一条处置）、`command_id`（唯一）、`request_digest`、`disposition`（`resolved`/`declined`）、`note`（内部备注，空串或规范单行文本 ≤1024 字节）、`actor_id`、`created_at`。处置与一条 `audit_records`（`action` 为 `feedback.resolve`/`feedback.decline`，`entity_type` 为 `feedback`）同事务写入 |

两张表的行级触发器拒绝 `UPDATE`/`DELETE`，语句级触发器拒绝 `TRUNCATE`；运行账号只有 `SELECT`、`INSERT`，因此不能加行锁：同一 `command_id` 以事务级 advisory 锁串行化，受理的额度计数另按提交范围（单个账号，或全部访客）取事务级 advisory 锁，锁顺序固定为命令 ID → 提交范围；并发的两条处置由主键裁决。授权入口再包装一层（前驱改名为 `apply_auction_runtime_privileges_000163()`），只追加这两张表的授权。

### 当前态投影

`public_sessions`、`admin_sessions`、`mail_poll_pending_reads`、`mailbox_sweep_cursors`、`mail_scan_checkpoints`、`auction_intake_targets`、`mail_runtime_generation` 只表示当前运行状态，由各自 owner 的生命周期维护，不作为历史事实。邮箱轮转游标按 (created_at, delivery_id) 排序并带 sweep/attempt token；迁移 `000124` 拒绝迟到批次回退。`auction_forum_reply_cursors` 已无读写方：逐主题游标存放在 `auction_forum_bid_commands.post_number`，该表只余迁移 `000005` 的种子行，迁移 `000097` 已删除该表及其余无人读写对象。

## 共有约束

- **幂等账本**：每个写命令 owner 都有命令表，以 `command_id` 为键保存 32 字节请求摘要与结果。同 ID 同摘要重放、异摘要冲突。
- **乐观版本**：可变聚合（拍卖、lot、用户、义务、投递等）带 `state_version` 或 `fencing_version`，命令以期望版本做 CAS。
- **只追加事实**：出价、代理转换、黑名单历史、论坛身份历史（迁移 `000143`）、审计、发送/收取尝试及 Sent 绑定、COD 退回计数、历史核对证明、场次与 lot 结算结果、补偿账本及冲正由触发器拒绝 UPDATE/DELETE，运行账号在权限层同样只有 `INSERT`（见[数据库账号与权限](#数据库账号与权限)）。资金账户仅冻结 `accounting_mode`/`policy_version`，其他运行状态可变；改名的原始名称证据保留，但撤销会更新 `user_renames.reverted_at`。
- **租约与 fencing**：Worker 领取的工作项（拍卖调度、结算、履约、投递、恢复、邮件轮询、论坛同步、私信、告警）都有 `lease_token`/`lease_expires_at` 与单调递增的 fencing 版本；租约过期可被重新领取，处于“发送中”的外部写入在结果未知时转为人工对账，绝不自动重发。
- **事务**：竞价、关键生命周期等命令使用 Serializable 隔离，序列化失败（40001）与死锁（40P01）由 owner 有界重试；同一幂等命令 ID 使用共用事务级 advisory lock 协调。运行期 claim、进度及部分账本写入也使用默认隔离事务，以行锁、租约/fencing、唯一约束等保障各自不变量，并非所有写入都是 Serializable。
- **失败诊断**：SQL 通用失败在原错误变体中附加 SQLSTATE 类别/代码及可用的约束名、表名，不保留驱动原文或业务值；字段可能缺失，错误文本不得决定自动重试或重发。格式与安全边界见[crates/auction-storage/README.md#sql-错误安全上下文](../../crates/auction-storage/README.md#sql-错误安全上下文)，不改变数据库 schema 或事务契约。
- **运行时独占**：Public realtime consumer、邮件 Cookie 与论坛 Cookie 的运行时 owner 使用 session advisory lock；运维工具的建库/重建使用集群级 advisory lock。
- **唤醒**：插入新的可发送投递的事务提交后，由完成插入的进程单独执行 `public.signal_delivery_ready()`（独立自动提交的 `pg_notify('auction_delivery_ready')`），Worker 投递循环据此提前唤醒（轮询仍是兜底）。入站邮件处理器入队的回信要等入站事实与命令账本随批次提交后才满足完成门禁，因此批次决定含投递时由提交批次的进程在提交后发送同一唤醒。通知不携带任务、不代替领取，租约与 fencing 仍是唯一的领取依据；通知不能在对应投递提交前可见。
- **CHECK 约束**：金额非负/为正、状态闭集、文本已修剪且非空、时间有序、互斥字段二选一等规则在数据库层强制，不依赖应用代码。

## 数据库账号与权限

迁移 owner 与运行账号分离。owner 是应用数据库 owner，只供 `auction-cli` 的 `db create`、`db migrate`、`db rebuild`、`backup restore` 与 `service start/restart` 使用，凭据固定在 owner-only 的独立敏感 TOML（`--owner-secrets`）。Public、Admin 与 Worker 共用一个运行账号 `auction_runtime`，角色本身在集群中预先创建，权限由迁移 `000081` 建立、`000122` 校验并由 `000131` 收紧资金来源写入面；`000143` 的入口在此基础上收口论坛身份历史与直接/继承的 DDL、序列写权限；`000153` 补撤 `public` schema 级 `PUBLIC` 默认 ACL（防止与全局默认 ACL 叠加）；`000155` 再把 12 张只追加命令账本与资金事实表的写入面收口为仅 `SELECT`/`INSERT` 并补齐阻断触发器。`000131` 起的授权入口每次执行都收回授权链各函数的执行权，`--no-privileges` 恢复后重放同样重新收口；`000163` 起入口还重放此前迁移在入口之外写的函数级授权（守卫触发器函数、`signal_delivery_ready()` 与 `recovery_payment_return_attributable_000123(uuid)` 只授运行账号执行，三个资金来源与卖家名守卫函数只由 owner 执行，PUBLIC 都不可执行），恢复后重放得到的 `public` 函数、表、视图、序列与列 ACL 与迁移得到的库逐项一致。

| 对象面 | 运行账号权限 |
| --- | --- |
| `public` schema | 只有 `USAGE`；`CREATE` 被撤销，因此不能建表、索引、视图、触发器或函数 |
| 普通可变表（`operations_alert_webhook_deliveries` 除外） | `SELECT`、`INSERT`、`UPDATE`、`DELETE`；任何表都没有 `TRUNCATE` |
| `operations_alert_webhook_deliveries` | `SELECT`、`INSERT`、`UPDATE`（迁移 `000122` 已撤销 `DELETE`，且无 `TRUNCATE`） |
| `settlement_funding_sources` | 运行账号有 `SELECT`，且仅可插入 `id`、`uid`、`kind`、`source_key`、`amount`、`proof_digest`；不可指定或改写 `issued_amount`，计数器只由分录触发器更新。权限重放同样保留此列级限制 |
| 只追加事实表（行级触发器拒绝 `UPDATE`/`DELETE`，其中 `credential_admin_commands` 仅放行父 `credential_keys` 删除触发的 `ON DELETE SET NULL`；语句级 `BEFORE TRUNCATE` 触发器覆盖 `runtime_switch_events`、`mail_template_events`、`bids`/`audit_records`〔`000139`〕、`forum_identity_history`〔`000143`〕、`000111`/`000114`/`000115`/`000132`–`000137` 的只追加表，`000155` 覆盖的 12 张命令账本与资金事实表，以及 `000165` 的两张反馈表；`000155` 未对其他存量只追加表补加 `BEFORE TRUNCATE` 触发器）：`auction_settlements`、`audit_records`、`bid_proxy_authorization_transitions`、`bids`、`compensation_ledger`、`compensation_pool_reversals`、`credential_admin_commands`（迁移 `000155`）、`delivery_admin_commands`（迁移 `000155`）、`delivery_dispositions`、`delivery_external_quarantines`、`delivery_send_attempts`、`delivery_sent_bindings`、`delivery_sent_confirmations`、`delivery_take_attempts`、`feedback_dispositions`（迁移 `000165`）、`feedback_submissions`（迁移 `000165`）、`forum_identity_history`（迁移 `000143`）、`forum_sync_admin_commands`（迁移 `000155`）、`lot_settlements`、`mail_admin_commands`（迁移 `000155`）、`mail_commands`（迁移 `000155`）、`mail_template_events`、`operations_alert_acknowledgements`、`rules_admin_commands`（迁移 `000155`）、`runtime_switch_events`、`settlement_equipment_losses`、`settlement_funding_commands`（迁移 `000155`）、`settlement_funding_entries`（迁移 `000155`）、`settlement_funding_receipts`（迁移 `000155`）、`settlement_internal_commands`（迁移 `000155`）、`settlement_legacy_bot_seller_claims`、`settlement_legacy_self_reconciliations`、`settlement_recovery_commands`（迁移 `000155`）、`settlement_recovery_return_consumptions`、`settlement_return_evidence`、`settlement_return_commands`、`settlement_return_events`、`settlement_return_takes`、`settlement_return_verifications`、`settlement_fulfillment_dispatches`、`settlement_funding_delivery_bindings`、`settlement_funding_returns`、`settlement_unsent_releases`（迁移 `000175`，含 `BEFORE TRUNCATE` 触发器）、`settlement_funding_collection_reserves`（迁移 `000176`，含 `BEFORE TRUNCATE` 触发器与插入守卫）、`user_blacklist_history`、`user_mail_commands`（迁移 `000155`） | 只有 `SELECT`、`INSERT` |
| 冻结证据与登记：`settlement_pools`（`000071` 行级 `BEFORE INSERT OR UPDATE OR DELETE` 冻结触发器；`000155` 未对其补加 `BEFORE TRUNCATE` 触发器，运行账号无写及 `TRUNCATE` 权限）、`schema_migration_compatibility`（`000075` 含 `BEFORE TRUNCATE`）、`_sqlx_migrations` | 只有 `SELECT` |
| 序列 | 只有 `USAGE`、`SELECT`；不授予 `UPDATE`，运行账号不能 `setval`；迁移 `000143` 的入口对仍存在的直接/继承 `UPDATE` 失败关闭 |

各表的运行账号写权限清单见[ci/checks/runtime-privileges.manifest](../../ci/checks/runtime-privileges.manifest)，由 `postgres_runtime_privilege_manifest_matches_catalog` 对迁移后的真实库校验。

迁移 `000081` 以固定角色名授权；`auction_runtime` 不存在、可登录属性不合格、是 superuser / `CREATEDB` / `CREATEROLE` / `BYPASSRLS` / `REPLICATION`、拥有 `public` schema 或其对象、或可继承 owner/superuser 时以明确错误终止，不放宽授权。`ALTER DEFAULT PRIVILEGES` 让 owner 之后新建的表默认只获得 `SELECT`（序列另加 `USAGE`），**新增写入面必须在对应迁移里显式 `GRANT`**，未授权即失败关闭。权限收紧只影响新角色，既有以 owner 运行的程序读写不变，因此登记 `compatible`。

运行账号必须对 `public` 下每张表与序列保留 `SELECT`：`auction-cli` 的逻辑备份（`backup create`、`backup scheduled` 与部署的停机备份）以 Worker 配置里的运行账号执行 `pg_dump`，任何一张表读不到都会让整次备份失败。迁移只收窄写入面，不收回读取面；确需对运行账号隐藏某张表时，先改变备份所用的身份。

公共文件的 `[database_roles] owner` 声明迁移 owner 账号名；`config check --strict` 要求三角色的 `[database].username` 都是 `auction_runtime`、`owner` 已声明且与之不同，否则部署预检失败。`db migrate` 等命令还会核对 `--owner-secrets` 的同库目标与账号一致性。

寄售授权在 `public.apply_auction_runtime_privileges()` 的撤权、统一授予 `SELECT` 后重建。五张寄售事实表另授 `INSERT`，触发器拒绝 UPDATE、DELETE 和 TRUNCATE。五张投影中只有许可单例不授 `INSERT`，所有新表均不授 DELETE、TRUNCATE 或整表 UPDATE。

| 寄售投影 | 允许运行账号更新的列 |
| --- | --- |
| `consignment_listings` | `state`、`price`、`state_version`、`current_snapshot_id`、`reason_code`、`seller_note`、`allow_offers`（迁移 `000157`）、`updated_at`、`expires_at` |
| `consignment_offers` | `state`、`decision_note`、`cancel_reason`、`contract_id`、`decided_at`（迁移 `000157`） |
| `consignment_registration_secrets` | `ciphertext`、`nonce`、`encryption_key_id`、`fingerprint`、`updated_at`、`retired_at` |
| `consignment_replay_keys` | `write_current`、`wrapped_key`、`nonce`、`encryption_key_id`、`updated_at` |
| `consignment_lookup_work` | 工作状态、计次、围栏、下次解析时间、租约字段与 `network_deadline`、最后安全原因、完成时间、更新时间 |
| `consignment_lookup_control` | 除主键外的全部列 |
| `consignment_mail_readiness` | 会话、epoch、策略摘要、allowlist、能力布尔、时效与 `version` |
| `mail_evidence_envelopes` | 密文、nonce、密钥标识、指纹、`updated_at`、`retired_at`；目前没有退役写端，密文随记录长期保留 |
| `mail_quarantines` | `version`、`state`、`updated_at` |
| `mail_quarantine_rechecks` | 状态、可用时刻、租约、围栏、计次与完成时间 |
| `consignment_deposit_reservations` | `state`、`last_command_id`、`retired_at`、`reason` |
| `consignment_reservation_secrets` | 密文、nonce、密钥标识、指纹、`updated_at`、`retired_at` |
| `consignment_equipment_claims` | `revision`、`reservation_id`、`position_id`、`changed_at`、`last_fact_id` |
| `consignment_custody_positions` | `state`、`version`、`current_generation`、`updated_at` |
| `consignment_refusal_cycles` | `state`、`closed_at`、`close_reason` |
| `consignment_sanctions` | `state`、`version` |
| `consignment_account_work` | `state`、`version` |
| `consignment_cash_return_blocks` | `state`、`cleared_by`、`cleared_at` |
| `consignment_funded_sales` | `disposition`、`version` |
| `consignment_right_notice_outbox` | `claim_token`、`claim_fence`、`lease_expires_at`、`sealed_payload`、`nonce`、`encryption_key_id` |
| `consignment_order_rechecks` | `claim_token`、`claim_fence`、`lease_expires_at`、`pending_dispatch_attempts`、`pending_take_works` |
| `consignment_order_heads` | `order_state`、`projection_version`（迁移 `000156`） |

迁移 `000134` 新增的其余 21 张表、`000135` 的 3 张合同表、`000136` 的 18 张事实表、`000137` 的其余 22 张事实表、`000157` 的只追加表 `consignment_listing_comments` 与 `000172` 的只追加表 `consignment_dispatch_voids` 都是只追加事实（触发器拒绝 `UPDATE`/`DELETE`/`TRUNCATE`），运行账号只有 `SELECT`、`INSERT`；`public.users` 新增 `consignment_mm_notify_offers`、`consignment_mm_notify_comments`、`consignment_mm_notify_sales`、`consignment_mm_notify_version` 四列并受同触发器与既有列集检查保护；迁移 `000157` 登记为 `compatible` 并纳入对应保留家族；全部寄售新表都没有 `DELETE`、`TRUNCATE`、整表 `UPDATE`、`REFERENCES` 或 `TRIGGER`。授权入口每次执行都会先收回自身与前驱函数的 PUBLIC/非 owner `EXECUTE`，再继承前驱守卫并重授当前权限矩阵。迁移 `000158` 在保留 `consignment_listing_comments` 只追加不变量的前提下将其 `buyer_user_id`/`author_user_id` 放宽为可空、新增 `thread_id` 与可选安全访客称呼列（回填既有 `thread_id = buyer_user_id` 后立即重建触发器），并在 `consignment_commands` v2 放行 `anonymous` 的 `create_comment`。

## 变更规则

1. 新增表、列、约束或索引只能新增迁移文件（编号连续），见[migrations/postgres/README.md](../../migrations/postgres/README.md)。新表对运行账号默认只读，新增或变更写入面必须在同一迁移里显式 `GRANT`（只追加表只授 `INSERT`）。
2. 每次新增迁移都把[ops/deploy/retention-policy.v2.json](../../ops/deploy/retention-policy.v2.json)的 `database_schema_version` 更新为新的最高版本（否则 `db inventory`、`db retention-dry-run` 与 `db retention-purge` 都拒绝运行，发布身份也会变化）；新增表还须加入对应数据族。运行态族的新清理规则只能来自用户决策，并须同时加入代码内闭集（`retention_rule_spec`）与政策校验，不能只改 JSON。
3. 同步更新本页的表分组。
4. 迁移须能在生产数据上安全执行：不得静默改写历史事实；需要修复数据时只修复有确凿证据的部分，其余保留原状并交给人工核对。

## 出站通知模板

迁移 `000108` 纯新增 `mail_template_events`，登记 `compatible`：旧程序不读取该表，继续使用自身配置里的模板。表的 UPDATE、DELETE、TRUNCATE 都被触发器拒绝，运行账号只有 `SELECT` 与 `INSERT`；数据族为 `schema_and_configuration`，永久保留且不授权清理。

模板键闭集、内置默认正文与占位符规则由 `auction-application` 定义（[crates/auction-application/src/ports/admin/runtime_config/mail_templates/mod.rs](../../crates/auction-application/src/ports/admin/runtime_config/mail_templates/mod.rs)），数据库只保存运营改过的正文：

- 每行是一条修订事实：非零 `command_id`（主键）、版本 1 的 32 字节请求摘要、`template_key`、单键递增的 `revision`（等于 `expected_revision + 1`，同键唯一）、`operation`（`set` 带 1–65536 字节的 `body`，`reset` 的 `body` 为空）、操作者、审计关联、固定结果与数据库接收时间。数据库对模板键只检查 1–64 字节的 snake_case，应用写入使用 Rust 闭集并在写入前按该模板的占位符规则校验正文。
- **生效规则**：每个模板键以 `revision` 最高的一条为准。`set` 使用其正文；`reset` 或从未有事实的模板键使用内置默认正文——内置默认正文随程序更新，数据库不保存它的副本。本版不认识的模板键被读取方忽略；正文不满足现行规则的修订退回默认正文并告警，不阻断发信。
- **写入**：同一事务内依次取命令锁、查账本、取模板键锁、核对最新 `revision`、写审计、写事实。同 `command_id` 同请求返回原事实且不追加第二条审计；同 `command_id` 不同请求、或 `expected_revision` 已过期，均为冲突。提交回执无法确认时结果未知，只能用原命令 ID 与原参数重试。
- **读取**：三个角色各自约每 5 秒读取一次并整体替换进程内快照；读取失败保留上一次成功的快照，从未成功读取时是内置默认正文。被超提醒在创建时按当时的快照渲染并冻结进载荷，其余通知在发送时渲染一次；修改模板不改写已创建或已发出的通知。
- 模板正文只是通知措辞，不决定金额、资格、幂等、锁、会话或审计。

## 运行时行为开关

迁移 `000076` 纯新增 `runtime_switch_events`，登记 `compatible`：旧程序不读取该表，既有业务约束、审计闭集与冻结事实不变。表的 UPDATE、DELETE、TRUNCATE 都被触发器拒绝，数据族为 `schema_and_configuration`，永久保留且不授权清理。

迁移 `000077` 只新增五个历史 SLI 索引，登记 `compatible`：旧程序只读写既有表，索引不改变查询结果、约束或写入语义；索引候选入口见[SLI 只读查询](#sli-只读查询)。

表按非零 `command_id` 保存版本 1 的 32 字节请求摘要、名称、递增 `revision`、`expected_revision`、`set`/`clear`/`expire`、布尔或枚举值、UTC 期限、操作者、入口、原因、审计关联及固定结果；每名称 `revision` 唯一，同一设置最多追加一次 `expire`。数据库对名称只检查 1–64 字节及 snake_case，应用写入使用 Rust 闭集。已知名称增加 Worker 专用 bool `metrics_sli_snapshot_enabled` 与 `mooglemail_poll_isolation_enabled`，以及三角色 bool `metrics_reject_forwarded_requests`；原审计模式和 Public/Admin 的 `readiness_cache_enabled` 保持。新名称复用解析、摘要、最新事实、到期和审计，不新增迁移。

读取先取每名称最新事实，再判断该 set 的期限。未设置、clear、expire 或最新 set 已过期均回落本角色启动时的 TOML 基线，绝不从更早事实恢复覆盖。未知名称在值解码之前忽略；已知名称的类型、枚举或结果投影损坏则拒绝整次刷新，保留原成功快照。新增名称须保持旧程序忽略规则；扩展已知名称的取值须另行评估跨版本兼容，不能默认兼容。

写事务为 Read Committed，锁序为共用 command advisory → 带命名空间的 switch advisory → 最新事实版本 CAS；该 owner 不取得拍卖等业务锁。锁后读取最新版本，同事务追加事实、可重放结果与审计。同 ID 同摘要先返回原结果，即使原设置已过期或已有后续命令也不续期、不改写；异摘要冲突。只重试明确中止的 `40001`/`40P01`，最多三次；提交回执未知要求原 ID、原参数重试。CLI 审计使用 `actor_type=admin`、`source=cli`，metadata 标注 `entrypoint=cli`、`os_uid`、可选 `sudo_user` 与 `executor=auction-cli`；Admin 写入保持 `source=admin`。`--actor` 是人工说明，不替代主机身份。

三角色的读取周期、单次预算与失败时的快照语义见[ops/config/README.md#数据库运行时开关](../../ops/config/README.md#数据库运行时开关)；读取成功时原子替换完整不可变快照。期限来自数据库时间，进程用查询开始时刻和单调时钟保守推算，不因传输延迟延长期限。Worker 每周期对最新且已到期 set 追加 expire，其命令 UUID 由原 set UUID 与固定 `runtime-switch-expire-v1` 派生；竞争时重新读取，结果未知保持原身份。实际回落不等待 expire 追加成功，原 set 的期限已是持久证据。

此缓存只选择已经就绪且正确的运行路径，不决定金额、资格、幂等、锁、会话或审计写入。运行时模式只改变审计分类累计的投影，不清零计数；HTTP 缓存绑定策略版本及期限状态，旧版本在途检查不得作为新版本缓存或返回成功。指标转发拒绝只允许命令层在线收紧，放宽须修改部署配置并重启；直接写库绕过命令不在该开关的威胁模型内。操作步骤见[ops/README.md#运行时开关](../../ops/README.md#运行时开关)。

## 连接档位与事务观测

连接分档不改变表、迁移、隔离级别、锁序、命令身份、追加审计或持久事件。三服务共享各自物理池，长期 owner 包含在上限内：Public 为 1；Worker 最坏为邮件所有权、论坛所有权与投递 LISTEN 共 3；Admin 为 0。LISTEN 仅唤醒，持久任务、租约与游标仍是状态来源，不建立第二套状态机。

连接模式、超时字段与启用前置条件由[ops/config/README.md#数据库连接分档](../../ops/config/README.md#数据库连接分档)拥有。默认 profiled、服务超时关闭；维护档不继承服务短超时，保留 owner 局部限界。会话参数修改需重启；事务 `SET LOCAL` 只覆盖该事务，结束后恢复会话值。`diagnose_relation` 的 250ms 限界与原回滚路径保持不变。

数据库指标仅为附加观测，完整名称、闭集标签与桶见[crates/auction-observability/README.md#数据库事务与连接观测](../../crates/auction-observability/README.md#数据库事务与连接观测)。一个事务操作包含原有内部重试，每次实际 BEGIN 获取阶段计一个尝试；竞价与结算 runner 的操作只覆盖事务尝试本身，提交后的补号、标记事件处理与 delivery 唤醒在观测窗口外按原顺序执行，不计入该操作的尝试，也不改写已归属的阶段；同一尝试的 `40001` 与 `40P01` 在映射前区分，重复映射不重复计数。只有实际进入下一次尝试才计 retry，只有 owner 确认预算耗尽才计 exhausted。现金 fence 冲突耗尽后返回的 `Faulted` 与资金的 `RolledBack(SerializationConflict)` 即使以 Ok 返回，也在原终止分支计耗尽。单次 Read Committed 领取不新增重试。

原最多三次尝试与全部错误返回保持不变；确认重跑前的等待改为带抖动退避（窗口 6ms 起、每次翻倍、24ms 封顶，取窗口一半加一半均匀抖动），使同时冲突的事务不再同步重试，尝试次数与重试白名单不变。超时、锁等待失败、连接中断和未知 COMMIT 不扩大自动重试白名单；数据库错误不能证明外部请求未执行，结果未知仍按原命令核对，不自动重发。Final 标签只来自本次事务已读权威快照；取快照前失败保留 unknown，不能据此宣称 Final 零耗尽。实时序号分配点明确失败才标记 realtime_sequence；COMMIT 报告的 SSI 冲突不推测为序号热点。

## 价格历史读路径

`crates/auction-storage/src/database/public/price_history/` 是公开成交价格历史 SQL 的唯一 owner；应用端口为 `PublicPriceHistoryReader`，HTTP 只映射 DTO。可见集合固定为 `a.status = 'settled'`、`l.status = 'sold'`、`l.leader_user_id IS NOT NULL` 且 lot 与场次结算记录同时存在的 lot；游标页按 `l.effective_end_at DESC, a.sequence DESC, l.lot_number, l.id` 取顶部若干行，编号页在同一快照内返回完整总数、最低/最高价与中位价。

迁移 `000084` 只新增普通索引 `lots_sold_history_effective_end_idx`（`(effective_end_at DESC, id)`，`INCLUDE (auction_id, current_price, lot_number)`，谓词 `status = 'sold' AND leader_user_id IS NOT NULL`），登记 `compatible`：它只提供候选入口，不改变可见集合、排序、统计、金额、资格、锁序、审计或事件。

索引只把游标页从“顺序扫描并排序全部已成交 lot”改为候选入口（`perf_price_history_index_and_plans` 在 1 万条成交 lot、统计信息由表 owner 收集的前提下实测：首屏 0.6ms、无索引 29ms）；编号页必须覆盖全部匹配行才能给出总数与中位价，价格区间过滤的搜索键也不是截止时间，两者不受该索引影响。为价格区间再加 `current_price` 前导索引只会增加写入成本，不采用；把装备/买家/卖家连接改写为 `EXISTS` 半连接的方案在带名称或卖家过滤时反而更慢，同样不采用，保留原连接顺序与共享的 `price_history_scope_sql!` 定义，两条分页路径继续使用同一份可见集合条件。

## 竞价日志读路径

`crates/auction-storage/src/database/public/bid_log/` 是 Public 竞价日志 SQL 的唯一 owner；应用端口为 `PublicBidLogReader`，HTTP 只映射 DTO。查询先在子查询内按 `created_at DESC, lot_id DESC, accepted_state_version DESC, fact_index DESC, id DESC` 排序分页，再对本页每条新建代理命令的第 1 条事实聚合同一命令里 `exhausted`/`ranked_below` 的转换，得到代理对代理竞争中落败的授权（出价人与落败时上限）；聚合恒返回一行，多于一份时失败关闭。总数与游标只数出价事实。

迁移 `000109` 只新增部分索引 `bid_proxy_transitions_ranked_below_origin_idx`（`bid_proxy_authorization_transitions (origin_command_id)`，谓词 `transition_kind = 'exhausted' AND reason = 'ranked_below'`），登记 `compatible`：逐行查找由顺序扫描只追加的转换表变为一次索引探测，请求代价只随页大小增长；不改变可见集合、排序、分页、金额、转换写入、锁序、审计或事件。

迁移 `000110`（整体登记 `breaking`，原因是告警闭集扩展）另为履约水位建立活动入口：`settlement_obligation_fulfillments.dormant` 标记从未激活的或有义务（只有买方退款可以是 `contingent`）的履约，部分索引 `settlement_obligation_fulfillments_open_idx`（`settlement_obligation_fulfillments (obligation_id)`，谓词 `execution_state <> 'satisfied' AND NOT dormant`）与 `settlement_obligations_blocked_idx`（`settlement_obligations (id)`，谓词 `business_state = 'blocked'`）。告警扫描与 Admin 看板的履约水位（`crates/auction-storage/src/database/operations/alert/snapshot/reads/fulfillment.rs`）的入口只读这两个索引：活动履约，以及缺少履约行的 `blocked` 义务；入口条件与索引谓词逐字一致，不再联表义务预筛业务状态（分类时按义务状态判定，多收进来的 `contingent` 未终结履约不满足任何计数条件）。已满足的历史与从未激活的或有退款不进入入口，入口规模只随活动集合变化，不随成交 lot 增长。活动集合收成数组后按主键联表，分类只算一次，计数与长期未领取清单读同一份结果。告警读侧口径切换的履约终态配对计数（`crates/auction-storage/src/database/operations/alert/snapshot/disposition.rs`）同样只从 `execution_state = 'failed'` 的活动履约出发、不联表义务，不再扫描全部义务。索引与标记只提供候选入口，不改变计数口径、金额、状态迁移、锁序、审计或事件；入口与全表读法的逐列等价由 `crates/auction-storage/tests/postgres/alert_entry_equivalence.rs` 验证，执行计划基准见 `crates/auction-storage/tests/postgres/alert_plans.rs`。

`dormant` 的维护：结算写入义务时或有义务的履约置真；recovery 确认 `equipment_recovered` 激活买方退款、装备损失把仍是 `contingent` 的退款履约直接收口为 `failed`（线下补偿）时同事务置假。表约束 `settlement_obligation_fulfillments_dormant_check` 只允许标记留在初始 `pending`（无投递、无领取）的行上；延迟约束触发器 `settlement_obligations_dormant_consistent` 与 `settlement_obligation_fulfillments_dormant_consistent`（函数 `validate_settlement_fulfillment_dormant()`）在提交时拒绝“义务已离开 `contingent` 而履约仍带标记”或“带标记的履约不属于 `contingent` 义务”，漏清标记的写入失败关闭，已激活的退款不会从入口与计数中消失。迁移按同一谓词回填既有行（`contingent` 义务的初始 `pending` 履约），只写标记、不改执行状态、状态版本或更新时间。维护成本：未满足履约的领取与延期会改写既有 claim/lease 索引列，属于非 HOT 更新，每次都要同时维护活动入口索引；或有退款在激活前不在索引里，义务在 `blocked` 与 `ready` 之间迁移时同时维护 blocked 入口索引。

迁移 `000087` 只新增四个投递 Admin 检索候选索引，登记 `compatible`：`deliveries_admin_recipient_idx`（`lower(recipient)` 前导）、`deliveries_admin_template_idx`（模板前导，部分索引）、`deliveries_admin_origin_id_idx`（结算来源 `origin_id` 前导，仅两种结算 origin）、`deliveries_admin_category_idx`（不可变函数 `public.delivery_send_category(origin_kind, payload)` 前导）。世界筛选复用 `deliveries_mailbox_sweep_order` 的 `COALESCE(payload_world,'main')` 前导。索引只提供候选入口：筛选语义、计数、排序、分页上限与安全投影仍由 `crates/auction-storage/src/database/delivery/admin/reads.rs` 与应用层校验决定，不改变金额、状态迁移、租约、审计、事件、冻结载荷或发送节奏。

迁移 `000102` 只新增 `operations_alert_webhook_deliveries` 表、`operations_alert_signals.next_webhook_at` 可空列与对应索引，并把新表加入 `auction_runtime` 的读写授权与 `apply_auction_runtime_privileges()` 的恢复授权列表，登记 `compatible`：旧程序不读取新表/新列，原有告警批次与 MoogleMail delivery 状态、冷却、优先级和发送路径不变；webhook 投递自身用唯一 `command_id`、lease/fencing 与 terminal 状态保护。新列初始为 NULL；迁移只把当前活动 signal 的 `next_webhook_at` 填为迁移时间，以便后续启用通道时扫描已有活动告警，不改变已有行的可空语义。

迁移 `000103` 增加 `operations_alert_signals.webhook_generation` 与投递 `signal_generation`，并把 open 投递唯一索引改为 `(fingerprint, signal_generation)`。generation 只在 signal 从 inactive 变为 active 时递增；同一活动周期内的观察不换周期。上一周期遗留的 `manual_reconcile` 保留未知结果与审计，但不再阻断同一 fingerprint 的新事件。旧程序忽略新列，登记 `compatible`。

迁移 `000094` 把 `deliveries.payload` 的三个已证明热键提升为只读生成列，并把上面两个此前以 `payload ->> …` 表达式为列的索引换成列形式：`deliveries_mailbox_sweep_order` 的前导改为 `COALESCE(payload_world,'main')`，`deliveries_admin_template_idx` 的部分谓词改为 `payload_template IS NOT NULL`（NULL 永远不匹配等值筛选，子集语义不变）。`payload` 仍是唯一真相：生成列不能独立写入，`ADD COLUMN … STORED` 在停机门禁下按既有 `payload` 为历史行回填，不 UPDATE 任何既有列。整行证据比较（人工 Sent、装备损失、历史自寄修复）在两侧同时剔除这三列，使升级前写入的冻结快照继续成立。等级登记 `breaking`：新列会出现在整行 JSON 中，单独回退到旧程序会让这些证明失败关闭。

## 履约进度读路径

`crates/auction-storage/src/database/public/fulfillment/` 是 Public 履约进度 SQL 的唯一 owner；应用端口为 `PublicFulfillmentReader`，闭集状态由应用层 `public_fulfillment_view`（`crates/auction-application/src/ports/public/fulfillment/status.rs`）判定，HTTP 只把状态映射为 wire 字符串（契约见[docs/contracts/routes.md#履约进度](routes.md#履约进度)）。存储只取事实，不做任何状态判定。

一次读取在同一 `REPEATABLE READ, READ ONLY` 快照内依次取得：场次与快照读取时刻（`now()`，付款逾期按它判定）、可见 lot 总数、本页 lot 事实、本页 lot 的全部结算义务。可见集合固定为 `auctions.status = 'settled'`，可见性与竞价日志相同（`JOIN public.worlds AS w ON w.id = a.world_id AND (w.enabled OR a.status = 'settled')`），只含 `lots.status IN ('sold', 'unsold')`，撤拍 lot 不出现；排序 `lots.lot_number, lots.id`；lot 代码筛选与竞价日志共用 `public_lot_code_sql!`（`crates/auction-storage/src/database/public/lot_code.rs`），total 与本页复用同一条件。

本页事实只选判定与展示需要的列：`lots`、`equipment`、`auction_submissions.seller`（卖家名）、`users.username`（买家当前用户名）、`lot_settlements.end_price`（缺行即无法判定）、`settlement_equipment_losses` 是否存在、`settlement_recoveries` 的阶段、撤销结论、付款期限、COD 退回计数与冻结上限、阻断码（只作判定输入），以及人工对账投递与重挂目标是否存在；义务按 `(auction_id, lot_id, obligation_kind)` 唯一键读取 `settlement_obligations.business_state`、履约 `execution_state` 与关联投递 `status` 原值。不读取投递、履约、命令与邮件标识、失败码、证明与资金字段，也不连接代理授权表。未知原值由应用层让整页失败关闭。

只读页面不新增迁移：lot 读取可利用 `lots_auction_status_idx`，义务读取可利用 `(auction_id, lot_id, obligation_kind)` 唯一约束索引，其余连接都按主键或唯一键（未做生产规模的 EXPLAIN）；运行账号对 public schema 已有 SELECT（迁移 `000081`）。

## 结算退件与偿付读路径

偿付分类查询（`crates/auction-storage/src/database/operations/asset_reconciliation/queries.rs` 的 `SOLVENCY_WORLD`）与 Admin 退件列表的总数和当前页（`crates/auction-storage/src/database/settlement/returns/reads.rs`）不新增索引。依据是 `--ignored` 基准 `perf_settlement_return_solvency_and_list_plans`（`crates/auction-storage/tests/postgres/settlement_returns/plans.rs`，经 `test-db` 出口读取生产 SQL 原文）：在 1 万条成交 lot 的合成历史上补齐义务 3.5 万、投递约 5.6 万、入站邮件约 5 万、退件案件 2,200（未结案 592）、领回 1,068 与恢复 200，统计信息由表 owner 收集，每条查询同时测自定义计划与强制通用计划（sqlx 复用预备语句后可能切换到通用计划）。本机实测：

- 偿付（main）约 91ms、2.8 万块缓冲。主体是对全部现金义务的扫描与恢复收口子计划；退件新增的案件关联按 `settlement_return_cases_delivery_once`、领回按主键逐行探测，只随未满足的现金义务增长（本语料约 7 千块、10ms）。`balance_before_take` 每次查询只执行一次：稳态（余额观察晚于全部领回证明）只顺序读领回表（27 块、0.15ms）；领回证明晚于余额观察的窗口内另顺序读一次履约表（约 500 块、5ms）。为 `proven_at` 加 `credits > 0` 部分索引只把稳态的 27 块降为 4 块；比较值是运行期参数，规划器按默认选择率估计，窗口内的连接方式不变，因此不采用。
- Admin 列表默认首页（只看未结案）4ms，全部案件首页 2ms，第 41 页（偏移 2000）51ms，总数 3–11ms；通用计划退化为“扫描案件 + 主键探测 + top-N 排序”，最慢 29ms。排序键在入站邮件上，案件表的索引提供不了这个顺序；代价只随案件数增长，而案件数受退件邮件数约束。

## 并发形状与唤醒

- **序号热点**：竞价事件不再在出价事务内递增共享的 `realtime_streams` 行，而是与事实同事务写入待定事件（`stream_sequence` 为 NULL），提交后按 `(created_at, state_version, origin_fact_index, event_id)` 补号。连续性、可见性与回放契约由[docs/contracts/realtime.md](realtime.md)拥有。
- **投递唤醒**：迁移 `000093` 删除 `delivery_ready_after_insert` 触发器与 `notify_delivery_ready`，改由完成投递插入的进程在提交后单独调用 `signal_delivery_ready()`。提交不再持有 NOTIFY 全局锁；通知失败或进程在发送前崩溃由 Worker 轮询兜底，通知仍只表示“已有提交的待发送投递”。
- **读与出价共享连接池**：匿名读与出价共用物理池，读并发必须受限，否则价格历史等扫描会拖慢出价事务；匿名读限流、并发上限与连接分档的取值由[ops/config/README.md#public--admin](../../ops/config/README.md#public--admin)与[ops/config/README.md#数据库连接分档](../../ops/config/README.md#数据库连接分档)决定。

设计比较用的 `--ignored` 性能测试保留在 `auction-storage`（`cargo test --locked -p auction-storage --features test-db --test postgres -- --ignored perf`），默认门禁不运行；其结果是合成语料上的对照测量，不是生产基线。

### 跨 lot 的 Serializable 误报

出价事务的真实形状（命令账本 → 锁内快照 → 资格 → 竞价事实 → 实时事件 → lot 更新 → 审计）在 Final 阶段并发出价时仍会被 40001 中止。逐语句隔离测量表明，主导项不是追加表，而是同一 `lots` 页上互不相交的行更新：每笔更新前都要读自己那一行，页级谓词锁与同页写入形成双向 rw 反依赖；场次通常只有数行到数十行，必然同页，`vacuum`、索引与锁序都不改变这一点。旧实现的 `enforce_bid_fact_sequence()` 范围扫描与命令账本的锁定未命中会额外叠加同类谓词锁。

迁移 `000090` 因此把事实连续性计数提升为 `auction_commands.last_bid_fact_index`（触发器只读写本事务自己的命令行，连续性仍由数据库强制），并让 lot 创建事务直接写入 `lot_watch_leadership`；命令账本改为非锁定读取 + INSERT 仲裁，只有并发同 ID 已提交时才锁定读取并要求调用方按账本结果重放。

剩余的多表重叠来自被超提醒与自动标记：出价事务内写 `lot_watches`、`lot_watch_leadership`、`lot_watch_notifications`/`lot_watch_pm_deliveries` 与 `deliveries`，并触发 `notify_delivery_ready`。迁移 `000092` 改为持久化提交后 outbox：

- 出价 Serializable 事务只向 `lot_watch_events` 追加一条身份确定的事件（`bid_accepted` 或 `proxy_created`），不读标记、不写领先周期、不插入投递；`bids`、实时事件、lot 最终状态、命令账本与命令/竞价审计仍与出价同事务提交。
- 提交成功后，同一进程立即用独立 READ COMMITTED 事务处理本次事件；失败只记录告警，事件仍持久待处理。Worker 的 Auction 循环按 `batch_limit` 扫描并处理未完成事件。
- 同一 lot 的竞价事件按 `state_version` 顺序领取：更早未完成（含崩溃遗留的过期租约）时，后续事件不可领取；领取用租约 + `FOR UPDATE SKIP LOCKED`，处理事务与 `done` 标记同一事务提交，因此崩溃只会重试。提醒身份仍是 `(lot, user, leadership_cycle)`，重复应用受既有唯一约束与领先周期判定保护，不会产生第二条提醒。
- 迁移 `000093` 删除 `delivery_ready_after_insert` 触发器：投递入队事务不再在同事务内 `pg_notify`，因此提交不持有 NOTIFY 全局锁；处理事务提交且本轮确实入队了 `lot_watch` 投递时，由处理进程单独调用 `public.signal_delivery_ready()` 发送空载荷通知。通知失败只记录告警，Worker 轮询仍会领取；崩溃发生在提交后、通知前同样由轮询兜底，唤醒不会造成重复领取（claim 仍使用租约与 `FOR UPDATE SKIP LOCKED`）。
- 自动标记也只能由提交后处理推进，并以事件 `occurred_at` 栅栏比较 `lot_watches.updated_at`：事件之后用户显式取消或重新设置标记时保留用户意图，不推进版本、不补审计；出价/建代理的 Serializable 事务仍不读 `lot_watches`。
- 与旧实现的语义差异只有时间、读取时点与该栅栏：标记/提醒在提交后应用，目标渠道、收件人与截止判断读取提交后的最新事实；正文使用处理进程的公开站点配置（Worker 配置了 origin，Public API 进程未配置时与旧实现相同地省略链接）。崩溃或长期停机时提醒延迟，不会丢失。

- 顺序屏障不跳过持续失败的事件。未完成的 `bid_accepted` 事件发生超过 15 分钟或处理次数达到 10 时计为停滞，与非结算通知投递失败合并进 `notification_delivery_failed` 告警（计数相加、年龄取最久），不新增告警种类。

回归测试 `postgres_lot_watch_outbox_round_trip_is_exactly_once` 与 `postgres_lot_watch_outbox_reclaims_lease_and_preserves_state_version_order` 覆盖事件恰好一次、重复处理不重复提醒、过期租约回收与同 lot 顺序屏障；`postgres_final_cross_lot_bids_do_not_exhaust_serializable_retries`（`--ignored`）是跨 lot 出价的演练入口。

在不改变隔离级别的前提下，读/写删减、推迟写入、锁序调整与索引/触发器调整都无法消除这部分残余——它是 PostgreSQL SSI 的页级谓词锁误报，而竞价事务必须更新 lot 行并在事务内写入事实、审计与事件。因此采用“进入 Serializable 前按场次排队”：保留 Serializable 与全部行锁，只把同一场次的重叠写入退化为串行（不采用 Read Committed，也不接受 Final 阶段耗尽）。

### 按场次写队列（竞价 / 生命周期 / Admin）

队列覆盖**所有会写 `lots`/`auctions` 的场次级命令**，它们必须落到同一把按场次的门：

| 入口 | 命令 | 排队键 |
| --- | --- | --- |
| `TransactionRunner::run_in_auction_lot_queue(lot_id, …)` | 普通出价、创建/降低代理、Worker 慢速代理执行、Admin draft lot 修改 | lot → `lots.auction_id`（一次只读解析，结果缓存） |
| `TransactionRunner::run_in_auction_queue(auction_id, …)` | 生命周期迁移（预览/开拍/取消/最终阶段/提前结算）、Admin 排期修改 | 场次 ID |

其余路径继续用不带队列的 `run`（World 启停、规则发布、Admin 创建新场次——新建场次在提交前无人可见，无需排队）。实现在[crates/auction-storage/src/database/auction/competition/bid_queue](../../crates/auction-storage/src/database/auction/competition/bid_queue)，只改变并发形状：

- **进程内**：按拍卖 ID 的异步互斥量。同一实例的重叠命令在这里排队，等待期间不取连接、不开事务。
- **跨实例**：PostgreSQL 会话级 advisory lock（键 `hashtextextended('auction_bid_queue:' || auction_id, 0)`）。文本前缀是**跨版本稳定**的常量：改名会让滚动重启期间的新旧进程用不同锁键，混跑时失去互斥。等待方每次 `pg_try_advisory_lock` 前临时取一条队列专用连接，失败立即归还并退避（2ms 起，上限 25ms），因此等待期间不占连接。
- **为什么不是 `pg_advisory_xact_lock`**：Serializable 的快照在 `BEGIN` 之后第一条语句取得；先等锁再读取会用到早于持锁方提交的快照，SSI 仍以 40001 中止。会话锁必须在 `BEGIN` 之前取得。
- **不变的部分**：隔离级别、`FOR SHARE OF world/auction` 与 `FOR UPDATE OF l`、`auction_commands` 幂等仲裁、事实/实时事件/审计的同事务写入、提交后补号与 `lot_watch_events` 处理顺序全部不变。lot 行锁仍是唯一的价格串行化依据；队列只保证同一场次不会有两个写事务同时处于 SSI 冲突窗口。
- **取得顺序与死锁**：命令只在进入事务**之前**取得**一把**场次门（进程内 → 跨实例会话锁），取得后不再申请第二把场次门；跨场次写入（如开拍/取消创建后继场次）在同一事务内完成，后继场次在提交前不存在、也无人能对它排队。因此不存在“持 A 门等 B 门”与反向形成的环：竞价队列与生命周期/Admin 写入之间只有先后，没有交叉等待。世界行的 `FOR UPDATE`（生命周期）与 `FOR SHARE`（竞价）仍按 world → auction → lot 的既有顺序取得。
- **连接配额**：队列凭证的连接取自独立信号量，不占普通业务配额——持锁连接随后还要申请事务连接，共用同一配额会互相等待。上限为物理池扣除长驻 owner 与 readiness 保留位后容量的 1/4（至少 1、至多 4），且不超过保留位数；这部分从普通业务配额中划出，保留位在两类连接同时打满时仍空着（默认档 16 物理：Public 队列 2、普通 12，Admin 队列 1、普通 14，Worker 队列 3、普通 9）。扣除后只剩 1 个时两类配额各为 1，超出的一条由 acquire 时限收口。
- **释放**：正常路径 `release()` 先 `pg_advisory_unlock` 并校验返回 true，再把连接归还池；取消、panic 与解锁失败一律关闭该会话（会话结束即释放全部会话锁），绝不把可能仍持锁的连接放回池中。进程内凭证与场次互斥量条目在同一时刻回收。
- **预算与错误**：进程内等待与跨实例等待共用一个 5 秒截止时间；用尽返回 `CompetitionTransactionError::QueueWaitTimeout`，HTTP 映射为既有的 `temporarily_unavailable`（503），不进入 `serialization_conflict` 重试。命令账本此时没有任何写入，客户端可用同一 `command_id` 原样重试。
- **观测**：`auction_bid_queue_wait_seconds{stage}`（`in_process`/`cross_instance`）与 `auction_bid_queue_requests_total{outcome}`（`acquired`/`timed_out`/`canceled`/`failed`）。

排队的代价是确定性的排队延迟，量级约为“(同场并发 − 1) × 单笔事务耗时”，随同场并发线性增长；排队预算固定 5 秒，等待不消耗数据库资源。若 Final 阶段 p99 超出 SLO，先用 SLI 快照采样确认是同场串行导致，再考虑按 lot 拆分队列或调整预算，而不是放宽隔离级别。

回归测试（`mise run test-db` 覆盖下列全部条目）：

- `postgres_bid_queue_serializes_cross_lot_across_instances`：两个独立连接池模拟两个 Public 实例，一个实例持锁时另一个实例的跨 lot 出价必须等待，放行后两笔都成功且会话锁归零。
- `postgres_bid_queue_releases_after_rejected_command`：事务内被领域规则拒绝后锁归零，同场次随后仍能出价。
- `postgres_bid_queue_releases_when_command_is_canceled`：命令被取消后会话锁归零（或随会话关闭回收），同场次随后仍能出价。
- `postgres_auction_queue_serializes_lifecycle_against_final_bids`：`live` 场次的最终阶段迁移与 4 路 Final 并发出价全部成功，场次提交为 `final`、每个 lot 恰一条事实、死锁计数与队列凭证归零。
- `postgres_admin_lot_queue_serializes_same_auction_and_leaves_others_free`：同一 draft 场次两个 lot 的 Admin 修改互相等待（场次级而不是 lot 级），同瞬间另一世界的 Admin 修改必须立即完成。
- `postgres_auction_queue_releases_lifecycle_when_canceled`：生命周期任务被取消后会话锁归零，同场次随后仍能提交迁移。
- `postgres_admin_lot_queue_shares_auction_key_with_bids`：出价持门期间同场次 Admin 修改不得进入事务；门释放后按状态/版本门禁失败（不是继续等待）。

仍未覆盖：Admin 装备录入（`admin_auction_intake_item`）按 **世界** 的 intake target 解析场次，应用层拿到的是 world-scoped 聚合 ID，需要新增 world → auction 的排队入口后才能纳入；结算 owner（`SettlementTransactionRunner`）、恢复 relist 与调度 claim 仍按各自的租约/fencing 与行锁保护，不进本队列；提交侧 `pg_notify` 串行；队列预算与退避没有做成配置项。

## SLI 只读查询

`crates/auction-storage/src/database/operations/sli/` 是 SLI 只读 SQL 的唯一 owner。应用端口 `SliSnapshotReader` 只传递数值和快照时间，不暴露 SQL、业务 ID 或正文。Worker 任务与业务循环分离；`/metrics` 不读取数据库。迁移 `000077` 只新增历史 SLI 的五个全局时间候选索引，不修改业务隔离、锁序、账本、审计、事件或外写规则；索引存在不等于派生查询已实现。

`TrackedPool::try_acquire` 只尝试现有空闲连接，不等待或扩池，保留原池占用观测。每轮串行至多一个连接；新建只读 Repeatable Read 事务，无 FOR UPDATE。局部 `statement_timeout=1000ms`、`lock_timeout=100ms`，不改数据库连接档位。包含 BEGIN、全部读取和确认回滚的总预算两秒；成功回滚后才发布完整快照。错误、超时或候选超限时丢弃该连接并保留旧指标，不触发业务重试或 readiness。任务取消沿用 SQLx 事务取消清理，不补写业务或审计事实。

已实施的候选路径：

- `capacity::read` 用迁移 033 的 `realtime_events_created_at_idx` 按七天时间范围及 `created_at`/`event_id` 倒序取候选。在 kind/replay 过滤之前限制至 10001 行；超过 10000 则整轮 limited。用主键关联 bid、`auction_commands`、lot、auction；LATERAL/LIMIT 保留点查边界。按 `command_id` 去重，只返回 main/isekai 与三类已接受 Final 命令的数值。
- `pending::read` 用迁移 001 的 `lots_due_slow_idx`，按 `slow_due_at`/id 取当前到期 live lot，再按 auction 主键查世界，同样使用 10001 行哨兵。当前积压包含过期未清除字段，不能证明历史世代都已执行。

成本边界来自索引前缀、候选上限、主键关联和总时间预算；上述计划未经线上 EXPLAIN 验证，不能据此声称线上计划或耗时。

历史耗时与提醒余量的候选入口由迁移 `000077` 提供：

- `inbound_mail_sli_received_at_idx`：全局入站时间窗口；现有轮询索引需要已知 `mailbox_key`。
- `deliveries_sli_succeeded_completed_at_idx`：全部成功投递的完成时间；领取/lease 部分索引不覆盖历史完成记录。
- `lot_watch_pm_sli_succeeded_completed_at_idx`：已成功 PM 的完成时间，包括后来失效的通知。
- `auction_settlements_sli_settled_at_idx`：全局场次结算窗口。
- `audit_records_sli_slow_proxy_tick_idx`：固定 `lot.slow_proxy_tick` 的全部历史审计。

这些索引是八项只读窗口的候选入口；查询先按成功完成时间 MATERIALIZED LIMIT 10001，再做类型/关联分类；结算的支付义务扇出另有 10001 哨兵，任一溢出整轮不可评估。首/末封付款集合只含 COD 与 carrier 付款义务；`winner_equipment_handoff` 是付款后的 isekai 装备交付，不是付款邮件，不进入该集合；`bot_internal_v1` 内部满足的义务同样不要求邮件。所有 Send 样本（注册、拒收、结算付款、payout、MM 提醒）统一用 `delivery_has_frozen_sent_proof`；候选先保留在完成窗口内，缺强证明的投递不进入分位，结算按场次、outbid 按提醒、payout 按货款发送分别累计 unknown。当前所有 flow 的 incomplete 覆盖尚未实现（`auction_sli_window_incomplete_available=0`），不发布 incomplete/oldest；待各 flow 的完整未完成候选查询落地后再启用，不能返回缩窗计数或伪零。成功样本按终点落入七天窗口；`auction_sli_window_*` 发布样本数和 p50/p95/p99，提醒另发布 `auction_sli_outbid_*` 的 p01/p05 与非正余量。没有样本时不生成分位序列，`unknown`/`incomplete` 不能当作零延迟；坏 metadata 或无法归属的候选使整轮失败关闭。不以全表扫描加超时、当前任务集或任意截断代替完整历史窗口。完整逐项状态、起终点、单位及指标见[crates/auction-observability/README.md#sli-与容量基线](../../crates/auction-observability/README.md#sli-与容量基线)。
