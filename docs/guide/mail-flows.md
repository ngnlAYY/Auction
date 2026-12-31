# MoogleMail 邮件流程

[docs/README.md](../README.md) · [docs/business-rules.md](../business-rules.md) · [docs/guide/settlement.md](settlement.md) · [crates/auction-integrations/README.md](../../crates/auction-integrations/README.md)

Bot 通过 HentaiVerse 的 MoogleMail 与玩家交互：玩家寄来投稿、注册与换绑请求，Bot 寄出登录 key、回执、结算邮件与提醒。所有入站邮件都经持久化游标逐封处理；所有出站邮件都经 outbox 投递，结果不确定时转人工对账而不是重发。

## 收件轮询

- Worker 为每个启用的世界维护一个邮箱（`mailbox_key`，如 `mooglemail:main`），按 cron 计划（默认每 5 分钟，带抖动）读取收件箱，领取邮箱租约后逐封处理并推进持久游标。
- 默认收件与邮箱维护独立运行；两个世界同时启用时按世界平移日程。Admin 手动触发立即唤醒收件，不受相位影响，也不带动独立维护；配置与旧路径回退见[ops/config/README.md#mooglemail-收件与维护](../../ops/config/README.md#mooglemail-收件与维护)。
- 发件人白名单（`sender_allowlist`）按详情中的完整名称、不区分大小写核验，不能用列表截断名称提前授权。名单为空且未显式关闭（`sender_allowlist_disabled = true`）时拒绝拉取；名单非空时会读取详情后再核验，名单外邮件保留在待读队列中，游标不越过它。生产环境应配置白名单或明确关闭。
- 每封邮件以“邮箱 + 远端邮件 ID”记入 `inbound_mail`，重复读取不会重复处理；已持久接受的投稿在重试时恢复原决定，不因远端页面变化或重试时跨越赛季边界改判。
- 游标是最后一封完成邮件的 ID，普通窗口只收 ID 大于游标的列表行，提交时游标只前进、不回退。邮件 ID 不随到达时间单调，所以 ID 不大于游标的未读行只要还没有入站事实，也进入窗口并排在最前处理，完成它们时游标保持不变（寄售事务推进待读前缀时同样只前进）。这样的行分两类：
  - 玩家来信：线上有来信到达时 ID 已远小于游标（比早它数周到达的邮件还小）。发件人不是系统 `MoogleMail` 的行一律放行，照常按主题路由处理；只按游标取舍会让它永久留在未读列表里，不处理也不告警。
  - 系统退件：MoogleMail 退回邮件时沿用原邮件的 ID、只刷新列表时间，原邮件寄出后只要处理过更新的来信，退件的 ID 就不大于游标。发件人为 `MoogleMail`、主题是 `[RTS] ` 加结算主题基名的行（列表主题按 35 字节截断，不解析义务 ID）放行；寄售收件门控打开时，主题以 `[RTS] Consignment ` 开头的寄售退件同样放行，由寄售候选路径落定。其余系统发件人的行不放行：门控关闭时寄售退件没有 owner（旧路径会把带资产的未知系统退件判为不安全处置并停住整个收件），留到门控打开后处理。

  是否处理过以入站事实为准（旧信查 `inbound_mail`，寄售候选查同一世界的首次决定 `mail_initial_decisions`），查询失败整页失败关闭；人工跳过的邮件已有 rejected 入站事实，不会再被选中。完整枚举（启动后首轮、每日校验、前缀锚点缺失时）覆盖整个收件箱，前缀扫描只看到游标行为止。
- Admin 可在“仪表盘”或“收件审核”页暂停/恢复某个邮箱，或立即触发一次轮询（经 Worker control）。启用自动排期时，轮次进入预览后从计划开拍前 2 小时起暂停对应世界，实际开拍后恢复；取消或错过已预览的轮次也会解除排期暂停。参与赛季早鸟期的世界还可能受赛季前暂停控制，完整时序见[docs/business-rules.md#赛季早鸟期auctionscheduleearly_bird](../business-rules.md#赛季早鸟期auctionscheduleearly_bird)。暂停只控制轮询，不能替代下述事务内的收件门禁。

## 主题路由

主题按 ASCII 不区分大小写匹配，不裁剪首尾空白；首尾带空白（含全角空格、NBSP）的主题不会被认成业务命令，而是按[无法映射的来信](#无法映射的来信)单封隔离：

| 主题 | 处理 |
| --- | --- |
| `auction` | 拍卖投稿 |
| `consign` | 寄售整封寄件，见[寄售寄件来信](#寄售寄件来信) |
| `register` | 注册或找回登录 key |
| `rebind` | 改名后换绑账号 |
| `rekey` | 轮换登录 key 并注销全部会话 |
| 发件人恰为系统 `MoogleMail`，主题为 `[RTS] ` + `auction equipment delivery [<UUID>]`、`auction payment request [<UUID>]`、`auction seller payout [<UUID>]` 或 `auction buyer refund [<UUID>]` | 结算邮件被退回（退件），见[结算退件](#结算退件) |
| 其他（含无前缀的结算主题与玩家自拟的 `[RTS] …` 主题） | 不含附件/Credits/COD：归档；含资产（包括道具、材料与 Hath）：整封退回并回信说明（`unknown_assets_rejected`） |

主题留空时游戏会把它自动填成附件名（多件时为“首件名称 and N item(s)”），这样的来信同样不是 `auction` 主题，按“其他”处理。说明信提示投稿主题必须写 `auction`，计入发件人的说明信上限；发件人是系统 `MoogleMail` 时只退回、不回信。

### 无法映射的来信

非寄售形状的玩家来信，若主题为空、主题首尾带空白、正文超过 64 KiB，或主题、正文含控制字符，不执行任何业务命令，也不退回：只写一条 `decision_code=mail_envelope_unmappable` 的 rejected 入站事实（不含发件人、主题与正文）并推进游标，不挡住后续来信。附件仍留在游戏邮箱，须人工在游戏内处置。列表主题中的控制字符只换成可见替换符，业务以详情原文为准。

系统发件人 `MoogleMail` 的同样来信可能是结算退件，不隔离，仍整页失败关闭；页面结构漂移同样如此。

寄售候选开启时，寄售形状的来信（主题 `consign` 等）若其他内容均合规、只有正文超过 64 KiB（不超过解析器的 8 MiB 上限），目前仍会让整页失败并停住该世界收件，不在上述隔离范围内，[人工跳过](#人工跳过单封邮件)也不适用于它；游戏是否接受这么长的正文未经证实。

## 拍卖投稿

玩家把要寄售的装备作为附件，主题写 `auction`，发给 Bot 所在世界的账号。

1. 邮件附带 Credits、COD，或道具、材料、Hath 等装备以外的附件 → 整封退回并回信说明（`auction_assets_rejected`）。其他附件只认道具悬停钩子（`common.show_itemc_box` 与 `common.show_itemr_box`，后者用于材料、战利品与护符）、`<数量>x <名称>` 与 `<数量> Hath` 三种形态（没有真实收件详情样本，按撰写页与装备、Credits 条目的布局推断）；认不出的条目仍按页面结构变化失败关闭，不退回也不推进游标。
2. 没有附件 → 回信提示（`auction_no_attachments`）。
3. 解析正文中的起拍价指令（见下）。指令有误 → 整封退回。
4. 逐件读取装备详情，校验身份与来源采集时间，再按过滤规则检查：
   - 必须可交易（`tradeable_required`）；
   - 品质在接收列表内（默认 Legendary、Peerless；早鸟窗口内使用早鸟品质列表）；
   - 启用过滤时检查前缀、后缀、分类、类型与等级范围。

   任一件不合格 → **整封**退回，并回信说明原因（`auction_equipment_rejected`）。装备页面暂时读不到等非确定错误不会退回，而是留待重试；Bot 角色正在战斗（返回战斗页）、远端限流或返回 403 同样只算暂时读不到（403 持续不恢复时会一直重试并停住该世界收件，出口见[人工跳过单封邮件](#人工跳过单封邮件)）；404 仍按装备无效退回。外部装备 ID 已登记时，同时满足下列条件才复用旧 `equipment_id` 创建新 lot，否则按确定性冲突整封退回，原因码 `auction_equipment_conflict`：

   - 装备 key 指纹、名称与分类与登记一致。属性不参与比较：装备升级、重铸或来源页面换了写法都不影响再投，新 lot 另存本次读到的属性，以前场次显示不变；
   - 最近一个 lot 已经走完，且装备最后由 Bot 寄给来信人、并有 Sent 页的领取证明：成交并已结算、交付给赢家；流拍并已结算、退回给原卖家；撤拍，或成交撤销（如买家违约）后，退回给原卖家。寄出后尚未领取或尚未核对到领取、由内部履约或人工登记收口的都不算。来信人按名称核对：赢家取本站账号的当前名称，原卖家取寄退时冻结的收件名，所以原卖家在退回之后改名，用新名称再投会被退回；
   - 接收投稿的场次里还没有这一件（撤回的也算有过，须等下一场）。

   说明信写明是哪一件（装备名与外部编号）：登记冲突逐件查完整封后一次列全，超过 20 件只写剩余件数；其他原因只列第一件不合格的，并写明检查在此停止。清单随说明信冻结，重放沿用。
5. 全部通过 → 在一个事务内把装备加入该世界当前接收投稿的场次（Draft 或 Preview），保存加密的装备 key，然后投递一个“收取附件”操作把装备收入 Bot 账号，并按整封投稿合并寄出投稿接收回执（`auction_submission_receipt`：场次、每个 lot 的代码、装备名与起拍价）。若场次在回执发送前已开拍，回执在 sending 围栏前退役，不补寄旧场次回执。若锁后数据库当前时间或邮件原始 `received_at` 早于该场次冻结的最早收件时刻（新赛季开始），事务拒收 → **整封**退回并回信说明（`auction_equipment_rejected`，原因 `season_intake_closed`），不收取附件。因此旧赛季来信即使延迟到新赛季处理仍被拒绝；关闭赛季前轮询暂停也不绕过此门禁。事务锁内发件账号处于黑名单（原因 `seller_blacklisted`），或该世界当前没有接收投稿的场次（如唯一的 Draft 已取消且没有后继，原因 `auction_intake_unavailable`），同样**整封**退回并回信说明。退回意图先于收件批次落库：批次未提交而重放时沿用说明信已冻结的原因，不因黑名单解除或新场次出现而改判为接受。已持久接受的投稿按上文重放原决定。

被拒绝的装备读取会留下加密诊断证据（默认保留 7 天），可用 `auction-cli mail export-evidence` 导出。诊断归档优先使用独立的 `mail_diagnostics_data_key` 域；未配置时沿用 `credential_data_key`、再退回 `equipment_data_key`。归档头部记录写入域与 key ID，导出按头部选择同域密钥环，因此轮换期间保留的旧 key 也能解密历史证据；见[ops/keys/README.md](../../ops/keys/README.md)。

### 起拍价指令

未写指令时，每件使用邮件默认起拍价（默认 50,000 Credits，`[worker.mooglemail] start_price`）。正文首行是 `start` 加一个无法识别的值、后面另有说明行时仍按默认价接受，投稿接收回执会写明没有识别到起拍价以及正确写法。

| 写法 | 含义 |
| --- | --- |
| `start 200k` | 单独成行：本封所有装备起拍价 200,000 |
| `https://hentaiverse.org/equip/<ID>/<KEY> start 1.5m` | 逐件指定：链接中的装备 ID 与 key 必须与附件一致 |

- 金额可写纯数字、`k`（千）或 `m`（百万）后缀，后缀形式允许小数（如 `1.5m`），也允许千位逗号（`1,500,000`）；结果必须为正整数。
- 逐件指令可以夹在说明文字中、可跨行；`#` 开头（或空白后的 `#`）是注释。统一指令与逐件指令不能混用，同一件不能重复指定，链接对应的装备必须在附件中。
- 统一指令前后可保留普通说明、网页复制的 Attachment 清单与分隔线；这些内容不会计入指令字段。但重复、混合或畸形的明确 `start` 仍会整封拒绝，例如 `start:200k`、`start=200k`。未逐件指定的附件保留默认价。正文中的链接 key 只用于与附件对照，装备身份以页面脚本给出的 key 为准；抄错或重复的链接不会阻塞收件，而是按指令错误整封退回。

## 寄售寄件来信

寄售卖家先在本人寄件指引页签发预约码 `C1-<43 字符 base64url>`，再给 Bot 发主题 `consign` 的邮件，正文只逐行写预约码。预约码只在本人页面内存中出现，不写回执、审计或日志；对方转发、复制或泄露预约码都可能被他人使用。每封最多 20 件、2048 字节，不接受自由文本、空行或重复码；发件人游戏名必须与预约的登记卖家一致。正文不合规或预约码与附件对应的预约不一一对应时整封退回（不能原样退回则隔离），规则见[寄售市场的业务规则](../business-rules.md#寄售市场)。

寄售候选在既有拍卖路由全部无法归属后才进入寄售自己的事务；候选门控、旧批次提交与游标推进顺序见[docs/architecture.md#寄售来信](../architecture.md#寄售来信)。

1. **读取与首次决定**：寄售事务写认证观察、原信键 K、安全派生事实与首决。首决为 `accepted`、`return_decided`、`archived_empty` 或 `quarantined`，每封原信只写一次；已持久接受的重试恢复原决定，不因远端页面变化改判。整封接受、退回与空信的判定以[寄售市场的业务规则](../business-rules.md#寄售市场)为准；验证器已签收，在世界邮件就绪且已配置处置证明签名密钥时直接进入 Take/Return 处置（缺签名密钥或证据不足时记 `take_unproven`/`return_unproven` 隔离），现状见[Worker 装配](../../apps/auction-worker/README.md#寄售市场)。
2. **隔离与重检**：无法安全证明身份、资产数量、编号、别名、附件或回执形状的邮件进入隔离，保留原观察、责任、重读键与零资产外写。首次隔离同事务追加系统 `recheck_quarantine` 命令与 queued 重检工作；重检只读原信，状态为 `queued`/`leased`/`done`/`cancelled`。解除时转为接受、退回、归档，或交还原 owner；没有强制解除入口。解除为接受同样要求预约码匹配；正文只在首次读取时解析，重检不改写首次结论。附件名称、原文 EID、发件人或收件人文本、清单项数（超过 200 项）无法被观察表存储时，解析层按“未判附件”或“字段读不出”记录并进入隔离，不会阻塞收件。清单摘要的口径：存不下的附件名称与原文 EID 仍按原文计入；存不下的发件人、收件人按空文本计入，原文不进入摘要；超过 200 项时摘要只含上报的附件数量与前 200 项。这些隔离目前没有“人工结案”出口，附件留在游戏邮箱，由维护者在游戏内人工处理（是否新增结案状态留给维护者决定）。读不出收件人的来信同样只会被隔离，Admin 以“退回”解除会被拒绝为 `evidence_unproven`；重检每次重读都因认证身份无法与已存观察对应而被拒绝，不追加观察，也得不到已完成的重检（重检保持待处理并按退避继续重读），因此不能经 Admin 解除，这类来信同样由维护者在游戏内人工处理。上述降级是翻转寄售收件门控前的必备条件。游戏站点能否构造这类输入、每封邮件附件数的真实上限均未证实。
3. **交还旧 owner**：退款、货款、流拍或撤拍退回交回原拍卖退件案件，恢复记录的付款或交付退件交回原恢复流程；零资产动作、兼容 `inbound_mail` 补写与两支的判定见[docs/guide/settlement.md#隔离邮件交还原-owner](settlement.md#隔离邮件交还原-owner)。
4. **外写起写一次与人工核对**：Take/Return 走专用投递，通用投递路径按 `consignment_disposition` 来源排除，不会领取或重发。每个处置工作最多取得一次持久起写许可；领取或退回只有在原信身份、资产与回执逐项匹配且签名验证通过时才记为 `take_proven`/`return_proven`。进入远端写入后结果未知时转人工核对，只由原证据会话里的观察或既有系统证明收口，不自动重发，也不接受操作者声明。未就绪或证明不足的整封在第 1 步即隔离，不授处分权。Take/Return 在准备阶段与 POST 之前各重读一次原信，按收件观察持久的主题摘要（详情页完整主题的 SHA-256，精确到字节，不做大小写或空白归一）、正文摘要与完整清单逐项比对，任何一项不同即不外写；主题是 `consign` 大小写变体（如 `Consign`）的寄件原信按其原主题处置。Take 的原信带 COD（或 COD 读不出）时不领取，系统退件（发件人 `MoogleMail`）不执行 Return，两者都在 POST 之前拒绝：普通处置转人工核对（原因 `action_unavailable`）。普通处置在准备阶段读不到完整页面（协议漂移、响应超限）时与会话、限流、账号忙等暂时性失败一样未起写，按普通退避重试，不转人工。退件接管的 Take 在写前准备失败时按“结论从哪里来”分三路，重领时刻都持久在投递上：会话、限流、账号忙等暂时性失败按普通退避重试（5 秒起翻倍、封顶 300 秒）；没读到可判定的页面（协议漂移、页面的世界声明读不出、动作区或清单解析不出、身份证据没证明出来、读取超时；仍有附件却不可领取、带清单外资产的退件也被动作区解析拒绝，归在这一类）按长退避重试（15 分钟起翻倍、封顶 6 小时），永不自动终局；页面读得出来并给出否定结论（清单确实变了——含附件已被领走、收件人不是 Bot、COD 不为 0）才转人工核对，此后不再领取。含 Credits 附件的原信清单不可冻结，对它决定的 Return 在写前重读时恒为清单不符并转人工核对，资产留在 Bot 收件箱（遗留问题）。寄售系统退件沿用原邮件的 MID、COD 为 0：收件轮询的首次决定一律隔离（`suspected_system_rts`），装备腿的退件可经 Admin 解除隔离为接管——接管在锁内按持久事实复判“同一 MID、逐项来源证明、退回清单期望”，成立才建立冻结 COD 为 0 的 Take 工作，系统退件不能解除为退回或接受（按证据未证明拒绝，隔离不变）；领回证明成立后，消费事务把 Take 投递由 `claimed` 记为 `succeeded` 并清空租约，消费被拒（如 position 已不在 `in_transit`）时整笔回滚、投递仍停在 `claimed`；现金腿的退件仍只隔离，由运营在游戏内人工处理，见[寄售市场的停用与恢复](../../ops/README.md#寄售市场的停用与恢复)。
5. **软关闭后的续办**：寄售关闭只停止新登记、签约与首次接受；已经决定的 Take/Return、已领取的工作、隔离重检与存量交接继续。Worker 在关闭但仍有存量时仍运行处置与重检循环，启动条件见[Worker 装配](../../apps/auction-worker/README.md#寄售市场)。数据库结构见[docs/contracts/database.md#收件代管与处置表迁移-000134](../contracts/database.md#收件代管与处置表迁移-000134)，旧 owner 的结算语义见[docs/guide/settlement.md#隔离邮件交还原-owner](settlement.md#隔离邮件交还原-owner)。

季前撤回通知与季末关闭由同一 Worker 季任务循环驱动；通知规则、冻结界与关闭范围见[寄售市场的业务规则](../business-rules.md#寄售市场)。

## 注册与换绑

| 主题 | 正文 | 结果 |
| --- | --- | --- |
| `register` | 任意（不能带附件、Credits 或 COD） | 以发件人游戏名注册并回信登录 key；已注册则重新发送 key。被拉黑或身份冲突时回信说明 |
| `rebind` | 旧登录 key | 把 key 对应账号的名称改为当前发件人的名称（用于游戏内改名后）；key 无效、被拉黑或冲突时回信说明 |
| `rekey` | 任意（不能带附件、Credits 或 COD） | 以发件人游戏名找到账号，在同一事务内轮换登录 key、注销该账号全部有效会话并回信新 key；未注册、被拉黑或身份冲突时回信说明。可在 Worker 配置中关闭该主题 |

- `register` 与 `rekey` 各自按账号 24 小时只回信一次（窗口可配置）；同一窗口内更早的旧 key 仍无法登录，因为轮换命令本身已经提交。超出的请求照常记录命令与审计，但不再寄出 key 或说明信。
- 说明信（`auction` 拒收/无附件说明、`rebind` 结果、`user_assets_rejected`、`unknown_assets_rejected`）按发件人每 24 小时最多 10 封（窗口与上限可配置）；超出时只记录命令与审计，不寄说明信，但邮件附带的资产仍照常退回。

账户类邮件带资产时整封退回并回信说明（`user_assets_rejected`）。登录 key 只出现在回信中，系统只保存其摘要与加密信封；回信需要 `user_login_data_key`。

登录 key 回信冻结入站发件人的游戏名。Admin 释放或重排前、Worker 领取后构造正文前，以及 `sending` 提交后启动发送流程前的最后一次续租，都按原账号 UUID 精确核对当前邮件用户名。不符时停止发送，已拦下的回信以确定失败收口。最后一次续租提交后到实际 Send POST 之间，还会重读写信页、等待请求门和在途锁，并复核邮件凭据所有权。这段时间内完成换绑，已渲染的回信仍可能把有效 key 寄到冻结的旧角色名。

## 结算退件

结算寄出的 COD、装备、货款或退款邮件被收件人拒收（或过期）退回时，由系统发件人 `MoogleMail` 寄回 Bot 收件箱：主题为 `[RTS] ` + 原主题（仍带原义务 ID），正文为原正文加一行 `This message was returned from <玩家>, kupo!`。退信携带的附件、Credits 与 COD 原样记作证据，处理器不推断退信是否保留原 COD。处理器只在发件人恰为 `MoogleMail`（精确匹配，与集成层退信回执的判定一致）且去掉前缀后是上表四种结算主题之一时识别为退件。义务 ID 可由公开的场次与 lot ID 推出，不能证明来源，因此无前缀的结算主题、玩家自拟的同名 `[RTS] …` 主题和其他系统退信（例如 `[RTS] Auction payment overdue`）都按未知邮件处理。识别后处理器只把它记录为退件证据（义务 ID、Credits、COD、附件），不领取、不退回、不回信；来源已认证的退件即使资产异常（例如不可领取）也照样记为证据，交给后续消费方隔离，不让入站游标停在这封邮件上。

退件证据由 recovery Worker 在 Serializable 事务内按持久化的发件人与主题再次核对来源，并按义务分成互斥的两路消费，每封只消费一次：

- 恢复记录的付款或交付义务（main 装备 COD、isekai 载体 COD、isekai 装备交付）的退件（含付款违约后被 Bot 召回而回到收件箱的 `[RTS]` 退件，它同事务收口 `payment_recall` 动作）由恢复流程与义务的预期退件（原装备或原载体 Credits，COD 为 0）严格比对，不符即隔离转人工，相符才决定收回装备、重寄 COD 或寄回卖家，见[docs/guide/settlement.md#4-恢复付款超时与拒收](settlement.md#4-恢复付款超时与拒收)。
- 其余退件（卖方货款、买方退款、流拍/撤拍寄回，以及没有恢复记录的付款）只追加 `settlement_return_evidence` 证据并同事务建立退件案件：能唯一绑定原派发且履约尚未终结时，同事务把履约转为人工对账（`manual_reconcile`，失败码 `settlement_mail_returned`）；履约已终结时只留证；无法绑定（未知义务、主题与义务种类不符、派发未知或不唯一、补寄正文无法证明、原派发未发送、世界不符或派发已被取代）时只隔离。消费本身不领取、不退回、不重发，也不改变资金。
- 来源无法证明的历史记录（撤掉的无前缀兼容入口留下的）只隔离为 `untrusted`，不计入恢复退回次数，也不改变恢复状态。

退件证据另记系统后缀写明的原收件人、原正文的 canonical 摘要与正文末行的补寄派发引用（只记这三项，正文本身不入库）。补寄的冻结正文末行固定为 `Dispatch reference: v1/<派发编号>/<补寄投递 ID>`，由发送端追加，不受模板修订影响；系统退回原样带回后，消费方据此把退件绑定到具体派发，并要求原正文摘要等于该派发发送时冻结的摘要、原收件人等于冻结收件人。没有引用的退件只认首寄；首寄已被其他退件绑定、只登记了后续派发而缺首寄历史时按 `unbound` 隔离，不默认绑定最新投递。

退件案件由 Admin 在退件页处理，每个动作按 `command_id` 幂等、携带案件版本，资产、金额与收件人只来自服务端冻结事实：

| 案件 | 可用动作 | 结果 |
| --- | --- | --- |
| `untrusted` 隔离 | 标记已核对 | 结案（`reviewed`），不授予领取、资金或补寄 |
| `unbound` 隔离 | 标记已核对；重新核验 | 重新核验由 Worker 只读读取 Bot 收件箱中的原退件，重新满足系统来源、资产与唯一原派发绑定时改绑为待决定，读不到或仍不成立时保持隔离；人工填写义务不构成证明。读到的完整证据只追加为核验事实，改绑后的资产、Take 预期与详情金额都以它为准，入站证据原文不改写 |
| 已绑定、待决定 | 领回并补寄；领回后代管；留箱结案 | 领回动作建立持久 Take；留箱是明确例外，资产记为退回待领取、原权利人的权益保留。恢复记录已确认收回装备（`equipment_recovered`）且尚未完成时，它的买方退款退件不提供留箱（恢复记录只凭退款被领取或退件领回代管完成），只能领回；此时退回资产若与原派发不一致，领回同样被拒，案件没有可用动作，保持待决定，须上报维护者 |
| 已代管 | 从代管补寄 | 同补寄规则 |

持久 Take 以受限来源 `settlement_return_action` 经 delivery owner 先 prepared、再以独立激活身份进入 pending，外部 Take 由投递 Worker 在租约与发送围栏之后执行，收件人字段匹配系统发件人 `MoogleMail`。结算退件 Take 一律冻结数据库凭据身份（凭据 ID、版本与运行 owner generation）执行：结果未知时只有原 Take 会话的巡检观察能收口，配置 Cookie 没有持久身份、执行后无法巡检，因此只配置 Cookie（或未启用邮件）的 Worker 不激活该世界的 Take、也不领取已激活的 Take 投递，适配器在任何远端读取之前同样拒绝，案件停在待领回，详情显示“领回能力不可用”，启用数据库邮件凭据并重启 Worker 后自动继续；它与入站邮件、恢复动作对同一邮件的领取/退回互斥，失败与未知不解除。只有精确领取证明（同世界/MID、动作移除或成功页、预期资产逐项一致、投递身份与载荷未变）才一次性记为领回事实：现金退件同事务把原派发的资金分配由 `spent` 恢复为 `available`（金额不变，补寄时由新投递再次经资金门支出）；计划补寄且仍满足补寄资格时授权新派发，否则替原权利人代管，原履约以 `settlement_return_held` 终结。Take 投递终态失败时，按持久发送围栏与尝试历史区分：结果元数据中 `write_started` 与 `outcome_unknown` 都是明确的 JSON 布尔 `false`（缺键、null 或字符串等错误类型都按可能已执行）、从未因未知结果被巡检重排且没有远端引用的“确定未外写”，由案件 owner 在收口时锁内复核后以新 fence 重新排队同一 Take，案件留在 Take 待执行（事件 `take_activated`，`reason=take_not_started`），每案最多两次，用满后转 `take_unknown`；其余失败与结果未知时案件停在 `take_unknown`，只认系统可验证证明，不自动重试、不接受操作者声明，投递台也不能对该 Take 人工重试或声明结果。结果未知（Take 投递转人工核对）之后的唯一出口是[邮箱维护](#邮箱维护)在原 Take 会话里的观察：领取完成证明与正常 Take 成功同等强度，由 integrations 在原 MID 详情页上判定——收件人等于执行 Take 的凭据所属账号的预期玩家名（凭据没有预期名称时无法比较、不成立；正常 Take 以领取前后收件人一致核对，巡检没有领取前页面，以持久的凭据身份代替），发件人与主题等于入站快照，正文以原退件正文开头（证据里的原正文摘要与系统后缀写明的原收件人），其后恰为与领取前附件条目数相同的 `Removed attachment:` 回执（现金占一条），且不再挂任何资产；成立时（原因 `take_receipt_proven`）与投递收口同一事务按正常领回证明记账（领回事实与资金返还各一次，再补寄或代管）。附件已为空但回执、收件人、原身份或原正文前缀不成立，或证据缺少系统后缀事实时都保持未知。原资产完整仍在时投递重新排队、案件回到 Take 待执行，执行前预检仍要求可领取且资产一致，不会领取第二次；重排每条投递最多 2 次，用满后完整资产仍在时不再自动重排，但其后观察到领取完成证明仍可收口。自动重排用满后，若原完整资产仍在且可领取，Admin 详情会给出“再次领回”；它只重新排队同一 Take，不消耗也不重置自动重排预算，仍由原冻结数据库凭据执行。邮件整体缺失（可能已过期或删除）、资产不全、换账号或同邮件存在其他处置意图都保持未知。激活前就发现同邮件已有其他处置意图时 Take 不写入投递，动作保持没有投递身份的 pending，原因只记在案件事件里；之后只有另一 owner 的意图以持久事实确定从未执行（终态失败、从未进入发送围栏、没有发送或领取尝试、结果元数据中 `write_started` 与 `outcome_unknown` 都是明确的布尔 `false`）时，案件交接回 Take 待执行（事件 `take_requested`，`handover=true`），由下一次激活在 world 锁下按同一口径复核互斥；仍在进行或可能已执行的意图一律保持阻断。交接之后投递台不能再释放、重试或对账重试那条原意图，普通重试不能绕过互斥。

补寄只寄原冻结收件人，沿用原义务换新派发：履约派发编号加一并重置为 pending，由履约 Worker 按补寄命名空间的投递/prepare/activate 身份准备，冻结正文末行写派发引用；新派发的可信寄出证明成立后本案结束（`resent`），原义务仍等待收件人领取，再次退回形成下一案件。每个案件在建立时冻结补寄上限 3（不含首寄，按派发编号计），达到上限后只能代管。补寄限于卖方货款、买方退款与流拍/撤拍寄回；付款 COD 与异世界交付归恢复流程，普通退件不重寄、不取消成交、不拉黑；原派发没有资金分配的历史现金退件只能代管或留箱。`equipment_recovered` 之后的买方退款被退回并代管结案时，恢复记录由恢复 owner 以独立完成事实结束（见[docs/guide/settlement.md#4-恢复付款超时与拒收](settlement.md#4-恢复付款超时与拒收)），不冒充退款已完成。原派发占用过资金分配、但发送结果仍未知（分配不是 `spent`，例如写出结果未知后被退回）的现金退件与“历史没有分配”区分：领回补寄、领回代管与留箱都以阻断原因 `send_unresolved` 拒绝，必须先经[邮箱维护](#邮箱维护)的自动 Sent 恢复或人工 Sent 证明（`auction-cli settlement confirm-sent`，退款不支持）把原发送收口为已支出；否则结案会终结履约、关闭原发送的 Sent 恢复入口，留下永远无法收口的未知占用（strict_cash 下还会持续阻断同账户发送）。`auction-cli settlement release-unsent` 不适用于这类投递：它只接受系统已记录未开始外写、且没有退信编号和退件案件的失败投递（见[docs/guide/settlement.md#未寄出货款与退款的资金占用释放](settlement.md#未寄出货款与退款的资金占用释放)），由它授权的补寄同样占用派发编号、计入补寄上限；退件案件授权的补寄自身未外写失败时可以释放，本案改以释放链链尾派发的可信寄出证明结束（`resent` 事件记录实际得证的派发，案件的授权编号不变）。原派发已被退件案件绑定时，Sent 证明只收口投递与资金占用，不把履约改回等待领取，履约仍归案件处理。

Admin “结算退件”页（`/settlement-returns`）按案件列出全部退件（含隔离记录），详情给出资产位置、派发链、领回与代管、处理事件，以及服务端判定的允许动作与阻断原因；页面只提交 `command_id`、案件版本与动作名，接口见[docs/contracts/routes.md#admin-api](../contracts/routes.md#admin-api)。Take 结果未知的案件没有人工声明结果或手工领取的入口，由邮箱维护凭原会话的观察自动收口或重新排队；自动重排用满后，当前 Take fence 上最近一次观察为 `assets_claimable` 时详情才出现“再次领回”，它只重新排队同一 Take、不消耗也不重置自动重排预算，仍由原冻结的数据库凭据执行。详情同时给出具体原因与处置指引，无法判定的保持打开并计入按原因分作用域的 `settlement_return_take_unknown` 告警；结算退件 Take 投递归案件所有，不计入投递积压、失败与人工对账。待重新核验的案件在没有 Worker 能读取该世界 MoogleMail 时，详情显示“核验能力不可用”，案件保持待核验、能力恢复后自动继续；Worker 崩溃重启的空窗（最近一次未停止的心跳过期后一个 TTL 内）不显示不可用，正常停止（最近一次心跳为 `stopping`）则立即显示；待领回的案件在没有 Worker 能以数据库凭据身份执行该世界的 Take 时同样按心跳显示“领回能力不可用”。处置见[ops/README.md#结算退件处理](../../ops/README.md#结算退件处理)。

## 出站邮件

所有出站邮件先写入 outbox，由投递循环发送（详见[docs/guide/settlement.md#3-投递outbox](settlement.md#3-投递outbox)）。常见类型：

| 类别（发送间隔配置键） | 邮件 |
| --- | --- |
| `account_seconds` | 登录 key、注册与换绑结果 |
| `intake_seconds` | 投稿接收/拒绝回执 |
| `settlement_seconds` | COD 付款、卖方货款、退款、付款提醒 |
| `equipment_seconds` | 装备交付、重寄、流拍/撤拍寄回 |
| `outbid_seconds` | 标记装备的超价提醒 |
| `operations_seconds` | 运维告警 |
| `manual_seconds` | 手工及未归类邮件 |

- 每类可设置发送起点的最小间隔（默认 0），跨世界共用，并与客户端请求间隔（默认 1 秒）及单账号串行叠加。
- 出队顺序固定为：运维告警 → 账号类回信（登录 key、注册与换绑结果）→ 按 lot 有效截止从早到晚的出价被超提醒 → 其他邮件；同类别按创建顺序。顺序只决定先后，不改变发送类别间隔、冻结载荷或任何结果。
- 客户端请求门按容量 1、不允许突发执行配置的请求间隔；业务写入优先于只读轮询，连续 3 次写入后必须把下一个令牌给排队中的后台请求（低优先级保底）。MoogleMail 与论坛客户端共用同一套请求门实现，优先级只决定先后，不改变请求间隔与写入未知语义。装备页读取不经请求门，但与同一账号的邮件请求共用在途锁与账号忙熔断：不与邮件请求同时发出，熔断窗口内不读取。读取与写入被预算或取消放弃时，尚在排队的不再发出，已发出的照样走完并持有在途锁到远端回应或该次请求的 HTTP 预算结束，紧接的请求不与之重叠；被放弃的写入结果未知，只做人工对账或页面证明，不重发（细节见[crates/auction-integrations/README.md#关键行为](../../crates/auction-integrations/README.md#关键行为)）。长列表扫描按段释放成员关系锁：段间若有详情读取推进成员关系，本轮扫描放弃并按新状态重扫，不缓存半份列表。
- 出价被超提醒的有效期只到该 lot 的有效截止（含软截止延长）：截止后尚未开始发送的提醒在发送围栏前按预检退役，记为未发送失败（`lot_watch_invalidated`），不发送也不补发；论坛私信队列同样在截止后退役（`suppressed`/`source_invalid`）。已经进入发送围栏的提醒不改写结果，未知时只做人工对账。
- 收件人异常分两类收口：非结算零资产通知（未携带 Credits、CoD 或装备）在远端明确报告收件人不存在时直接失败关闭，写入终态审计（`recipient_not_found`），不进人工对账，也不保留退信 `mid`；带资产的投递仍按退信流程转人工取回。领取前还会核对提醒收件人是否仍是该用户当前游戏名：玩家改名后尚未开始发送的提醒按预检退役（`recipient_renamed`），不重发、不补发，也不改写冻结载荷。卖方汇总、换季提醒与寄售季前通知的冻结收件人认三种改名来源：Admin 改名（未撤回）、`rebind` 换绑改名（含大小写修正）与论坛身份同步改名；冻结名仍是某个当前用户的名称（含改回原名）时不退役。寄售通知（`consignment_notice`：季前通知、付款提醒与互动通知）按入队时的当前用户名冻结收件人，因此另认一种来源：冻结名是某条已撤回 Admin 改名的新名、且当前没有用户使用该名时同样退役；卖方汇总与换季提醒的收件人可以是没有用户行的冻结角色名，不适用这一条。
- 正文模板保存在数据库，在 Admin 参数页的“MoogleMail 模板”里逐个定制或恢复默认（见[ops/config/README.md#出站通知模板数据库](../../ops/config/README.md#出站通知模板数据库)）；没有改过的模板使用程序内置的默认正文。模板只能使用规定的占位符（如 `{login_key}`、`{amount}`、`{reference}`），非法正文在保存时被拒绝。出价被超提醒（`lot_watch`、`lot_watch_pm`）带有 `{item_name}`、`{lot_code}`、`{amount}` 与可选的行级占位符 `{deadline_line}`、`{lot_url_line}`（PM 另有 `{notification_id}`，且模板必须保留 `Notification: {notification_id}.` 一句以绑定发送证明）；`lot_watch_pm` 的固定文字还须是论坛私信能发送的内容：ASCII 可打印字符与换行，不含 `[]<>`，不超过 2048 字节；正文在创建通知时渲染并冻结进投递载荷，摘要/私信摘要绑定该冻结正文，之后修改模板只影响新通知。刷新、生效与读取失败时的规则见[docs/contracts/database.md#出站通知模板](../contracts/database.md#出站通知模板)。
- 同一时刻只有一个 Worker 持有邮件 Cookie 的运行时所有权；对同一账号的远端写入串行执行。
- **发送分类开关**：runtime `[operations.mail.send_classes]` 把出站邮件分成六类并可分别关闭：账号回信（`account_reply`）、投稿回信（`intake_reply`）、结算通知（`settlement_notice`）、出价被超提醒（`outbid_reminder`）、玩家汇总与换季提醒（`player_summary`）、运维告警的 MoogleMail 通知（`operations_alert`）。开关在 Worker 领取投递时生效：关闭类的投递保留在 outbox、暂不领取，重新开启后按正常调度补发仍有效的通知；已过有效期的提醒由既有预检退役。关闭只暂停通知，不改变已提交的命令、履约义务、审计与告警台记录；结算/履约动作邮件（COD 交付、货款、退款等）与资产退回不受任何开关影响。寄售季前通知（`consignment_notice`）也不受任何分类开关控制。部署配置 `[worker.mooglemail.send_classes]` 提供同一组默认值，runtime 接管 `mail` 组后以其为准。

## 通知目录

这是全部出站通知的唯一清单。新增或修改通知时必须同步本表、`auction_application::NotificationKind` 与 `AdminRuntimeMailTemplatesConfig`；`crates/auction-application/tests/application/notification_catalog.rs` 会核对三处一致。

阅读约定：

- **触发事实**：创建通知的持久业务事实；不是外部页面事件。
- **渠道**：`MM` = MoogleMail；`PM` = 论坛私信。
- **发送类别**：`delivery_send_category` 的持久分组，对应 `[worker.mooglemail.send_intervals]` 的 `*_seconds` 键。
- **出队位置**：领取并执行发送的队列与循环。
- **失效条件**：在 sending 围栏前允许退役或抑制的条件；进入围栏后只按未知结果人工对账，不改写已冻结载荷。
- **模板键与冻结字段**：正文在创建时冻结；之后改模板只影响新通知。模板键之外的字段（收件人、主题、资产、引用）同样冻结并参与请求摘要。

<!-- notification-catalog:start -->
| 模板键 / 身份 | 触发事实 | 收件人 | 渠道 | 发送类别 | 出队位置 | 失效条件 | 冻结字段（正文外） |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `register_key` | `register` 命令成功（`registered`）或找回既有账号（`recovered`） | 发件人游戏名 | MM | account | `deliveries` outbox / delivery 循环 | 同账号 24 小时内已回过一封（抑制）；发送前绑定核对不符（确定失败） | 收件人、主题、登录 key 引用；正文占位符 `{login_key}`、`{username}` |
| `register_result` | `register` 命令被拒（`blacklisted`、`identity_conflict`） | 发件人游戏名 | MM | account | `deliveries` outbox / delivery 循环 | 同账号 24 小时预算（抑制） | 收件人、结果码；占位符 `{result_code}`、`{username}` |
| `rebind_result` | `rebind` 成功或失败（key 无效、被拉黑、身份冲突） | 发件人游戏名 | MM | account | `deliveries` outbox / delivery 循环 | 发件人 24 小时说明信上限（抑制） | 收件人、结果码；占位符 `{result_code}`、`{username}` |
| `rekey_key` | `rekey` 命令轮换成功（原会话已注销） | 发件人游戏名 | MM | account | `deliveries` outbox / delivery 循环 | 同账号 24 小时预算（抑制）；发送前绑定核对不符（确定失败） | 收件人、主题、登录 key 引用；占位符 `{login_key}`、`{username}` |
| `rekey_result` | `rekey` 被拒（未注册、被拉黑、身份冲突） | 发件人游戏名 | MM | account | `deliveries` outbox / delivery 循环 | 同账号 24 小时预算（抑制） | 收件人、结果码；占位符 `{result_code}`、`{username}` |
| `auction_assets_rejected` | 投稿邮件含 Credits、CoD 或非装备资产，整封退回 | 发件人游戏名 | MM | intake | `deliveries` outbox / delivery 循环 | 发件人 24 小时说明信上限（抑制）；退回动作独立执行 | 收件人、主题、退回邮件身份；正文无占位符 |
| `auction_no_attachments` | `auction` 邮件事务内没有任何装备附件 | 发件人游戏名 | MM | intake | `deliveries` outbox / delivery 循环 | 发件人 24 小时说明信上限（抑制） | 收件人、主题；正文无占位符 |
| `auction_equipment_rejected` | 装备校验失败（筛选规则、结构漂移、重复、已投递等），或发件账号在黑名单、当前没有收件场次 | 发件人游戏名 | MM | intake | `deliveries` outbox / delivery 循环 | 发件人 24 小时说明信上限（抑制）；退回动作独立执行 | 收件人、主题、原因码、退回邮件身份；占位符 `{reason_code}`/`{reason_text}`（原因后附不合格装备清单）、`{next_steps}`、`{mail_reference}` |
| `unknown_assets_rejected` | 主题不属于任何命令的来信携带附件、Credits 或 COD，整封退回（主题留空、被游戏自动填成附件名的投稿也在此列） | 发件人游戏名；系统发件人 `MoogleMail` 不回信 | MM | intake | `deliveries` outbox / delivery 循环 | 发件人 24 小时说明信上限（抑制）；退回动作独立执行 | 收件人、主题、退回邮件身份；正文无占位符 |
| `auction_submission_receipt` | 拍卖投稿被接受（`accepted`）；整封投稿按原邮件合并为一封 | 发件人游戏名 | MM | intake | `deliveries` outbox / delivery 循环 | 原场次已开拍或撤场（auction 状态离开 `draft`/`preview`）时在 sending 围栏前退役（`auction_notice_invalidated`，原因 `auction_opened`）；正文超出 16 KiB 或投稿事实缺失时不创建 | 收件人、场次序号、每个 lot 的代码、装备名与起拍价，正文首行 `start` 未识别出起拍价时附说明；正文在创建时冻结 |
| `auction_seller_summary` | 场次结算完成后，按卖方汇总该场全部成交与流拍 lot；每场每卖方一封 | 投稿时冻结的卖方游戏名 | MM（固定 main） | settlement | `deliveries` outbox / delivery 循环 | 冻结收件人已改名时在 sending 围栏前退役（`recipient_renamed`）；正文超出 16 KiB 时不创建；历史场次不回填 | 收件人、场次世界与期号、每个 lot 的代码、装备名与最终成交价、成交/流拍计数与合计；正文在创建时冻结 |
| `isekai_season_reminder` | 已冻结赛季边界前 7 天内，收件人仍有未完成的 isekai 结算义务（`pending`/`prepared`/`enqueued`） | 义务收件人（游戏名或已登记用户名） | MM | settlement | `deliveries` outbox / delivery 循环 | 到达冻结赛季边界（`season_notice_invalidated`，原因 `season_boundary_passed`）、义务全部满足（原因 `season_reminder_resolved`）或收件人已改名时在 sending 围栏前退役；没有冻结边界时不创建 | 收件人、冻结赛季边界、未完成义务的 lot 代码、装备名、金额与种类；正文在创建时冻结 |
| `consignment_season_notice` | 冻结季窗到达预停点后，该季窗内仍非终态且尚无 `preclose_withdrawal` 通知的每个 position（含预停后新取得的代管件） | 卖家在 isekai 的角色名 | MM（固定 isekai） | settlement（不受任何分类开关控制） | `deliveries` outbox / delivery 循环 | 冻结收件人已改名时在 sending 围栏前退役（`recipient_renamed`）；外部结果未知时转人工对账，不自动重发 | 收件人、冻结季末 UTC、正文（撤回入口说明）；不含预约码、装备 key 或任何凭据 |
| `consignment_payment_reminder` | 寄售买单到达付款期限、已证寄出且仍未付款、未被取消时，每合同一次 | 买家在该合同世界的游戏名 | MM（main 或 isekai，随合同） | settlement（不受任何分类开关控制） | `deliveries` outbox / delivery 循环 | 派前复验：已付款、已取消或已有新一轮寄出时不再进入 sending（领取后在 sending 围栏拒绝）；冻结收件人已改名时在 sending 围栏前退役（`recipient_renamed`），不补发；已派出或结果未知时零补发、转人工对账 | 收件人、冻结正文（付款提示）；不含装备、key、预约码或任何凭据 |
| `consignment_interaction_notice` | 全局总开关 `consignment_mm_notifications_enabled` 与收件人个人偏好同时开启时，砍价创建/同意/拒绝、挂单留言或寄售成交 | 对应买卖双方用户名的角色名 | MM（main 或 isekai，随挂单） | settlement（仍受全局开关与个人偏好双层默认关闭门控） | 互动或购买事务内入队 `deliveries` outbox / delivery 循环 | 收件人已改名时在 sending 围栏前退役（`recipient_renamed`）；外部结果未知时不自动重发 | 收件人、结果码、冻结正文（装备与安全摘要）；不含装备 URL、key 或预约码 |
| `user_assets_rejected` | 账号类主题（`register`/`rebind`/`rekey`）携带资产 | 发件人游戏名 | MM | account | `deliveries` outbox / delivery 循环 | 发件人 24 小时说明信上限（抑制）；资产照常退回 | 收件人、主题、退回邮件身份；正文无占位符 |
| `settlement_winner_equipment_cod` | 结算产生竞得装备 COD 义务并准备发送 | 买家游戏名 | MM | settlement（含装备时为 equipment） | `deliveries` outbox / delivery 循环 | 义务被取消或前置未满足（不进围栏）；未领取 COD 超过付款期限转恢复流程 | 收件人、义务 ID、装备 ID 与名称、COD 金额、结算明细、冻结付款期限；占位符 `{item_name}`、`{amount}`、`{reference}`、`{price_breakdown}`、`{payment_deadline}` |
| `settlement_payment_carrier` | 异世界竞得者需向 main 支付 1 Credit 载体 | 买家游戏名 | MM | settlement | `deliveries` outbox / delivery 循环 | 前置义务未完成；COD 未领取超过期限转恢复 | 收件人、义务 ID、装备名、Credits 与 COD、冻结付款期限；占位符 `{item_name}`、`{amount}`、`{reference}`、`{payment_deadline}` |
| `settlement_payment_reminder`（payload 身份 `recovery_payment_reminder`） | 恢复流程判定 COD 款项逾期仍未领取 | 买家游戏名（固定 main） | MM | settlement | `deliveries` outbox / delivery 循环 | 付款/领取已完成或恢复动作已终结即不再创建；已创建不重发；买家账号不可收信（例如已拉黑）时不再寄提醒；每条恢复记录最多一封真实寄出的提醒：COD 重寄后再次逾期时已有寄出证明则不再寄，尚未派发的由同一动作寄出，寄送失败或结果未知的显示阻断、由 Admin 重试，寄出前不判违约；离开 `payment_overdue` 阶段后尚未派发（还没有投递）的提醒不派发，投递已准备或已排队的照常寄出（见[docs/guide/settlement.md](settlement.md)） | 收件人、recovery 身份、原邮件 ID；占位符 `{reference}` |
| `settlement_equipment_handoff` | 结算需要把装备交给买家（非 COD 路径） | 买家游戏名 | MM | equipment | `deliveries` outbox / delivery 循环 | 前置义务未满足；退件由恢复流程重新决定 | 收件人、义务 ID、装备 ID；占位符 `{item_name}`、`{reference}` |
| `settlement_seller_payout` | 结算确认买方付款后向卖家支付货款 | 卖家游戏名 | MM | settlement | `deliveries` outbox / delivery 循环 | 存在前置义务或被冲正；只按冻结义务发送 | 收件人、义务 ID、装备名、金额；占位符 `{item_name}`、`{amount}`、`{reference}` |
| `settlement_buyer_refund` | 恢复/撤拍决定退还买方 Credits | 买家游戏名 | MM | settlement | `deliveries` outbox / delivery 循环 | 前置证据不足或已完成 | 收件人、义务 ID、装备名、金额；占位符 `{item_name}`、`{amount}`、`{reference}` |
| `lot_watch` | 竞价事务内领先者失去领先周期，且偏好包含 MM（`mm` 或 `both`）；被超者慢速代理仍可反击时只记待定事实（`lot_watch_pending_notifications`），代理耗尽（含到期与 Final 无法反超）或被更高普通出价击败的同一事务才入队；慢代理计划在提交前统一解析 pending | 被超玩家的游戏名 | MM | outbid | `deliveries` outbox / delivery 循环 | 待定期间反超成功（`leading_again`）或 lot 截止/场次离开 live/final（`lot_closed`）即退役； 取消标记、重新领先（`invalidated_at`）或 lot 有效截止已过，在围栏前退役（`lot_watch_invalidated`） | 通知 ID、lot、领先周期、被超价格、世界；正文在创建时按模板冻结；占位符 `{item_name}`、`{lot_code}`、`{amount}`、`{deadline_line}`、`{lot_url_line}` |
| `lot_watch_pm` | 同一领先周期失去领先，且偏好包含 PM（`pm` 或 `both`）并已绑定论坛账号；慢速代理待定规则与 MM 相同 | 绑定论坛账号 | PM | ——（PM 队列自有时序） | `lot_watch_pm_deliveries` / forum PM 循环 | 未绑定论坛账号时直接 `suppressed`（`recipient_missing`）；lot 截止后 `suppressed`/`source_invalid` | 通知 ID、论坛账号 ID、标题与正文摘要；正文在创建时按模板冻结；占位符同 `lot_watch`，另可 `{notification_id}` |
| `operations_alert` | 扫描器判定需要运营处理（积压、失败、逾期、余额、证据过期等） | 配置的运营收件人 | MM | operations | `deliveries` outbox（受 `operations_alert_batches.status='enqueued'` 门禁）/ delivery 循环 | 批次被合并、冷却或取消即不再创建；同指纹去重 | 收件人、告警批次、安全摘要；占位符 `{summary}` |
<!-- notification-catalog:end -->

### 通知指标

`auction_notification_events_total{kind,stage}` 按上表 `模板键 / 身份` 统计 `created`、`retired`、`suppressed`、`sent`、`failed`；`auction_notification_failures_total{kind,reason}` 细分失败原因（`send_rejected` 另立 `insufficient_postage`），`auction_notification_delivery_latency_seconds{kind}` 记录从 outbox 创建到终态的延迟，`auction_notification_postage_estimate_credits_total{kind}` 按发送次数累计估算邮资。标签全部来自闭集，不含收件人、正文或 MID。记录失败只影响观测，不改变发送、抑制、退役或人工对账结果。

PM 渠道没有独立 outbox：`lot_watch_pm` 的 `created`、`suppressed`（`recipient_missing`）与 `retired`（截止后 `source_invalid`）随 `lot_watch_pm_deliveries` 的队列转迁记录；`sent` 与 `failed` 由 PM 循环在 `finish` 收口时记录，回执缺失按 `write_unknown` 计入失败。PM 领取结构不带创建时间，因此 `auction_notification_delivery_latency_seconds{kind="lot_watch_pm"}` 目前没有样本；需要 PM 延迟时先给 PM claim 增加只读 `created_at`。

邮资金额仍未核实，`auction_notification_postage_estimate_credits_total` 在核实前保持零值，只作为偿付能力估算的接口；不得把零值当作“免邮资”结论。

## 资产动作证明

- 投稿的 Take 与整封 Return 都先冻结原邮件身份与资产期望，执行前重新核对；Take 只有在响应证明原邮件身份一致、资产归零且领取回执匹配时才算成功。
- Return 需要绑定原发件人、收件人、主题、正文及完整资产的 `[RTS]` 回执；道具、材料与 Hath 没有稳定 ID，按附件文本逐条比对。Inbox 只列未读邮件：无附件邮件一经详情 GET 打开即已读并离开 Inbox，带附件（或 COD 未付）的邮件在领取前仍算未读、留在 Inbox。邮件离开 Inbox 因此可能只是被打开、领取或另行处理，Inbox 中找不到邮件不能证明退回成功。
- Send 需要从发送前 Sent 基线之外找到新邮件，精确匹配冻结的收件人、主题、正文与完整资产，并再次证明 compose 已干净；成功提示或 HTTP 200 本身不足以证明完成。进入远端写入后无法取得确定证明时，保留未知结果转人工对账，不自动重复执行。 发送前基线默认处于影子模式：旧完整排除集裁决，同时只读比较临时 MID 边界的新邮件集合与列表候选集合。启用水位后，每次发送前读取完整最新分钟组，发送后核对原锚点并读完边界分钟，再取得候选；边界只缩小扫描范围，不代替身份、正文与资产证明。异常时完整回退仍受页数与预算限制；发送后边界前提失效且不能恢复原排除集时保持未知。配置和人工切换条件见[ops/config/README.md#mooglemail-发送前基线](../../ops/config/README.md#mooglemail-发送前基线)，默认影子模式本身不解除完整扫描上限。

## 普通投递载荷口径

入站处理、恢复动作、运维告警、出价被超提醒、卖方汇总、换季提醒、寄售通知与寄售处置写入 `deliveries` 的普通（非结算）投递，在入队校验、发送前解码与内部履约的资产冲突排除三处使用同一判定（`auction-application` 的 `MailDeliveryShape`），任一处都不单独放宽或收紧：

- 来源 × 操作：入站邮件（`mail_intake`）可 Send、Return、Take；恢复动作（`settlement_recovery_action`）只 Send 付款提醒、Take 退件与 Return（付款违约后 Bot 在自己的 Sent 详情页召回原付款邮件，即 `payment_recall`，世界固定 main；收回 Take 的收件人字段是系统发件人 `MoogleMail`，不是买家名），结算退件动作（`settlement_return_action`，`origin_id` 为 `settlement_return:<案件 ID>`）只 Take，两者 Take 的附件按字符串严格升序；运维告警、出价被超提醒、卖方汇总、换季提醒与寄售通知（`consignment_notice`）只 Send；寄售处置（`consignment_disposition`）只 Take 与 Return（由寄售专用链在一次性起写许可下执行，通用投递循环按来源排除）。闭集外的组合三处都拒绝。
- UUID 与来源标识：`origin_id` 与邮件 ID 中的 UUID（恢复记录、告警批次、由命令 ID 派生的邮件 ID、寄售通知与寄售处置）一律是小写连字符规范形式且非 nil；大写、无连字符、花括号与 urn 写法都拒绝。`consignment_notice` 要求 `origin_id` 为 `consignment_notice:<通知 UUID>` 且 `external_mail_id` 为 `consignment-notice:<通知 UUID>`；`consignment_disposition` 要求 `origin_id` 为 `consignment:<决定 UUID>:<工作 UUID>`。
- 附件装备 ID：1–32 位十进制、不全为零且不重复，最多 1000 件。`consignment_disposition` 的 Take 与 Return 均须至少携带 1 件合法附件。入站邮件业务 envelope 的校验复用同一附件判定，附件越界的邮件在入站处理开始时即按无效 envelope 拒绝，不会等到入队才失败。
- `external_mail_id`：不超过 256 字节的规范单行文本；资金预览、入库闭合等需要正整数的路径另外要求无前导零的正整数。
- Send 不携带资产，模板字段按通知模板表核对（`consignment_notice` 支持仅限 `isekai` 的 `consignment_season_notice` 与双世界 `consignment_payment_reminder`，均须带冻结正文）；Return 与 Take 不携带模板、结果码、登录 key 引用或正文，入站邮件的 Return/Take 与 `consignment_disposition` 的 Take 均不带金额（`credits=0`、`cod=0`）。

入队拒绝越界命令；发送前解码把越界载荷判为无效载荷；资产冲突排除无法证明越界载荷与目标装备无关，按冲突失败关闭。

## 邮箱维护

Worker 周期运行邮箱维护：观察 compose 草稿与 Sent 列表，为结果未知的投递寻找精确匹配的 Sent 证据（主题、正文摘要、世界、收件人与完整附件；列表时间只到分钟，按发送开始所在分钟比较并排除同分钟同内容的其他尝试），对未找回的结算发送还会按唯一义务主题在完整 Sent 中记录目击，阻止 Admin 重试或判失败（见[docs/guide/settlement.md#3-投递outbox](settlement.md#3-投递outbox)），并在精确匹配后受控丢弃残留草稿。找不到 Sent 不等于未发送——未知的发送永不自动重试，最终由 Admin 人工对账。

人工对账不替代系统证明：领取类（Take）投递与恢复来源的投递不能在“投递队列”标记为成功（阻断原因 `reconcile_succeeded_requires_proof`），它们的成功只由上述原会话复核与恢复流程的观察写入；外部恢复核对凭 Sent 匹配隔离的投递不能重试或判失败；恢复流程已接管结算义务被退回的邮件之后，原投递不能再判失败，后续重寄与返还只归恢复流程。

结果未知的 Take（入站邮件与结算退件）只在原 Take 会话（同凭据与版本、当前运行代际）里复核原邮件，配置 Cookie 执行的 Take 没有冻结凭据，不做此恢复：入站 Take 以邮件明确不存在或附件已全部取走为完成证明；结算退件 Take 只认 integrations 核对过原身份、原退件正文前缀与逐条 `Removed attachment:` 回执的完成证明（`take_receipt_proven`），并携带预期资产交存储锁内与动作冻结事实逐项比对，“附件已为空”与邮件整体缺失都不能证明资产进入 Bot 账号。原资产完整仍在时重新排队（每条投递最多 2 次；用满后完整资产仍在时不再自动重排，之后的领取完成证明仍可收口）。自动重排用满后，原完整资产仍在且可领取的观察以 `assets_claimable` 留证，Admin 详情的“再次领回”据此把同一 Take 重新排队；不可领取、资产不符、邮件缺失或回执不成立等原 Take 会话观察以对应原因留证，只进入详情与按原因分作用域的告警，不授予动作；换账号或换凭据的观察不是原会话，不写入任何事实。

恢复收回 Take（来源 `settlement_recovery_action` 的 `reclaim_equipment_take`、`cancel_carrier_take`、`recover_equipment_take`）结果未知时走同一条原会话复核，完成证明与结算退件 Take 同强度、同原因（`take_receipt_proven`）：原退件身份取动作来源退件的入站快照与入站决定证据，证据缺系统后缀事实（原收件人、原正文摘要）或 Take 没有冻结数据库凭据时不读远端、保持人工核对；入站 Take 的“邮件不存在 / 附件已空”对它不成立。存储在同一事务内把回执携带的预期资产、领取前附件条目数与恢复动作冻结事实及投递载荷逐项比对，收口投递（`mooglemail:<执行世界>:take:<MID>`），把停在 `manual_reconcile` / `recovery_outcome_unknown` 的恢复动作改回 `enqueued` 并重算恢复记录阻断（审计 `auction.recovery.delivery_proven`）；动作尚未被恢复 Worker 投影为结果未知、或任何一项不符时整体回滚，等下一轮。之后恢复 Worker 按常规观察把动作转 `satisfied` 并写入代管证明，重寄、退回卖家或重挂沿原路径继续。巡检不为恢复 Take 自动重排、也不留观察事件：原信仍完整在收件箱时由 Admin 在投递台“对账重试”；守卫上线前已被人工判成功的恢复 Take 不是巡检候选，仍需维护者处理。

停在发送中（`sending`）的寄售派发轮只参加草稿丢弃，不进入上述 Sent 恢复、重排或重发：派发写到一半失败会把已暂存的资产留在写信页，此后该世界账号的全部发送在预检处以 `compose_not_clean` 暂缓。维护对这类轮只在同时满足下列条件时丢弃一次草稿：投递租约已过期 420 秒以上（旧写请求最长在途 300 秒，另留余量；`request_timeout_seconds` 上限放宽时必须同步调大）、当前 fence 没有 Sent 绑定也未作废、起写不早于派发作废表（迁移 000172）的登记时刻（此前已停在发送中的存量轮不自动处理）、草稿与起写冻结的身份唯一匹配——凭据 ID 与版本、收件人、主题、正文摘要相等，已暂存的资产是冻结身份按暂存顺序（Credits、装备按编号文本升序、COD）的非空前缀，写信页附件条数与已识别的资产吻合，全库没有同身份的其他未绑定、未作废尝试；通用候选与寄售候选合计恰好匹配一条。每个 fence 只授权一次丢弃，围栏在 POST 之前持久提交，其后的超时、取消或崩溃都不重新授权；因此本轮维护的剩余时间不足总预算（`fetch_timeout_seconds`）的三分之一时不读取这类候选（读完写信页后再核对一次）、不取围栏，留给下一轮（info 日志码 `compose_discard_deferred`；偶发属正常，长期出现说明 Sent 扫描与恢复占满了维护预算，寄售草稿持续被推迟，该世界账号持续被 `compose_not_clean` 挡住）。只有本次 POST 确认丢弃才记录结果：原件腿（不带 Credits 的装备派发）在同一事务作废这次起写（依据 `compose_discarded`），投递退回待派发，至少 120 秒后以新 fence 自动重发，同一投递累计第 5 次作废转人工；现金腿（载体本金、卖款、退款）只记丢弃观察，投递保持发送中、资金占用保持在途，仍只有 Sent 得证一个出口。页面本来就干净、丢弃结果未知或匹配不成立时不记录、不作废。通用草稿与寄售草稿丢弃确认后的记录失败都会在进程内原样重试（至多 5 次，间隔 200 毫秒、1 秒、2 秒、4 秒）；记录作为独立任务运行，不随本轮维护的截止时间取消（本轮可能先以 `sweep_timeout` 结束，任务仍把重试跑完）。Worker 停机时在关键段预算（`critical_write_timeout_seconds`）内等它结束，即使 Worker 的其余工作已先收口；该预算设为 0 时停机不等待，任务可能被直接中止。重试耗尽、或任务在得出结论前被中断（关键段预算耗尽、第二次终止信号、预算为 0 时的停机、Worker 主任务未经停机流程自行结束，或进程被杀）时输出 error 日志码 `compose_discard_record_failed`（带投递 ID 与 fence；重试耗尽且本轮未超时时另报阶段 `record_discard`），草稿已清而该轮停在发送中，不会重复丢弃，也不会重发，等待人工核对。丢弃请求本身仍受本轮截止时间约束：围栏提交后被截止时间打断的丢弃按结果未知处理。

默认每个世界的维护任务先执行上述恢复与清理，再检查完整 Read Mail 纯观察是否到期。纯观察只记录完整已读列表数量，默认最小间隔一小时，首次同样延后；实际执行向上取整到维护节奏，失败也消耗间隔。既有待读 MID 与 Take 的恢复定位仍按需读取原完整列表和详情，不受纯观察降频影响，也不从历史已读列表创建新业务指令。

## 凭据

配置了完整的 `credential_data_key` 时，Worker 只从数据库读取适用世界或 shared scope 的 active 邮件凭据，不再回退 `.keyenv` 或敏感配置；没有该密钥时，先使用显式 `keyenv_file`，未配置才使用 `mooglemail_cookie`。凭据可在 Admin “Cookie 池”页或用 `auction-cli credential import` 录入；全库同时只能有一个 active 邮件凭据，录入或切换后需重启 Worker。

## 人工跳过单封邮件

非寄售形状的邮件（含列表上可认出的系统结算退件行）若让详情解析确定性失败（[无法映射的来信](#无法映射的来信)除外）、处理确定性失败，或发件人被白名单拒绝，整个世界的收件会按退避重试并停在同一封上；系统不会自动越过它（站点结构整体漂移时自动越过会静默吞掉真实结算邮件）。唯一出口是操作员用 `auction-cli mail skip-message` 逐封登记人工跳过：该命令默认演练，必须声明附件仍在游戏邮箱，`--apply` 要逐字确认，且只接受已在待读窗口登记、尚无入站事实的邮件 ID，记录写入只追加表 `mail_poll_operator_skips`。

Worker 拼好窗口后、详情 GET 之前整体读取该清单（查询失败整页失败关闭，不放行）：清单内且列表投影不是寄售形状的邮件不再 GET 详情（远端已读状态不变），改写 `decision_code=mail_operator_skipped` 的 rejected 入站事实，随批次推进游标，可在 Admin“收件审核”查到（详情从未读取，该记录不含附件数量，页面显示为“—”）。寄售形状的邮件不适用：即使登记，Worker 也不过滤，只记警告并照常读取；系统结算退件行的列表主题被截断、解析不出义务 ID，但按主题基名归结算而不是寄售，可以跳过。被跳过邮件的附件仍在游戏邮箱，系统不会 Take、退回或重发，也不产生告警，须人工在游戏内处置。排障步骤见[ops/README.md#邮件收件整页卡住单封邮件](../../ops/README.md#邮件收件整页卡住单封邮件)。

## Admin 与 CLI 入口

| 入口 | 用途 |
| --- | --- |
| Admin “收件审核” | 各邮箱轮询进度与诊断、入站邮件处理结果与详情 |
| Admin “投递队列” | 出站邮件状态、释放、重试、人工对账 |
| `auction-cli mail export-evidence` | 解密导出诊断证据；输出文件不能放在归档目录内 |
| `auction-cli mail inspect-sent` | 只读核对撤拍退回邮件的 Sent 状态 |
| `auction-cli mail poll-status`、`mail skip-message` | 只读查看轮询状态与待读窗口；登记单封人工跳过 |
