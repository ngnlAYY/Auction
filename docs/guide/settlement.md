# 结算与履约

[docs/README.md](../README.md) · [docs/business-rules.md](../business-rules.md) · [docs/guide/mail-flows.md](mail-flows.md) · [crates/auction-domain/README.md](../../crates/auction-domain/README.md)

一场拍卖从“所有 lot 截止”到“钱货两清”经过四个阶段：**结算计算**（一次事务算出所有金额与义务）→ **履约**（把义务变成邮件并取得证据）→ **投递**（outbox 发信）→ **恢复**（付款超时、拒收等异常）。每一步都持久化、可重放，外部结果不确定时停下转人工，绝不猜测。

## 1. 结算计算

Worker 认领处于 Final 且所有 lot 有效截止都已过去的场次，在一个事务内：关闭活动代理、计算 `SettlementPlan`、写入场次与 lot 结算结果、补偿池流水与全部义务，发布 `auction.settled` 事件。同一场次的结算命令 ID 稳定派生，Worker 重启后继续使用原命令，不会产生第二份结算。

### 金额（HoldCurveV2，新场次默认）

1. **领先比例** `hold_ppm`：获胜者累计领先时长除以“计划开拍 → 计划结束”时长（百万分比，最高 1,000,000）。累计领先从竞价事实计算到 lot 的有效截止，包含软截止延长期；分母仍使用计划时窗。
2. **调整比例** `adjustment_ppm`：在锚点曲线上线性插值。默认锚点：

   | 领先比例 | 0% | 5% | 10% | 15% | 20% | 25% | 30% | 40% | ≥50% |
   | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
   | 调整 | +8% | +6.4% | +4.8% | +3.2% | +1.6% | 0 | −0.4% | −1.2% | −2% |

3. 调整为正：买方额外支付附加费 `floor(成交价 × 调整比例)`，计入税费并注入补偿池。调整为负：形成同额“优惠需求”。
4. **补偿分配**：可用额 = 期初补偿池余额 + 本场附加费合计；每件的补偿 = `floor(可用额 × 本件需求 / 总需求)`，不超过本件需求，尾差留在池中。
5. 结果：**卖方所得 = 成交价**；**买方实付 = 成交价 + 附加费 − 补偿**；期末池 = 可用额 − 已分配补偿。恒等式 `买方实付 + 补偿 = 卖方所得 + 税费` 在每件上成立。

流拍 lot 的所有金额为 0。历史场次若冻结的是 `HoldCurveV1`（历史卖方让利算法，仅供既有快照继续结算、读取与重放）或 `LegacyZeroV0`（无曲线、无补偿池），始终按原策略计算，不补算差额。

### 补偿池

两个世界共用一个补偿池（`compensation_pool` 单行），以 main Credits 计：isekai 成交的买方通过 main 载体 COD 付款，卖方货款也在 main 支付，附加费与补偿进出的都是 main Credits。各世界结算在同一行上串行，余额只由结算与下述冲正改变。

迁移 000071 之前每个世界各有一个池（`settlement_pools`）。合并时两池余额相加成为全局池的起点，`state_version` 从两池最大版本 + 1 起算，并写入审计 `auction.compensation.merge`（含各世界合并前余额与版本）；`settlement_pools` 随后由触发器冻结，作为合并前的期末证据。因此合并前结算的批次，期初与期末是所在世界池的余额。池的范围不属于场次冻结策略：公式与锚点不变，期初余额本就是结算时在锁内读取的运行时输入，所以合并时已创建但未结算的场次直接使用全局池，合并前结算的成交若被撤销，也冲正到全局池。

### 成交撤销冲正（规则 v1）

结算按权责发生制把附加费计入补偿池、把补偿从池中支出。成交随后被撤销时，这两笔金额都不会兑现，必须冲回。恢复记录的 `resolution` 由空首次落定即视为成交撤销：

| resolution | 场景 |
| --- | --- |
| `returned_after_three_cod_returns` | main 装备 COD 达到退回上限，装备退回卖家 |
| `reclaimed` | main 收回装备后确认重列 |
| `cancelled` | isekai 载体 COD 未付款被退回，确认取消并重列 |
| `equipment_recovered` | isekai 已付款但交付被退回，收回装备并向买方全额退款 |

在 `resolution` 落定的同一 Serializable 事务内，锁定补偿池并按冻结的 lot 结算金额冲正：

1. 先把该件的补偿全额退回池中：`可用 = 当前余额 + 补偿`；
2. 再冲回附加费：`冲回 = min(附加费, 可用)`，`期末 = 可用 − 冲回`。余额永不为负；冲回不足的部分（`附加费 − 冲回`）只在余额耗尽时出现，记录在冲正事实中并公开展示，不向后续场次追讨。

冲正写入只追加的 `compensation_pool_reversals`（每个恢复记录、每个 lot 最多一条），同时推进池的 `state_version` 并写审计 `auction.compensation.reverse`。原 `lot_settlements`、`auction_settlements`、`compensation_ledger` 与冻结策略都不改写；这三张表与冲正表由触发器禁止 UPDATE/DELETE。附加费与补偿都为 0（含 `LegacyZeroV0`）时不写冲正。升级到迁移 000070 之前已经撤销的成交不补冲，公开页把它们标为“已撤销（未冲正）”。

### 公开透明

公开站点“补偿池”页（[docs/contracts/routes.md#目录与内容](../contracts/routes.md#目录与内容)）展示：

- 补偿池的当前余额与更新时间；
- 各场批次：期初、税收、折扣需求、补偿支出、实际兑付率（补偿支出 ÷ 折扣需求）、期末与本场冲正净额（有冲正时显示）；
- 展开场次后的逐件明细：成交价、领先比例与时长、调整比例、税收、名义折扣需求、实得补偿、买家实付、卖家所得与冲正（含未冲回金额）。玩家可据此复算上面的公式。

`/api/v1/compensation-pool/{auction_id}/movements` 继续提供逐笔账本（含 `balance_after` 余额链），供第三方核对。

公开站点“履约进度”页（[docs/contracts/routes.md#履约进度](../contracts/routes.md#履约进度)）按已结算场次逐件公开结算后的只读流程状态（流拍寄回、COD 付款、异世界交付、卖家货款与成交撤销）：页面只表达系统已确认的进度，不公开原因、邮件、投递或代理模式，接口字段与缓存口径见上述路由契约。

### 义务

| 义务 | 来源世界 | 执行方式 | 前置 |
| --- | --- | --- | --- |
| `WinnerEquipmentCod` | main | 在 main 把装备以 COD（金额 = 买方实付）寄给买方 | — |
| `WinnerPaymentCarrierCod` | isekai | 在 main 寄 1 Credit 载体，COD 面额 = 买方实付 +1 Credit，买方净支付仍为实付金额 | — |
| `WinnerEquipmentHandoff` | isekai | 在 isekai 把装备寄给买方 | 载体 COD 已收款 |
| `SellerPayout` | 两者 | 在 main 向卖方支付原冻结货款 | main：买方已付款（装备 COD 已收款），或通过下述装备损失人工处置承担付款责任；isekai：装备已交付（`WinnerEquipmentHandoff` 已满足） |
| `BuyerRefund` | 两者 | 需要时向买方退款（`Contingent`，默认不执行） | 恢复流程激活 |
| `UnsoldReturn` | 两者 | 流拍装备寄回卖方（在装备所在世界） | — |
| `WithdrawnReturn` | 两者 | 撤拍装备寄回卖方 | — |

义务业务状态：`ready`（可执行）、`blocked`（等待前置）、`contingent`（只有恢复流程激活后才执行）。

上表是拍卖义务。寄售市场的合同另有一套同形的义务图（Sale 三或四条、Withdrawal 一条 `withdrawn_return`），来源是合同而非 lot；它不在上述玩家流程内：由寄售购买与撤回恢复创建，通用领取、投递、恢复与告警都不处理寄售义务，业务规则见[类型化结算边界](../business-rules.md#寄售市场)。

## 2. 履约

Worker 的“结算履约”循环领取可执行义务，按 `pending → prepared → enqueued → satisfied` 推进：

| 阶段 | 内容 |
| --- | --- |
| prepare | 校验收件人当前身份与资格、装备持有、金额与世界；冻结邮件意图（主题、正文、收件人、附件、COD），生成 outbox 投递（prepared） |
| activate | 激活投递，交给投递循环发送（enqueued） |
| reconcile | 读取 Bot 账号的 Sent 记录（必要时还有余额）取得证据：Send 类义务均要求精确匹配的 Sent 领取证据；未领取继续等待。COD／载体付款还须通过后续资金化校验。 |

满足（`satisfied`）后解除依赖它的义务（例如 main 买方付款后、isekai 装备交付完成后，`SellerPayout` 变为 ready）。证据不一致或结果未知时转 `manual_reconcile`，在 Admin“结算报表”中处理。配置的 Bot 收件名必须与当前认证凭据页面上的玩家名完全一致，才会按内部履约提交。名称不一致时保留冻结收件人并将义务转入 `manual_reconcile`（失败码 `internal_identity_mismatch`）；配置名本身不证明该角色属于当前认证 UID，系统不会重复尝试资金提交或改为外发。

证据未观察时不空转：等待 delivery 终态、Sent 回执或买家/卖家在 MoogleMail 领取资产的延期，按该义务已持久化的延期次数指数放宽（`worker.fulfillment.retry_delay_seconds` 起每档翻倍），最多 10 分钟；COD/货款仍按共享追踪窗口（`evidence_poll_seconds`）对齐读取。货款、退款、流拍/撤拍寄回与异世界交付的邮件已寄出（投递 `succeeded`）而仍未领取时，再按寄出时长（投递完成时刻）分档放宽下一次 Sent 读取：寄出不足 24 小时保持上述节奏，24 小时至 7 天间隔至少 1 小时，7 天以上间隔至少 6 小时。分档只给出最小间隔、只放宽不收紧，配置的追踪窗口更宽时保持原窗口；Sent 找不到与远端读取失败同样适用，本地依赖错误仍按基础间隔重试。COD 与载体付款等的是买家付款，确认后才资金化并解锁卖方货款，因此不参与分档，始终按上述追踪窗口与退避读取：付款截止（`payment_deadline_at`）前后一个上限周期回到基础间隔，迟到付款的确认通常最多延后 10 分钟；追踪窗口配置得更宽时，进入该周期前的一次读取可能按窗口越过它。退避只决定轮询时刻：付款期限、逾期判定与恢复策略都不变；依赖或身份错误仍按配置的基础间隔重试。

结算相关邮件主题带义务 ID，例如 `auction equipment delivery [<义务 UUID>]`、`auction payment request [<义务 UUID>]`、`auction seller payout [<义务 UUID>]`、`auction buyer refund [<义务 UUID>]`。收件人拒收或 COD 过期被退回时，退件由系统发件人 `MoogleMail` 以 `[RTS] ` + 原主题寄回 Bot 收件箱，邮件处理器只在发件人为系统时据去掉前缀后的主题识别为对应义务的退件证据；无前缀的原主题不再识别（义务 ID 可由公开 ID 推出，不能证明来源）。恢复记录付款或交付义务的退件由恢复流程消费；货款、退款与流拍/撤拍寄回的退件留证并建立退件案件，对应未终结履约转人工对账（`settlement_mail_returned`），消费时不自动领取、退回或重发，也不改变资金；之后由 Admin 在案件上选择领回补寄、领回代管或留箱结案（见[docs/guide/mail-flows.md#结算退件](mail-flows.md#结算退件)）。

退件处理与经济义务分开判断：案件结案只表示这次退件已处理完，原权利人的应收不因此消失。领回补寄沿用原义务、原冻结金额与原收件人，只换新派发：货款恢复原 seller 用途、退款恢复原 refund 用途，不重新执行付款分配、不重算税费与补偿，也不再做第二次 seller→refund 转换；资金返还凭精确领回证明只写一次（原分配由 `spent` 回到 `available`，金额仍为 M，补寄时新投递再支出一次，净流出仍是 M），strict_cash 补寄照常经现金门，record_only 不新增余额要求；被冻结的账户可以记录已发生的领回，但不因此解冻或获准补寄。旧派发换代后仍按只追加的历史绑定受资金保护，迟到回调只能重放原“已寄出”结论。领回后代管的现金在偿付报告中计为代管负债，与待付二选一、只计一次，不归为 Bot 自有资金；余额观察早于最近一次现金领回证明时偿付结论为 `unknown`。资产位置互斥：外发在途、退回收件箱（原因 `returned_in_inbox_<义务种类>`）、已领回待补寄、已领回代管（装备按 `custody_<义务种类>` 计入应持）、已领取完成与位置未知（`location_unknown_<义务种类>`）。

新建的 main 装备 COD 邮件正文包含装备名、价格明细（成交价、附加费或补偿、应付金额）与冻结付款期限；isekai 载体付款邮件展示装备名、含载体 Credit 的 COD 面额与同一冻结期限；卖方货款与买方退款邮件写明对应装备名与金额。正文里的付款期限是恢复记录的**首寄期限 D0** = 恢复记录建立时刻（`created_at`）+ 冻结恢复策略版本的付款期限（v1 七天、v2 24 小时），只用于正文呈现，不改变逾期判定。COD 实收资金化与载体付款记账按生成方的同一规则核对这两个展示变量：载荷带装备名或付款期限时，必须等于冻结装备名与 D0 的 UTC 秒精度文本；不带的是加入前生成的旧载荷，按原形状比较；生成方不会产生的组合失败关闭；内部履约的资产冲突门只认这两个变量的已发布形状。各类邮件正文模板保存在数据库，可在 Admin 参数页的“MoogleMail 模板”中定制，已冻结的旧投递保留原载荷，正文缺项时按中性文案呈现。

COD 被退回并由恢复流程重寄时沿用原冻结正文，因此正文里的期限仍是 D0；恢复记录的 `payment_deadline_at` 从重寄时刻按冻结版本重新起算，是实际生效的付款窗口（以恢复报告为准），只决定逾期判定与证据轮询的聚焦时刻。履约对账、实收资金化与载体记账重建期望载荷时一律使用 D0，不读会被重寄改写的 `payment_deadline_at`，不重写载荷、不重算摘要；恢复记录事实不完整或策略版本未知时失败关闭。正文期限因此可能早于实际有效期限。

## 3. 投递（outbox）

所有出站邮件——结算、恢复动作、登录 key、投稿回执、超价提醒、运维告警——都先写入 `deliveries`，再由投递循环发送：

```text
prepared → pending → claimed → sending → succeeded
                                     ├─► failed
                                     └─► manual_reconcile（结果未知）
```

- 领取带租约与 fencing 版本；进入 `sending` 前写入发送尝试摘要，发送后把远端邮件 ID 绑定到投递（唯一）。
- 同类邮件按 `[worker.mooglemail.send_intervals]` 控制发送起点的最小间隔；同一账号的远端写入串行。
- **结果未知时不自动重发**：发送阶段的超时、崩溃或远端响应异常无法证明寄出结果时，投递转为 `manual_reconcile`；过期的 `sending` 租约也先转入该状态。邮箱维护循环会尝试用原发送尝试冻结的完整期望在 Sent 中精确找回邮件；Sent 列表时间只到分钟，开始围栏按原 `sending_at` 所在分钟的起点比较，该分钟内任何同内容、同凭据的其他未绑定尝试都使找回失败关闭。找不到不代表未发送；Admin 可记录失败或明确授权重试，但主动 Send 不允许仅凭手填远端引用执行“确认成功”，成功须由匹配的 Sent 证据恢复。
- **Sent 目击门**：结算发送停在 `manual_reconcile` 且冻结匹配未能找回时，邮箱维护在完整 Sent 列表中不限时间查找同一义务主题（主题带唯一 reference），读取详情确认后在投递上记录 `sent_reference_sighting`（MID 已属其他投递时不记录）。目击不是发送证明，只使 Admin 对该投递的重试与判失败返回 `delivery_sent_sighted`，防止重复付款或把已寄出误判为失败；应在游戏中核对后改用下文 Sent 人工证据确认。Admin 判失败的原因码为闭集 `verified_not_sent`、`recipient_invalid`、`no_longer_needed`，历史失败码保持原样。
- **修复后恢复投递**：先核对原发送尝试、归档响应及后续处置，不能只凭 `write_started=false` 或 Sent 未命中就批量重发。对仍为 `manual_reconcile` 且已明确授权重试的记录，Admin 对账使用最新 `fencing_version` 与稳定命令 ID 执行 `retry`；同一事务把原投递恢复为 `pending`，把关联失败/人工核对履约恢复为 `enqueued`，并恢复相关恢复流程投影，不另建义务或直接修改数据库。重试命令结果未知时原样重放。
- 新的可发送投递在提交后唤醒投递循环：完成插入的进程单独调用 `public.signal_delivery_ready()` 发送空载荷通知，而不是在入队事务内 `pg_notify`；通知失败或进程在发送前崩溃由 Worker 轮询兜底，领取仍只依据租约与 fencing。

## 4. 恢复（付款超时与拒收）

每个已售 lot 在结算时依据场次已冻结的恢复策略建立恢复记录（`RemindV1`，版本决定付款期限）；升级不改写既有场次或恢复记录：

| 规则 | 默认 |
| --- | --- |
| 付款期限 | 从结算建立恢复记录起算：v1 为 7 天；自动排期的赛季前场次冻结 v2，为 24 小时。main COD 收回重寄后按冻结版本重新起算 |
| 逾期提醒 | 1 次（邮件提醒买方） |
| COD 退回上限 `cod_return_limit` | 3（可配 1–10） |

付款期限到达先创建一次提醒并进入 `payment_overdue`；提醒寄出（或买家账号已不可收信而不再寄提醒）后再给 24 小时宽限，宽限期内仍未付款即判定**付款违约**，由系统召回付款邮件、撤销成交并拉黑买家（见下文“付款违约”）。实际截止以恢复报告的 `payment_deadline_at` 为准；赛季前场次的配置时序校验使用计划结束时间，软截止或延迟结算后仍从实际建立恢复记录起算完整 24 小时。

- **付款提醒**：每条恢复记录只有一个付款提醒动作，最多一封真实寄出的提醒，且只在 `payment_overdue` 阶段是有效动作。
  - 离开该阶段（退件收回、重寄后重新等待付款）后，寄送失败或结果未知的提醒不再阻断恢复记录，尚未派发（还没有任何投递）的提醒也不派发；已有投递的提醒（投递已准备或已排队）在记录完成前仍照常激活、寄出并观察结果，系统不会把一条已准备的投递搁置不管。
  - COD 收回重寄后再次逾期：首轮提醒已有寄出证明则不再寄，违约宽限以新截止为准；首轮尚未派发的提醒由同一动作在本轮寄出；首轮寄送失败或结果未知的提醒让恢复记录重新带上阻断（`recovery_delivery_failed` / `recovery_outcome_unknown`，审计 `recovery.payment_reminder_block_restored`），由 Admin 在投递台重试或对账，系统不自动重发，提醒寄出前不判违约。
  - 逾期阶段提醒已落入寄送失败或结果未知、恢复记录因此带阻断时，买家付款的实收照常入账，不需要 Admin 先重试或对账这封提醒：恢复图对“阻断只来自本记录的零资产付款提醒”的形态放行付款实收（判据见下文“冻结期间已判违约的成交”），入账后由 case 推进按下述口径收口提醒并解除阻断。实收入账后卖方货款与 isekai 的装备交付邮件即可外发，不等阻断解除（付款已由 Sent 收款证据证明）；只有 Bot 自己中标时的内部交付会等阻断清空。实收已提交、推进尚未执行的间隙里，Admin 若在投递台重试这封提醒，重试照常生效，提醒回到排队并可能寄给已付款的买家；推进收口之后的重试被拒。升级时已停在这一形态、买家其实已付款的存量成交，升级后 Worker 下一轮即自动入账并寄出卖方货款，升级前的清点见[ops/README.md#结算恢复存量的升级前清点](../../ops/README.md#结算恢复存量的升级前清点)。
  - 付款成立时，寄送失败、结果未知或尚未派发（没有任何未落定的投递，也没有 Worker 正持有领取）的提醒动作同事务收口为 satisfied（证明种类 `recovery_reminder_payment_observed`，审计 `recovery.payment_reminder_closed`），它留下的阻断与人工核对指针一并解除，尚未派发的提醒此后不会寄出。已有投递的提醒付款时不收口：记录未完成时照常领取、激活并观察，所以付款成立时已准备或已在排队的提醒投递仍会寄出；观察到真实寄出时动作按寄出证明完成。付款成立之后提醒才落入寄送失败或结果未知（投递被拒收、结果无法证明），或被领取的未派发提醒没有产生投递就释放了领取时，动作在落定或释放的同一事务里按付款成立收口（同一证明种类与审计），逾期阶段刚写入的阻断与人工核对指针同事务解除——否则它会一直被资产冲突门当成同一装备的未完成恢复动作，挡住装备收回后的买方退款。Worker 领取未派发的提醒后既没有产生投递也没有释放领取（单项超时、进入排空或进程退出）而付款在租约期内成立时，租约到期后由 case 推进阶段的空闲轮次按付款成立收口（同一证明种类与审计，每轮有界）：条件是动作仍带着过期未释放的领取、没有任何未落定的投递、付款已成立、记录未完成且不在逾期阶段。除这一种形态外不扫描存量：升级前已经付款、尚未完成而提醒停在失败、结果未知，或已正常释放（不带领取）的未派发提醒不自动处理，需人工核对。
  - 恢复记录完成后不再领取动作，由 Worker 在 case 推进阶段的空闲轮次自愈（证明种类 `recovery_reminder_recovery_completed`）：失败、结果未知的提醒直接收口；其余尚未落终态的提醒在没有有效领取、且投递不在途（没有投递、投递仍停在已准备、或已成功 / 失败 / 结果未知）时收口，投递仍在途（pending / claimed / sending）的等它落定，判断看投递的实际状态而不是动作状态。同一自愈也收口已完成记录上的存量提醒，并清掉没有任何未完成动作却残留的非保留阻断码（审计 `recovery.completed_block_cleared`）。
  - 收口不改写提醒投递：失败的提醒投递仍按失败投递显示与告警；记录完成时仍停在已准备（从未激活）的提醒投递在动作收口后不会再被激活，仍计入投递积压告警，目前没有系统或 Admin 处置入口（修复前即如此，待与失败提醒投递的处置一并提供）。
- main 装备 COD 在付款前被买家退回：第 1 至 `limit − 1` 次退回时，系统取得收回装备的动作证明后重新寄出原 COD（金额与装备不变）；第 `limit` 次退回时，为卖家建立撤拍退回义务，原 COD 与卖方货款按失败收口，并拉黑买家。每封退件只计数一次。
- **付款违约**（main 装备 COD 与 isekai 载体 COD 一并适用）：
  - 判定：恢复记录处于 `payment_overdue`、付款仍未成立、付款邮件已有发送证明与 Sent MID、无阻断码、无人工核对指针且尚无退件时参与判定。生效时刻为 `max(提醒证明时刻, payment_deadline_at) + 24 小时`（提醒证明只认真实寄出，即动作证明种类 `delivery_recovery_reminder_sent`，按付款成立或记录完成收口的提醒不算）；提醒没有证明且买家账号已非 active（例如已被拉黑，不会再寄提醒）时为 `payment_deadline_at + 24 小时`；买家仍可提醒而提醒尚无证明时不判定。COD 退回重寄后付款期限重新起算，违约从新期限起算。判定写入 `settlement_recoveries.payment_default_at`，同事务建立恢复动作 `payment_recall`（ordinal 3）并追加审计 `recovery.payment_defaulted`；阶段仍为 `payment_overdue`。
  - 宽限期是领域固定值 `RecoveryPolicy::payment_default_grace()`（24 小时），不随恢复策略版本冻结，对已冻结 v1 / v2 的记录同样适用，旧场次升级后自动适用，升级时已超过宽限期的记录在 Worker 第一轮即被判定。这是对[AGENTS.md](../../AGENTS.md)领域不变量 10（已冻结策略永不改写）的一次例外，由维护者 2026-12-14 明确同意；除此之外冻结策略不变。
  - 召回：Bot 在自己的 Sent 详情页召回原付款邮件（MoogleMail 规则：附件未取走且 COD 未付的邮件算未读、发件人可召回；HV 不会自动退回未付款的 COD）。投递来源 `settlement_recovery_action`、操作 Return、世界固定 main（isekai 的载体 COD 也由 main 账号寄出）。写入前核对：收件人是原付款邮件冻结的收件人、页面仍有召回按钮、仍挂资产与冻结预期逐项相等（main：装备 + COD 金额；isekai：载体 Credits + COD，即成交价 + 载体）。POST 的响应体不作为证明，之后有两种观察可以证明召回成立（动作证明种类都是 `delivery_recovery_recall_succeeded`）：重读 Sent 详情，召回按钮消失或邮件不存在（`sent_recall_observed_v1`）；或同一邮件 ID 已作为系统结算退件出现在 Bot 收件箱详情——发件人恰为 `MoogleMail`、主题是 `[RTS] ` 加结算规范主题（`returned_inbox_observed_v1`）。后一种是线上实际形态：被召回的邮件离开 Sent 后，按原 ID 读 Sent 详情得到的不再是可解析的 Sent 页面。写入前若邮件已不可召回而同一 ID 已作为系统结算退件回到收件箱（此前的召回已生效、维护者手工召回或买家自行退回），目标状态已经成立，不发出请求，直接以收件箱观察为证明成功；页面没有召回按钮且邮件不在收件箱（买家已付款取走）是写入前的确定性失败（投递失败码 `recall_unavailable`）；两种证明都不成立时按结果未知转人工核对，绝不自动重发。
  - 接续：被召回的邮件以系统 `[RTS]` 退件回到 Bot 收件箱（沿用原付款邮件的 ID，收件窗口按入站事实放行，见[docs/guide/mail-flows.md#收件轮询](mail-flows.md#收件轮询)），由上文退件消费接续：阶段进入 `reclaiming`、`cod_return_count` 加一、建立收回动作（main `reclaim_equipment_take`；isekai `cancel_carrier_take`）；已违约的记录无论退回次数是否达到 `cod_return_limit` 都同时建立 `buyer_blacklist`，公开理由固定为“逾期未支付COD邮件”。原付款义务的退件一旦被消费，`payment_recall` 动作同事务收口（证明种类 `recovery_recall_return_recorded`），即使它此前是失败或人工核对（例如维护者手工在 HV 召回，或买家自行退回了邮件），属于召回动作的人工核对指针一并清空；仍停在结果未知（`manual_reconcile`）、目标邮件 ID 与这封退件相同的召回投递同事务收口为成功（回执 `mooglemail:<world>:return:<邮件 ID>`，证明 `return_inbound_recorded_v1`，追加 `delivery.succeed` 审计），不留在人工核对队列——退件沿用原邮件 ID，同一 ID 的退件就是这次召回的结果。因此召回失败或停在人工核对时，维护者可在 HV 手工召回，退件到达后系统自动接续，不需要改库。
  - 终点：main 收回与拉黑都完成后不再重寄，装备经 `withdrawn_return` 退回卖家、成交撤销、补偿池冲正，从判定到寄回卖家全程自动（Bot 自己从退件里取回装备，不需要维护者领取或确认），只有退件证据与冻结预期不符（`evidence_mismatch`）或原付款发送无法归属时才失败关闭等人工；isekai 载体收回与拉黑都完成后由 Admin 以 `cancelled` 确认取消（违约时确认与按钮都要求拉黑已完成），之后按现有流程重列。沿用稳定结论码（`resolution=returned_after_three_cod_returns`、履约失败码 `cod_returned_three_times` / `equipment_returned_to_seller`），不新增码；是否违约由 `payment_default_at` 与处置理由文本区分。
  - 买家在召回前付款：付款被观察到后恢复记录照常推进（main 完成 / isekai 进入交付），未完成的 `payment_recall` 收口（证明种类 `recovery_recall_payment_observed`），它留下的阻断解除，不拉黑；`payment_default_at` 作为历史事实保留。
  - 对外：公开履约状态新增 `payment_defaulted`，已违约的记录不输出 `cod_return_count` / `cod_return_limit`（计数含 Bot 召回的那一次，不是买家退回次数），见[docs/contracts/routes.md#履约进度](../contracts/routes.md#履约进度)。买家账号不可收信（`recipient_eligible=false`，例如已拉黑）只挡住逾期提醒，不挡收回与召回；恢复收回动作（Take）的投递收件人是系统退件发件人 `MoogleMail`。
  - Worker 恢复循环阶段顺序：health → 资产对账 → case 推进 → 退件记录 → 结算退件案件 → 付款违约判定 → action → COD return → relist → refund。
- 恢复记录处于人工核对（带人工核对投递指针）时，它的退件不论证据是否相符都保持未消费，也不占用退件阶段的队头；管理员处理完该投递（清除阻断与指针）后自动继续消费。
- 恢复流程只消费来源可证明的系统退件：持久化的发件人恰为 `MoogleMail`，主题是 `[RTS] ` + 该义务种类的 canonical 主题；来源无法证明的历史记录由结算退件消费方隔离，不计次数。证据对象与结算退件消费方共用同一严格模型：邮件处理器按系统后缀记录的原收件人与原正文摘要照常接受，未知键、缺键或越界失败关闭。退件证据须与冻结预期一致：Credits、COD 与附件相符，没有派发引用（恢复记录的付款与交付义务只有首寄），且收件时间不早于结算所在分钟再减 2 分钟时钟余量（收件箱时间只到分钟）、不晚于记录时刻。不符的退件照样消费并计数，恢复记录进入 `reclaiming` 并以阻断码 `evidence_mismatch`（报表显示为 `recovery_evidence_mismatch`）等待人工核对，不建立自动动作；同事务追加审计 `recovery.return_blocked`，`reason` 区分内容不符（`content_mismatch`）与时间越界（`received_outside_window`）。其后的退件照常处理。
- 恢复流程消费了原投递本轮的系统退件之后（恢复记录当前退件指向这封已消费的退件），邮件已回到 Bot，收件人无法再领取：Admin 确认前履约虽仍停在 `enqueued`，看板与告警都不再按等待领取、长期未领取或积压计，后续领回、确认与重寄由恢复流程承担；恢复流程重寄清空当前退件后，新一轮发送重新按等待领取计。
- isekai 载体 COD 退回时先收回载体；载体不自动重寄，收回证明成立后由 Admin 以 `cancelled` 确认取消：买家自行退回且次数未达冻结上限时不要求拉黑（付款违约时同样要求拉黑已完成）（不改变冻结的处罚阈值），达到上限时仍须先完成既定拉黑。已经付款但交付装备被退回时先取得装备收回证明，再以 `equipment_recovered` 确认。两者确认后都重列到该世界的草稿接收场次，后者还激活买方退款；没有草稿目标时保持 `relist_pending`。main 的 `reclaimed` 只在退回达到冻结上限、拉黑已完成且对应收回证明与义务状态允许时可确认（未达上限由系统自动重寄）。Admin 恢复报告的 `allowed_commands`、导航待办计数与确认事务共用同一规则。
- 赛季换季限制（参与早鸟期的世界）：赛季开始前的新赛季草稿不接收重列，保持 `relist_pending` 并按持久化退避重试；原始投稿收件或成交场次开拍后已经历赛季开始的旧赛季装备永不重列，记录阻断码 `relist_season_closed`（报表显示为 `recovery_relist_unavailable`），停在 `relist_pending` 且不再自动重试；目前没有 Admin 或其他系统内出口，须登记给维护者处理，买方退款的去向见下一条。判断沿用不可变的原始投稿收件事实，修改场次排期不会把旧装备变为新赛季资产；只使用已冻结且非 NULL 的赛季边界，不回填历史场次。
- 重挂被阻断时买方退款照常付出：`equipment_recovered` 的记录因 `relist_season_closed` 或寄售占用（`relist_equipment_held`）停在 `relist_pending` 时，装备已有在库证明，阻断只关乎它能不能再卖，买方退款仍按正常流程完成资金转换并寄出；恢复记录不因退款付出而前进，之后若重挂成功进入 `refunding`，按已满足的退款收口，不发第二笔。放行以阻断写入时同事务记录的放行时刻为准：只是等待草稿目标（无阻断）、其它阻断码、带人工核对指针或没有在库证明的记录都不放行；升级前已停在重挂阻断的历史记录没有放行时刻，仍由人工处理。重挂阻断本身目前没有系统内出口。它是否挡 Bot 资金账户取决于资金事实是否了结：买方退款已付清（或退款退件已领回代管），或成交已撤销（`reclaimed` / `cancelled`，从未收款）时，资金预览只以提示 `lot:<ID>:relist_blocked_settled` 列出，不挡开户与追加额度；退款未付清或留箱结案、没有放行时刻的升级前存量、开户前收款的未注资旧成交，仍以 `lot:<ID>:recovery_blocked` 挡住开户与追加额度（判据见[docs/contracts/database.md#资金预览的阻断类别预留与提示](../contracts/database.md#资金预览的阻断类别预留与提示)）。放行只解除恢复记录自身对这笔退款的阻挡，发送前的资产冲突检查照常执行：邮件投稿来的装备，本标的自己的投稿取回记录按精确证明闭合。这一条对 `refunding` 阶段的退款同样适用，包括升级前已停在 `refunding` 的存量记录：此前这类退款被本标的自己的投稿取回记录误判为冲突而一直寄不出，升级后只要取回记录有精确证明，Worker 会自动完成资金转换并把退款寄出，不需要人工操作，也不发第二笔。升级前用只读清单确认受影响的记录与金额：`SELECT r.id AS recovery_id, r.lot_id, r.buyer_refund_obligation_id, f.execution_state FROM settlement_recoveries r JOIN lots l ON l.id = r.lot_id AND l.auction_id = r.auction_id JOIN auction_submissions s ON s.id = l.submission_id AND s.source_kind = 'mail' LEFT JOIN settlement_obligation_fulfillments f ON f.obligation_id = r.buyer_refund_obligation_id WHERE r.stage = 'refunding' AND r.resolution = 'equipment_recovered' AND f.execution_state IS DISTINCT FROM 'satisfied' ORDER BY r.updated_at;`；该恢复记录上仍有未完成的动作（例如升级前遗留、停在失败或结果未知的付款提醒）时退款继续被拦住，先由人工处理该动作（只读清单：`SELECT r.id, r.stage, a.id AS action_id, a.kind, a.execution_state FROM settlement_recovery_actions a JOIN settlement_recoveries r ON r.id = a.recovery_id WHERE r.resolution = 'equipment_recovered' AND r.stage <> 'completed' AND a.execution_state <> 'satisfied';`）；占用来自已入库的寄售仓位时，寄售取回记录仍按冲突处理，退款不放行，只有尚未入库的寄售预约占用不影响退款。
- 原 COD 被 Admin 判失败之后才收到退件：在退件到达之前把结果未知的原 COD 判为失败、买家随后退回并被收回时，系统不重寄也不改判。退回次数未达冻结上限且未违约的记录停在 `reclaiming` 并带阻断码 `cod_delivery_admin_failed`（报表显示为 `recovery_delivery_failed`，审计 `recovery.cod_delivery_admin_failed_blocked`），由人工处理，目前没有页面出口；它不再占住 COD 退回阶段的队头，同批其它记录照常重寄。已达上限或已违约的记录不写阻断码：拉黑完成后仍由 Admin 确认 `reclaimed` 收口（已判失败的付款履约保持原失败码），确认之前 Worker 轮到它时报错并把它轮到队尾。确认之后资金预览按付款已收口处理：这笔成交不再挡开户与追加额度，COD 面额不再计入收款预留（isekai 付款载体在已有资金账户时另留下结果未知的载体占用，仍以 `funding_outcome_unknown` 挡住账户，见[对账模式与解冻](#对账模式与解冻)的“补偿额度不足时的操作”）；未达上限、带 `cod_delivery_admin_failed` 的记录没有收口处置，在人工处理前一直挡开户与追加额度。这类记录若已带 `send_unattributed`（Admin 确认拒绝带阻断码的记录），到复核时间按同一归属判定处理：归属成立就只解除阻断（审计 `recovery.send_attribution_released`），不退回卖家，之后由 Admin 确认；仍不成立就只推迟下一次复核，不报错。其余持久事实不符或状态过期的记录同样不占队头：本轮报错后被轮到队尾（审计 `recovery.cod_return_skipped`，`error` 为 `invalid_stored_result` 或 `stale_state`，每条记录每小时至多一条），阶段、阻断与状态版本不变。COD 退回阶段的候选不分有无阻断，统一按排序时间取队头，所以长期报错的记录也不会压住到期待复核的 `send_unattributed` 记录。等待 Admin 确认的已达上限记录的只读清单：`SELECT r.id, r.lot_id, r.blocking_code, f.last_error_code, r.updated_at FROM settlement_recoveries r JOIN settlement_obligation_fulfillments f ON f.obligation_id = r.payment_obligation_id WHERE r.stage = 'reclaiming' AND (r.cod_return_count >= r.cod_return_limit OR r.payment_default_at IS NOT NULL) AND f.execution_state = 'failed' AND COALESCE(f.last_error_code, '') NOT IN ('cod_returned_three_times', 'equipment_returned_to_seller') ORDER BY r.updated_at;`。未达上限、已写阻断码的只读清单：`SELECT id, lot_id, blocking_code, updated_at FROM settlement_recoveries WHERE stage = 'reclaiming' AND blocking_code = 'cod_delivery_admin_failed' ORDER BY updated_at;`。
- 发送前的资产冲突检查只算仍可能动到这件装备的事实：别的 lot 上尚未激活的或有义务（如未触发的买方退款）不算冲突；同一装备更早一场若场次已结算或已整场取消、义务都已满足、从未激活或已随成交撤销收口、恢复记录已完成，其当时的取回记录也不算冲突。“随成交撤销收口”指买家违约等情形下装备已收回或退回卖家：失败的义务由恢复收口处置精确终结，同一记录的原投递在当前 fence 上有恢复来源处置；其它失败或结果未知不在此列。前场仍有未了结的义务或恢复记录时照旧阻断。升级前被旧口径拦住的买方退款与 Bot 自己的购买，升级后由 Worker 自动放行，升级前的清点见[ops/README.md#结算恢复存量的升级前清点](../../ops/README.md#结算恢复存量的升级前清点)的清点 E。
- 上述任一路径首次落定 `resolution`（成交撤销）时，同事务按[成交撤销冲正](#成交撤销冲正规则-v1)回滚补偿池。
- Admin 确认 `reclaimed` 或 `cancelled` 时，同事务把原付款履约收口为 `failed`（`recovery_reclaimed` / `recovery_cancelled`）、未开始的卖方货款与 isekai 交付收口为 `failed`（`recovery_sale_voided`），并在原付款投递当前 fence 上追加 `cod_returned` 处置与审计；确认 `equipment_recovered` 时保留已满足的载体付款，把未开始的卖方货款收口为 `failed`（`recovery_sale_voided`）、已收回的交付收口为 `failed`（`recovery_equipment_recovered`），追加 `recovery_equipment_recovered` 处置与审计并激活买方退款。确认与 Worker 自动推进（重寄或退回卖家）都要求已消费退件能把原付款（或装备收回的原交付）每一次可能已到达远端的发送逐一归属（计数或 Sent MID 证明），停在待发且未进围栏的原意图同事务终结为 `failed/recovery_superseded`；归属不成立时 Admin 返回 `409 recovery_send_unattributed`，Worker 停在 `reclaiming`（阻断码 `send_unattributed`，每 10 分钟按持久事实自动复核）。成交撤销或恢复接管退件后，原付款、交付与卖方货款义务不再被履约或投递 Worker 执行，Admin 投递台的释放、重试与对账重试返回 `409 settlement_obligation_ineligible`，重寄只归恢复流程；数据库约束、锁序与 `000112` 历史修复范围见[docs/contracts/database.md#结算资金恢复与投递](../contracts/database.md#结算资金恢复与投递)。
- 恢复并非单一路径：未付时为 `awaiting_payment`，到期转 `payment_overdue` 并创建一次提醒；main 收款后可完成，isekai 收款后先进入 `delivering_equipment`，交付满足后完成。退件可转 `reclaiming`，经收回、确认后进入 `relist_pending`、`refunding` 或 `completed`。`refunding` 只凭已提交的完成事实结束：买方退款履约已满足（审计 `auction.recovery.refund_completed`），或退款邮件被拒收退回、经退件案件精确领回并代管结案（履约 `failed/settlement_return_held`、案件 `held` 且领回证明已持久化，审计 `auction.recovery.refund_custody_completed`，完成时刻取领回证明时刻）。后者不冒充退款已完成：退款履约、原退款资金用途与代管负债都不改写，原买方的退款权益由代管承接，之后从代管补寄照常经退件案件执行、不受恢复记录已完成影响。Admin 确认必须携带原因、稳定命令 ID 与当前状态版本，所有动作写入审计。

### 隔离邮件交还原 owner

寄售收件无法安全归属、或隔离重检确认邮件属于既有拍卖退件时，解除隔离会把邮件交还原拍卖退件案件或原恢复流程。交接只承接责任：不创建或起写 Take/Return、不补寄、不产生资产 POST、资金分录或寄售 `return_intake`，也不改写原隔离观察与历次观察。原 owner 按原有证据、围栏与状态决定下一步；交还本身不是领回、退回或结案证明。

- 交还原退件案件时以 `return_mail_id` 与原证据引用完成交接；主题里的义务 ID 在本地不存在时 `obligation_id` 可以为空，原案照既有行为以 `unbound/obligation_unknown` 建隔离案件，UUID 只作为证据保留。
- 交还原恢复流程时，资产匹配不是移交门槛：已知付款义务但资产不符的退件仍由原 recovery 消费一次、记 `evidence_mismatch`，不建立资产动作。
- 两种交接都在同一事务补写旧格式 `inbound_mail`（`mail_kind='delivery'`、`status='accepted'`、`decision_code='settlement_recovery_returned'`，ID 按旧公式派生）、`mail_original_links`（inbound、邮箱键、远端 MID、Bot UID、世界与认证观察）与旧 `mail_commands` 完成事实；同键已存在时逐字段核对，任何不一致失败关闭，不覆盖历史行。
- 旧拍卖的直达处理（投稿续办、系统发件人加规范主题的退款留证、建案与重放）不以共享原信 K 映射成功为前提；升级前的在途旧信仍按原路完成。见[docs/guide/mail-flows.md#寄售寄件来信](mail-flows.md#寄售寄件来信)。

### Sent 人工证据确认

当原生 Sent 已证明邮件发出，但附件已领取、历史尝试关联不完整、原生分钟时间不足以通过自动恢复，或该投递已被 Admin 误判为失败时，可以在 Admin 投递详情选择已记录的 Sent 证据并预览。CLI 入口为 `auction-cli settlement confirm-sent <DELIVERY_UUID> --evidence <JSON>`，执行须提供稳定命令 ID、当前 fencing 版本、操作者、原因和逐字确认。Admin 预览分别列出实际触发的责任，包括附件已领取、其他历史尝试尚未绑定，以及更正失败结论时邮件发送分钟早于当前尝试。CLI 按预览接受已有的领取责任和历史尝试责任。CLI 按 MID 读取最近的 Worker 观察，证据文件的参数见[apps/auction-cli/README.md#sent-人工证据确认](../../apps/auction-cli/README.md#sent-人工证据确认)。

此入口限定 main 结算的单件装备 COD、流拍退回、撤拍退回，以及已有真实收款分配的卖方货款。应用端口匹配原冻结正文、身份、原生发送分钟、金额和附件。未领取的装备要求 Worker 实见清单、冻结清单和本次声明逐件相同。历史观察缺清单时可触发邮箱轮询或等待下一轮 Sent 维护，取得带编号的观察后刷新详情并重新选择证据。已领取的装备需要全零当前资产和匹配冻结名称及 COD 的原生回执，操作者须确认已领取，现存的领取前实见编号也必须匹配。货款必须有 Worker 实见的空装备清单。

结果未知的准入有两种来源：已开始写出的 `write_unknown`，以及发送租约过期被回收的 `lease_expired_outcome_unknown`（Worker 在写出途中失联，邮件可能发出也可能没有；只有 Sent 里确有这封邮件时才能确认）。资金账户为 `ready` 或 `frozen` 都可以确认：冻结账户上的确认只记录已经发生的外发，把原未知占用记为已支出，不解冻、不放行新支出；确认后按[对账模式与解冻](#对账模式与解冻)做零额复核。买方退款不在本入口范围内，结果未知的退款仍只能等邮箱维护自动找回。

现金接受完整正额 Credits、零 COD 与无装备。未领取时原额仍在、回执为空且正文未变。已领取时剩余为零并带原生 `Removed attachment: <千分位金额> Credits` 回执，须显式接受已领取责任。原冻结卖方金额、原收件人及当前 UID 的原 lot/义务/投递 `seller` 分配必须完全一致，分配须为 `unknown`，lot 来源须为 `collected` 且用途仍为 `seller`，原预留命令与资金分录必须存在且匹配。货款冻结载荷按生成方两代口径核对。写明装备名前的旧载荷只有 `reference` 与 `amount`。带 `item_name` 的新载荷，名称必须等于该义务对应装备行的冻结名称。

历史尝试保留，旧尝试关联的人工接受独立记录。被 Admin 对账为失败、且其后再无变化的投递也可用同一入口更正（预览 `corrects_admin_failure=true`）。Sent 分钟须在投递激活后、失败结论前，早于当前尝试时须接受旧尝试关联。原失败命令与审计保留，履约从 failed 恢复正常对账。活跃领取、退休损失投递、已有成功、已返还资金或付款提醒以外的恢复动作均拒绝。

Admin 判失败之后仍可更正的投递，Worker 会在看到对应邮件时读取一次详情作为证据。维护只匹配该轮已读到的 Sent 条目，列表读取失败、未完整取得本轮覆盖范围或在可见条目中命中多封时跳过。人工对账投递优先使用原有的轮转和恢复预算，失败投递使用剩余额度。每个投递与 MID 只能读取一次，已有观察直接跳过，读取失败或取消也不重新获取。观察在当前 fence 下保存，阻止重排，投递和履约仍停在失败状态。超出可见范围、更正成功或不再是当前派发的投递退出补采范围。补采未能取得实见编号时，未领取的装备仍无法确认。

提交追加不可变人工确认，使用独立 `sent_operator_confirmed_v1`，不冒充 `sent_exact_payload_v1` 或设置自动 `sent_verified`。持久证明必须与冻结尝试、MID 绑定及当前投递一致，单独 metadata 标签不能赋予证明能力。Admin 仅填写远端引用仍不能确认主动 Send 成功。原义务与结算金额保持：装备确认后原履约恢复，由 Worker 继续取得真实收取证明、经资金 owner 记账并放行原冻结卖方货款；现金确认则与自动恢复共用资金 owner，在同一事务把原未知支出分配变为 `spent` 并追加一次原投递的支出分录，再恢复正常履约对账，不创建新付款、资金来源或收款凭据。原投递已被系统退件绑定（退件案件已建立）时，邮件已经退回，人工确认与自动恢复都只收口投递与资金占用，不把履约改回等待领取，履约仍归退件案件处理（见[docs/guide/mail-flows.md#结算退件](mail-flows.md#结算退件)）。人工确认不证明收件人已领取；现金金额仍完整附在原已发邮件中。

预览、提交和重放分别输出 `preview`、`committed`、`replayed`。结果未知时保持原命令 ID、证据和全部参数重放核对，不能换 ID 或混入最新预览版本。

### 未寄出货款与退款的资金占用释放

卖方货款或买方退款过发送授权时已占用资金分配。之后投递失败，分配一律记为未知占用，在 `strict_cash` 账户下还会让同账户的其他现金外发延期。其中一类可以确定没有寄出：投递 Worker 在发送围栏内写下了 `failed`，并且结果元数据里 `write_started` 与 `outcome_unknown` 都是明确的 `false`（例如发信前的本地校验或配置错误）。运维可用 `auction-cli settlement release-unsent <DELIVERY_UUID>` 只读预览，再以 `--execute`、稳定命令 ID、当前 fencing 版本、操作者、原因与逐字确认执行，参数见[apps/auction-cli/README.md#未寄出投递的资金占用释放](../../apps/auction-cli/README.md#未寄出投递的资金占用释放)。

命令在同一事务内把原分配恢复为可用、把旧投递永久退役（`failed/funding_released_unsent`，fence 加一，不能再重试、对账或人工确认），并把义务的履约重置为下一派发编号。之后由履约 Worker 换新投递身份重寄给原冻结收件人，新投递重新经过资金门；命令成功不代表款项已寄出。这次补寄占用派发编号，计入该义务按派发编号冻结的补寄上限（见[docs/guide/mail-flows.md](mail-flows.md)的结算退件一节）。

由退件案件授权的补寄同样可以释放。被释放的派发永久退役后，案件沿释放链结束：从它授权的派发出发，经每条释放事实找到其授权的后继派发，连续多次释放就一直跟到最后一条；这条链尾派发的可信寄出证明成立时案件转为已补寄，证明强度与未经释放时相同。链尾尚未寄出、失败或结果未知时案件保持待补寄；别的案件授权的派发或别的义务上的派发得证都不结束本案。案件记录的授权编号、派发历史与释放事实都不改写，结案事件记录实际得证的派发。一条案件之后最多跟随 32 次连续释放，超过后案件保持待补寄，交维护者处理。

以下情形不在范围内，预览会列出阻断码，执行被拒绝：

- 结果未知（`manual_reconcile`）或缺少上述两个键的投递：按可能已寄出处理，仍只能等邮箱维护的自动 Sent 恢复或提交人工 Sent 证明；经核实确未寄出、Sent 里也没有邮件的这类投递目前没有出口，命令不接受操作者声明。
- 已有 Sent 观察、远端引用或退信编号，或已被退件案件、资金返还、装备损失绑定的投递。
- 异世界付款载体、寄售合同义务，以及不是义务当前派发的旧投递。

准入条件、写入的事实与表结构见[docs/contracts/database.md#结算资金恢复与投递](../contracts/database.md#结算资金恢复与投递)的 `settlement_unsent_releases`。恢复升级前备份之前须清点释放事实，见[ops/deploy/RECOVERY.md#程序回退](../../ops/deploy/RECOVERY.md#程序回退)。

### 装备损失人工处置

main 已结算成交的装备在实际寄出前损失时，运维可通过 `auction-cli settlement equipment-loss <LOT_UUID>` 只读预览，再以 `--execute`、稳定命令 ID、操作者、原因、资金账户、三项预期版本、冻结卖方金额与逐字确认记录人工处置。操作步骤与完整参数见[apps/auction-cli/README.md#装备损失人工收口](../../apps/auction-cli/README.md#装备损失人工收口)。资格由结算 owner 在同一 Serializable 事务内校验：原装备 COD 必须停在库存读取失败的人工核对状态，全部尝试都明确未开始外写，且没有既有收款、活跃领取或冲突恢复/资产操作。Sent 中未找到邮件或单条 `write_started=false` 不能替代这些完整约束。

操作者明确声明装备已损失，并承担买方线下补偿责任；这项声明不证明补偿已支付。系统追加独立人工处置事实，以 `operator_equipment_loss_v1` 证明收口原付款履约，不冒充 Sent 邮件或真实 COD 收款。此入口只支持已就绪的 `record_only` 资金账户，拒绝 `strict_cash`；操作者承担的买方金额与既有补偿按原冻结结算分配，不记为真实 `collected_payment`，不改写原结算金额、策略或补偿流水。

命令在同一事务内终结原投递为 `failed/equipment_destroyed`、收口买方退款执行责任与恢复记录，并解除原 `SellerPayout` 的阻塞。恢复 `stage=completed`、`resolution=NULL`：不再催款、退款或重列，不拉黑买家，也不触发成交撤销冲正。原损失投递永久退休，Admin 对账/重试不能将它复活。卖方仍按原冻结金额通过正常履约工作项与真实邮件支付，人工处置成功并不表示卖方已经收款。

默认 JSON 的 `outcome=preview` 只是只读投影；实际提交返回 `committed`，原 ID 同参数重放返回 `replayed`。结果未知时保持命令 ID、原因、账户、版本和金额等全部原参数重放，由命令账本判定；不能换 ID 或将新预览的版本混入原请求。

## Bot 内部履约与资金账户

当义务的收件人就是 Bot 自己（例如 Bot 账号作为卖家寄售、或作为买家竞得）时，给自己寄信没有意义，也无法从 Sent 取得收款证据。此时履约走**内部分支**：在一个事务内直接满足原义务，同时记录资金用途、审计与依赖解除，不产生 outbox 投递。

| 原义务 | 内部动作 | 需要装备在库 | 需要资金账户 |
| --- | --- | --- | --- |
| `UnsoldReturn`、`WithdrawnReturn` | 直接留存（KeepUnsold） | 是 | 否 |
| `WinnerEquipmentCod`、`WinnerPaymentCarrierCod` | 购买（Purchase） | 是 | 是 |
| `WinnerEquipmentHandoff` | 交接（Handoff） | 是 | 否 |
| `SellerPayout` | 卖方货款留存（RetainSeller） | 否 | 是；全库没有资金账户且原付款已有领取证明时直接留存，见[开户前提](#开户前提旧成交的货款与退款) |
| `BuyerRefund` | 退款（Refund） | 是 | 是 |

内部身份分支使用当前远端账号 UID、玩家名称与联合证据，并核对配置的 Bot 名称；配置名称不能替代最终的同账号证明。联合证据需要 MoogleMail 与论坛目标资料读取能力，当前 Worker 仅在启用论坛时装配后者。内部动作只选择原义务的执行方式，不重算冻结金额，也不创建新的责任；装备持有在付款前与 isekai 交接时各自重新证明。

### 资金账户

需要资金的内部动作要求全局存在一个 Bot 资金账户（固定于 Main 世界的 Bot UID，Credits 计）。账户有两种模式，建立后不能切换：

| 模式 | 含义 | 建立方式 |
| --- | --- | --- |
| `record_only`（只记账） | 记录结算责任与真实收款，不读取 Bot 余额，不以 Bot 现金限制个人消费 | `auction-cli funds open-record-only` |
| `strict_cash`（真实现金） | 每次支出前观察 Bot 余额，只能动用对账时授权的自有额度与补偿额度；出现账实缺口时新增支出冻结 | `auction-cli funds reconcile` 对账（需专用账号声明） |

账户未建立、未对账、已冻结或资金不足时，相关内部履约保持等待，不会退化为外部邮件。

执行开户或对账写入前必须停止 Worker，并确认全部程序已同版升级：账户一经建立（`ready` 或 `frozen`），所有现金 Send 都必须经过资金门，而 CLI 构建自带的现金门能力只证明当前构建已接线，不能证明线上 Worker 的版本。写入命令取得与 Worker 相同的邮件/论坛凭据所有权并持有到提交结束，期间独占邮件 owner。

建立与对账步骤（只读 `preview` 不访问远端）：

1. `auction-cli funds preview --uid <UID>`：只读查看账户状态、责任投影、阻断项、`preview_digest` 与确认短语模板。
2. 选择模式：
   - 只记账：`funds open-record-only`，携带 `--expected-version 0`、`--preview-digest` 与 preview 给出的确认短语。
   - 真实现金：`funds reconcile`，声明 `--proprietary-credits`、`--compensation-credits`、`--dedicated-account` 与确认短语。
3. 输出 `committed` / `replayed` 才算完成；`outcome_unknown` 时用同一命令 ID 与参数重新执行以核对，不要换 ID。

参数细节见[apps/auction-cli/README.md#bot-资金](../../apps/auction-cli/README.md#bot-资金)。

#### 对账模式与解冻

`funds reconcile` 按命令意图分三种模式，各自的阻断范围不同（预览 `blocks` 按意图列出，审计 `auction.funding.reconciled` 的 `mode` 记录实际模式）：

| 模式 | 条件 | 阻断范围 | 写入 |
| --- | --- | --- | --- |
| 开户（`open`） | 尚无账户 | 预览的全部阻断项 | 建账户并写入 opening 来源 |
| 追加额度（`add_funds`） | 已有账户，`P > 0` 或 `C > 0` | `blocks.add_funds`：结构性、证明类与未认证寄售成交的阻断项；已外发未入账的拍卖 COD 及其召回派生项、只在开户时成立的旧责任前提不挡 | 写入新的 opening 来源，并为每笔已外发未入账的拍卖 COD 登记收款预留；观察现金须不低于 `cash_floor.add_funds_base + P + C`（基数含本地已分配额、待隔离的旧责任与 `collection_reserve`） |
| 零额复核（`reverify`） | 已有账户，`P = C = 0` | 只有结构性阻断项（`blocks.reverify`：结果未知的资金占用、无法归属的责任等）；已外发未入账的 COD、未认证的寄售成交不挡 | 观察现金不低于 `cash_floor.reverify` 时账户回到 `ready`；仅当全部阻断项为空、容量足够且存在待隔离旧责任时才写入隔离来源，否则只改状态、不写来源，待隔离额记在审计的 `deferred_isolation`，被放过的阻断项记在 `suppressed_blockers` |

- **冻结后的解冻**：账户因账实缺口冻结（实收入账或对账时现金不足）后，补足 Bot 现金，停止 Worker，在新预览上执行 `funds reconcile --proprietary-credits 0 --compensation-credits 0`。已外发、买家可能已付款的 COD 不再挡住解冻；解冻后 Worker 用原实收命令入账并继续寄出卖方货款。解冻前先按[ops/README.md#bot-资金账户解冻前清点](../../ops/README.md#bot-资金账户解冻前清点)的清点 SQL 确认将入账并外发的成交。现金仍不足时命令提交但账户保持冻结（CLI 以 5 退出）。
- **追加额度（含补偿额度）可以在 COD 在途时执行**：实收入账只接受晚于 opening 来源寄出的付款邮件，但追加额度会把预览 `collection_reserve_lots` 列出的每笔已外发未入账拍卖 COD 按面额从观察现金里预留，并与新来源同事务登记为收款预留事实；登记过的付款不受这条新来源的寄出边界限制，其余付款照旧。所需观察现金 = `cash_floor.add_funds_base + P + C`，基数已含全部在途拍卖 COD 的面额（买家尚未付款的也计入，取上界）：买家已付的面额本来就在余额里，未付的部分要求 Bot 另有等额现金，不够时命令以 `Unavailable` 回滚、不写入，等更多买家付款后再试。付款投递没有寄出时刻、COD 面额与义务不符的成交仍以 `Unproven` 挡住追加，未认证寄售成交同样（`blocks.add_funds` 列出原因）。`C` 不得超过 `unfunded_compensation`。
- **补偿额度不足时的操作**：补偿额度不足的成交其 COD 已外发、买家已付款时，实收因补偿额度不足持续回滚（`Unavailable`），系统不会自动处理，出口是显式追加补偿额度。步骤：先按清点 SQL 确认将入账并外发的成交 → 停止 Worker → `funds preview`，确认 `blocks.add_funds` 为空，读取 `unfunded_compensation`、`cash_floor.add_funds_base` 与 `collection_reserve_lots` → 确认 Bot 现金不低于 `add_funds_base + C` → `funds reconcile --proprietary-credits 0 --compensation-credits C` → 启动 Worker。**提交后仍须确认实收已入账**：Worker 下一轮重试用原实收命令入账；仍未入账时按日志 target `auction::settlement::funding_diagnostics` 的 `funding_receipt_*`、`funding_graph_unproven` 与 `funding_graph_successors_conflict` 拒绝码定位。恢复记录的阻断只来自寄送失败的付款提醒（零资产）时，它不挡追加，也不挡追加后的实收，入账后由恢复推进收口提醒；提醒结果未知时预览仍把它归为证明类、挡住追加（`blocks.add_funds` 非空），要等提醒动作落定才解除：这封提醒的 Sent 寄出证明成立（自动恢复，或在 Admin 投递详情选择已记录的 Sent 证据）后动作被观察完成，或在投递台“对账重试”重新排队并等它落定（重试可能把提醒寄给已付款的买家），之后重新预览并追加；只把该投递判为失败不改恢复动作与阻断，追加仍被挡。补偿需求在结算后才产生，`--compensation-credits` 不能预先追加（超过预览的 `unfunded_compensation` 即被拒）。含收款预留的版本部署后，此前取得的预览摘要与确认短语须重新生成。仍会永久或长期留在 `blocks.add_funds` 里的记录（除另有说明外都没有系统内出口，登记给维护者处理；除最后一类外都只挡开户与追加额度，零额复核与解冻不受影响）：买方退款尚未付清的重挂阻断（已注资、已有放行时刻、退款仍在正常流程中的，买家领取退款后自动转为提示，不需登记；退款转人工或失败的才需人工处理）、退件留箱结案的重挂阻断、开户前收款的未注资旧成交上的重挂阻断、没有放行时刻的升级前重挂阻断存量（均为 `lot:<ID>:recovery_blocked`）；原 COD 被 Admin 判失败、未达退回上限而带 `cod_delivery_admin_failed` 的成交（`recovery_blocked` 连同该付款与原投递的四条阻断）；原 COD 被判失败、已由 Admin 确认撤销，但原投递当前 fence 上没有 `admin_failed` 处置的成交（升级前的存量，或判失败后又重新排队、在新 fence 上再次失败的）；季末后从未付款也从未退回的寄售成交（`consignment_sale:<合同>:uncertified`，季末关闭不写封闭事实，预览 `facts.consignment.uncertified_sales` 列出）；最后一类是结果未知的 isekai 付款载体留下的载体占用：本 UID 已有账户时，载体邮件的 1C 在发送前占用 `carrier` 用途的分配，发送结果未知后分配停在 `unknown`，Admin 判失败、Admin 确认 `cancelled` 与达上限自动退回都不改它，释放未寄出占用与退件返还只接受 `seller` / `refund` 用途，所以恢复收口之后该成交自身的阻断虽已消失，预览仍报 structural 类 `funding_outcome_unknown`，开户、追加额度、零额复核与解冻全部被挡，现金外发同样被资金门拦住。前三类与最后一类的只读清单（第二条同时覆盖第二、三类；能否追加一律以预览 `blocks.add_funds` 为空为准，清单只用于定位记录）：重挂阻断 `SELECT r.id, r.lot_id, r.resolution, r.blocking_code, r.refund_released_at IS NOT NULL AS released, f.execution_state AS refund_state, f.last_error_code AS refund_error, fl.uid AS funded_uid FROM settlement_recoveries r LEFT JOIN settlement_obligation_fulfillments f ON f.obligation_id = r.buyer_refund_obligation_id LEFT JOIN settlement_funding_lots fl ON fl.lot_id = r.lot_id WHERE r.stage = 'relist_pending' AND r.blocking_code IN ('relist_season_closed', 'relist_equipment_held') ORDER BY r.updated_at;`（按 `resolution` 分开读：`equipment_recovered` 的行在 `released` 为假、`funded_uid` 为空，或退款既不是 `satisfied` 也不是已领回代管（`refund_state` 为 `failed` 且 `refund_error` 为 `settlement_return_held`）时仍挡；`reclaimed` / `cancelled` 的行 `funded_uid` 为空、`refund_state` 为 `pending` 属正常形态，不挡，`funded_uid` 非空或退款已激活的才挡）；被判失败或停在结果未知的原付款 `SELECT r.id AS recovery_id, r.lot_id, r.stage, r.resolution, r.blocking_code, d.id AS delivery_id, d.status, d.failure_code, f.execution_state, f.last_error_code, EXISTS (SELECT 1 FROM delivery_dispositions x WHERE x.delivery_id = d.id AND x.fencing_version = d.fencing_version AND x.kind = 'admin_failed') AS has_admin_failed_fact, EXISTS (SELECT 1 FROM delivery_dispositions x WHERE x.delivery_id = d.id AND x.fencing_version = d.fencing_version AND x.kind = 'cod_returned' AND x.settlement_recovery_id = r.id) AS has_closure_fact, (SELECT x.reason_code FROM delivery_dispositions x WHERE x.delivery_id = d.id AND x.fencing_version = d.fencing_version AND x.kind = 'cod_returned' AND x.settlement_recovery_id = r.id) AS closure_reason_code FROM settlement_recoveries r JOIN settlement_obligation_fulfillments f ON f.obligation_id = r.payment_obligation_id JOIN deliveries d ON d.id = f.delivery_id WHERE f.execution_state IN ('failed', 'manual_reconcile') AND d.status IN ('failed', 'manual_reconcile') AND (d.status = 'manual_reconcile' OR COALESCE(f.last_error_code, '') NOT IN ('cod_returned_three_times', 'equipment_returned_to_seller', 'recovery_reclaimed', 'recovery_cancelled')) ORDER BY r.updated_at;`（按 `status` 分开读。`failed` 的行：`has_admin_failed_fact` 与 `has_closure_fact` 都为真、`last_error_code` 与 `failure_code` 相同（可同为空）、且 `resolution` 与 `closure_reason_code` 是 `reclaimed`↔`recovery_reclaimed` 或 `cancelled`↔`recovery_cancelled` 时不挡，其余仍挡。`manual_reconcile` 的行不比较 `failure_code`（收口后履约码是恢复原因码，投递码仍是结果未知的码，两者必然不同）：`execution_state` 为 `failed`、`has_closure_fact` 为真、`last_error_code` 等于 `closure_reason_code`、且 `resolution` 与之对应（另含 `returned_after_three_cod_returns`↔`cod_returned_three_times`）时不挡；`execution_state` 仍是 `manual_reconcile` 的行是尚未收口的人工对账，仍挡）；结果未知的载体占用 `SELECT a.uid, a.lot_id, a.obligation_id, a.delivery_id, a.amount, d.status, d.failure_code, f.execution_state, f.last_error_code, r.id AS recovery_id, r.stage, r.resolution FROM settlement_funding_allocations a JOIN deliveries d ON d.id = a.delivery_id LEFT JOIN settlement_obligation_fulfillments f ON f.obligation_id = a.obligation_id LEFT JOIN settlement_recoveries r ON r.payment_obligation_id = a.obligation_id WHERE a.purpose = 'carrier' AND a.state = 'unknown' ORDER BY a.created_at;`（列出的每一行都让所属 UID 报 `funding_outcome_unknown`，不论恢复记录是否已收口）。含这两项判定的版本部署后预览摘要同样改变，须重新 `funds preview`。
- **与寄售止售的先后**：追加额度前先关闭寄售购买并等未认证成交全部认证或封闭；购买与带额对账并发时由数据库串行化保证恰有一方按对方提交后的事实重判，不会留下边界早于新来源的未认证成交。
- **冻结期间已判违约的成交**：冻结拖过付款期限与宽限期后，买家已付款的 COD 会被判违约，召回因原邮件已无召回入口在写入前确定失败，恢复记录留下 `recovery_delivery_failed`。这种阻断不挡解冻，也不挡解冻后的实收入账：入账后恢复记录照常推进，召回以 `recovery_recall_payment_observed` 收口、阻断码清空。放行只限两种形态，都只对付款实收、只在付款逾期阶段：一是没有人工核对指针，每个失败的恢复动作都是确定未外写的召回；二是阻断只来自本记录的零资产付款提醒——提醒寄送失败或结果未知，它的投递按来源、模板与载荷可证明属于本记录且不带 Credits、COD 与附件，阻断码与人工核对指针正是某个失败或转人工动作的投影，同一记录失败的召回仍须是确定未外写的，尚未落定的召回没有投递或投递还没进入发送。第二种形态另要求付款邮件没有已入站而尚未被恢复消费的系统退件：提醒结果未知时人工核对指针属于提醒，退件不会被自动消费，记录带着这封退件停在逾期阶段，此时实收被拒；在投递台重试或对账这封提醒、清掉指针后，退件照常被消费并转入回收。召回结果未知、召回投递已在途或已成功（无论动作是否已被观察完成）、证据不符、退件归属不明、带资产的动作失败、没有投递的转人工提醒等其他恢复阻断仍挡实收，先按各自的流程收口。召回与买家付款相撞的形态例外地要靠重试提醒收口：买家在召回写入前一刻取走并付款时，召回可能被记为成功而不会有退件到达，之后提醒失败或结果未知留下阻断，这笔真实付款的实收会因“召回已成功”被拒；出口是在投递台重试这封提醒，重试清空阻断后实收按无阻断的路径入账，代价是提醒可能寄给已付款的买家。

#### 开户前提：旧成交的货款与退款

账户一经建立，所有现金 Send 都要有对应的资金分配；开户前已经收款的旧成交没有资金记录，它的货款或退款在开户后付不出去。因此首次开户（两种模式）要求旧成交的货款、退款已经结清，预览以下列阻断项列出未结清的 lot：

| 阻断项 | 含义 | 处理 |
| --- | --- | --- |
| `lot:<ID>:legacy_seller_unsettled` | 付款已收，卖方货款还没有寄出证明 | 等 Worker 寄完；失败或结果未知的先在投递台重试、对账或用 Sent 人工证据确认；被退回的先在退件台结案 |
| `lot:<ID>:legacy_refund_unsettled` | 付款已收，退款已就绪但还没有寄出证明 | 同上 |

- 结清只认：履约已满足、邮件已寄出并有寄出证明（收件人尚未领取也算）、退件已领回代管或留箱结案、成交已被恢复流程收口。只是状态显示成功而没有寄出证明的投递不算。
- 开户还要求没有已外发未入账的 COD（`payment_collection_unclosed`），所以应先停止新场次、等旧货款寄完，再开户。
- 开户预览出现提示 `lot:<ID>:legacy_resend_unfunded` 时仍可开户：这笔货款或退款当前算已结清（已寄出未领取，或已领回代管），但开户后若被退回或仍在代管，退件台不授权再寄或补寄（`obligation_ineligible`，见下面退件台一条），只能领回代管或留箱结案；已寄出尚未领取的照常由收件人领取。开户前应知道这些 lot 之后可能需要人工处理。
- 已有账户的库不产生上述阻断项；预览以提示 `lot:<ID>:legacy_unfunded_after_opening` 列出仍付不出去的旧货款与旧退款，目前只列出，没有系统内出口。
- 退件留箱结案的旧货款或退款以提示 `lot:<ID>:legacy_inbox_liability` 列出：钱在 Bot 收件箱的邮件里，不计入隔离额。
- Bot 自己是卖家的旧成交不需要寄信：全库还没有任何资金账户（`ready` 或 `frozen`）、且原付款已由 Sent 领取证明满足（`mooglemail_sent_collected`）时，Worker 把这笔卖方货款直接记为内部留存。留存不外发、不写任何资金事实（此时没有账本），命令账本与审计 `auction.fulfillment.internally_satisfied` 照常写入；完成后该 lot 的 `legacy_seller_unsettled` 消失，开户只隔离税额。这一步在升级后由 Worker 自动完成，开户前等它做完即可，升级前的清点见[ops/README.md#未开户库内部留存的升级前清点](../../ops/README.md#未开户库内部留存的升级前清点)。付款不是领取证明、或已有其他账号的资金账户时不留存，保持等待。
- 已有账户的库里，Bot 自己是卖家的旧成交的货款留存与旧成交的退款（内部退款，以及外部买方退款在生成投递前的资金划转）同样没有资金记录：它们保持等待（资金诊断日志 `safe_kind=legacy_lot_unfunded`），不改任何资金事实，外部买方退款此时不会生成退款投递，义务停在待处理；这些 lot 也在 `legacy_unfunded_after_opening` 提示里列出。
- 退件台对原派发从未占用资金分配的现金退件只允许领回代管或留箱结案，不授权补寄（`obligation_ineligible`）。所以开户前收款的旧货款、旧退款被退回或代管后，“再寄”在退件台就被拒绝，不会产生新的派发，也就不会有投递走到资金门；排查时看退件案件而不是资金门，预览的两条提示不变。

阻断项的类别、提示与预留的完整口径见[docs/contracts/database.md#资金预览的阻断类别预留与提示](../contracts/database.md#资金预览的阻断类别预留与提示)。

## 运维入口

| 位置 | 用途 |
| --- | --- |
| Admin “结算报表” | 按世界与期号查看结算报告（金额、义务、履约证据）与恢复报告，确认恢复动作 |
| Admin “投递队列” | 释放、重试、人工对账投递 |
| Admin “结算退件” | 按案件处理被拒收或过期退回的货款、退款与流拍/撤拍寄回：领回并补寄、领回后代管、从代管补寄、留箱结案，核对或重新核验隔离记录 |
| Admin 仪表盘 | 履约、投递、恢复积压与告警 |
| `auction-cli mail inspect-sent` | 只读核对撤拍退回邮件在 Sent 中的状态 |
| `auction-cli funds …` | Bot 资金账户 |
| `auction-cli settlement equipment-loss` | 装备实际寄出前损失的只读预览与受审计人工处置 |
| `auction-cli settlement confirm-sent` | 原生 Sent 人工证据的只读预览与受审计确认 |
| `auction-cli settlement release-unsent` | 系统已证明未开始外写的货款、退款投递：只读预览与受审计的资金占用释放、换身份补寄 |
