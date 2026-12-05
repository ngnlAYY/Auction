# auction-test-support

[docs/README.md](../../docs/README.md) · [docs/development.md#测试](../../docs/development.md#测试) · [crates/auction-integrations/README.md](../auction-integrations/README.md)

只进 `dev-dependencies` 的外部服务替身：在 IPv4 回环临时端口上用脱敏的真实页面回放 MoogleMail 与 E-Hentai 论坛，并按脚本回放寄售装备来源（hvdata）响应，让真实 HTTP 客户端在测试中走完整的请求、解析与错误分类路径。不连接真实账号，不进入任何发布二进制。

## 接口

| 接口 | 说明 |
| --- | --- |
| `mooglemail::MailDouble` | `start()` 绑定 `127.0.0.1:0`；`endpoint()` 交给真实客户端配置，路径与查询仍由客户端自己生成。主要回放 main（`/`）与 isekai（`/isekai/`）下 `s=Bazaar&ss=mm` 的列表、详情与写信页（含寄售派生详情页 `mid` `900001`–`900014` 与 `910001`），以及离线身份页（`/?s=Character&ss=eq` -> `consign-identity-main.html`、`/isekai/?s=Character&ss=eq` -> `consign-identity-isekai.html`）；Item Shop 余额页（`/?s=Bazaar&ss=is`、`/isekai/?s=Bazaar&ss=is`）与装备页（`/equip/`、`/isekai/equip/`）均无静态页面语料，只回放注入的账号状态故障或超时（其余返回 501） |
| `MailDouble` 状态操作 | `set_fault`；`set_return_receipt_unread` 让唯一同时有 Inbox/Read 详情的 MID 3125357 在两个列表间移动；`remove_sent`/`restore_sent` 让一封邮件从 Sent 列表与详情中消失或在 POST 之后才出现，`reveal_sent_on_write(mid)` 让已采集的 Sent 邮件在下一次成功写 POST 之后才出现；`stage_credits_on_attach()` 开启附 Credits 的 compose 暂存回放（页面由已脱敏语料派生，默认关闭）；`set_captured_pages_complete` 把已采集的最后一页按真实末页结构回放，供需要完整枚举的测试显式开启；`script_take_mail(mid, 领取前页, 领取后页)` 登记一封由调用方提供页面的待领取邮件，`script_return_mail(mid, 退回前页, 退回后页)` 同理登记待退回邮件，`script_read_list(world, 首页)` 登记一个世界由调用方派生的 Read Mail 首页（按真实末页结构结束分页，供隔离重读先在列表定位原信），`delay_next_take(d)` 让下一次领取 POST 迟到完成（到达只登记、延迟响应，领取在下一次读取该邮件的响应生成之后才生效），`complete_deferred_take()` 让已登记的迟到领取立即生效；`hold_responses()` 让此后到达的请求照常登记（计入请求、Cookie 与在途数）后挂起，直到返回的 `ResponseHold` 被 `release()` 或 Drop，用来确定性地让一个物理请求停在远端处理中 |
| `MailDouble` 观测 | `read_requests()`、`write_requests()` 分别统计 GET 与 POST（结果未知的写入也计一次）；`requests()` 按到达顺序返回方法与路径查询，包括不支持的路由；`max_concurrent_requests()` 返回同时处理中的最大请求数，用于证明同一账号的物理请求没有重叠；`take_counts()` 返回登记邮件被真正取走附件的次数与收到的领取 POST 数，`return_counts()` 返回真正退回的次数与收到的 Return POST 数；`request_cookies()` 按到达顺序返回请求的 Cookie 头 |
| `mooglemail::Fault` | `AccountBusy`、`SlowAccountBusy(d)`（延迟后返回同一账号忙标记，模拟慢请求在途期间才打开熔断窗口）、`CookieInvalid`（登录跳转）、`Timeout(d)`、`DetachedDelay(d)`（远端在独立任务里处理到延迟结束再按原路由回应，客户端断开不提前结束处理，在途计数保持到延迟结束；证明调用方取消后、延迟短于客户端超时时，紧接的请求不与远端仍在处理的请求重叠）、`ProtocolDrift`、`DetailProtocolDrift`/`DetailRateLimited`/`DetailAccountBusy`（只作用于邮件详情，身份页与列表照常回放）、`WriteResultUnknown`、`InsufficientPostage`、`MissingRecipient`、`WriteSucceeded`（脱敏的真实发送成功页）、`SlowWriteSucceeded(d)`（只延迟写入，模拟停机时仍在途的发送）、`StateLockLimited`（读写都只返回客户端已识别的 HV 状态锁限流正文）、`StateLockLimitedTooManyRequests`（同一限流正文配 429 状态码） |
| `hvdata::EquipmentDouble` | `start(装备编号, isekai, ResponseScript)` 只监听 IPv4 回环，对固定的三个装备请求参数回放脚本指定的状态码、头与分块（`Chunk` 可延迟或中断正文）；`endpoint()`、`address()`、`requests()`（只记 `RequestCheck` 标志，不含 URL、头值或凭证）；`EQUIPMENT`、`NOT_FOUND`、`MISSING_PARAMETER` 是脱敏样本常量 |
| `forum::ForumDouble` | 同样只绑定回环。回放主题 302133（默认只挂第 0 页，其余分页须用 `set_topic_page` 显式提供）、PM 已发送列表（默认只挂第 0 页，`set_pm_sent_page` 可覆盖第 0 页或显式提供 `st>0` 分页）与详情 1558026、登录页与主世界战斗页；`set_pm_payload` 在真实 PM 结构中替换标题与正文；`write_requests()`、`requests()` 同上 |
| `forum::Fault` | `CookieInvalid`（返回真实登录页）、`ProtocolDrift`、`Timeout(d)`、`DeletedPost`（移除帖子正文）、`WriteResultUnknown`（只对已知的回帖与 PM 写入路径生效）、`Battle`（返回真实主世界战斗页；`ForumDouble` 收到 MoogleMail 列表请求时只回放这一种故障，正常邮件内容归 `MailDouble`） |

## 行为约定

- 故障持续生效，直到测试用 `set_fault(None)` 清除，不会被某次请求消费掉。
- 未采集的页面、分页、详情与写入成功页返回 `501 Not Implemented`，不复制或编造内容；页码或偏移量无法解析、论坛查询参数重复时返回 400。
- Item Shop 余额页与装备页 GET 计入 `read_requests()`，只对 `AccountBusy`、`SlowAccountBusy(d)`、`StateLockLimited`、`StateLockLimitedTooManyRequests`、`CookieInvalid` 返回与邮件路由相同的注入响应；`Timeout(d)` 延迟后仍返回 501，其余情况一律 501（不编造余额页或装备页）。
- 只有 MoogleMail 有真实发送成功页。论坛回帖与 PM 的写入成功页没有语料，除注入的未知结果外，论坛 POST 一律返回 501。
- 登记的待领取邮件只回放调用方提供的两份页面，不属于替身自带的回放类别：页面由调用测试从已脱敏的真实语料派生并在测试里写明派生方式（例如 `crates/auction-integrations/tests/returned_take_timing.rs`：领取后页取自 `crates/auction-integrations/tests/fixtures/mooglemail/taken-3125358.html`，领取前页另按 `crates/auction-integrations/tests/fixtures/mooglemail/sentdetail-3125364.html` 的附件列表结构写入现金附件与领取按钮），替身只按远端状态切换页面并保证附件至多被取走一次。
- 替身 drop 时中止监听任务，测试不会遗留后台服务。内部状态锁中毒或常量 selector 解析失败时直接 panic：本 crate 只进测试进程，`crates/auction-test-support/src/lib.rs` 因此放宽了 `clippy::expect_used`。

## 语料

页面在编译期从 `crates/auction-integrations/tests/fixtures/` 嵌入：

- `crates/auction-integrations/tests/fixtures/mooglemail/`：MoogleMail 列表、详情、写信页（`manifest.toml`）、寄售派生详情与身份页（`consign-*.html`），以及不在生成清单内的发送成功页 `compose-success.html`。
- `crates/auction-integrations/tests/fixtures/forum/`：公开论坛主题、登录页、论坛私信与主世界战斗页（`manifest.toml`）。

来源、脱敏方式、派生规则、`ci/fixtures/sanitize_mooglemail.py` 的人工替换步骤与 `--check` 前提见[crates/auction-integrations/tests/fixtures/README.md](../auction-integrations/tests/fixtures/README.md)。新增回放类别必须先补充获准的脱敏语料，不能用合成页冒充真实页面。

## 使用方

- `crates/auction-integrations/tests/mooglemail_double.rs`
- `crates/auction-integrations/tests/forum_double.rs`
- `crates/auction-integrations/tests/mooglemail_maintenance_contention.rs`
- `crates/auction-integrations/tests/returned_take_timing.rs`
- `crates/auction-integrations/tests/consignment_envelope.rs`
- `crates/auction-integrations/src/clients/mooglemail/sender/baseline/tests.rs`
- `crates/auction-integrations/src/clients/mooglemail/client/reads/lists/sent.rs`
- `crates/auction-integrations/src/clients/mooglemail/client/request/tests.rs`
- `crates/auction-integrations/src/clients/mooglemail/gateway/internal/compose.rs`
- `crates/auction-integrations/src/clients/mooglemail/transport/delivery/tests.rs`
- `crates/auction-integrations/src/clients/mooglemail/transport/delivery/notice/tests.rs`
- `crates/auction-integrations/src/clients/mooglemail/transport/delivery/consignment_dispatch/tests.rs`
- `crates/auction-integrations/src/credentials/mail_check.rs`
- `crates/auction-integrations/src/equipment/hvdata/tests/`（`guards.rs`、`transport.rs`、`wire.rs`，使用 `hvdata::EquipmentDouble`）
- `crates/auction-integrations/src/equipment/reader/tests.rs`
- `apps/auction-worker/src/bootstrap/shutdown/tests.rs`
- `apps/auction-worker/src/bootstrap/mail/consignment/dispatch.rs`

各用例覆盖的场景与仍缺替身的范围见[docs/development.md#测试](../../docs/development.md#测试)。

## 源码结构

- `crates/auction-test-support/src/lib.rs`：暴露 `forum`、`hvdata`、`mooglemail` 三个替身模块。
- `crates/auction-test-support/src/mooglemail/`：MoogleMail 回环替身、故障注入、寄售与身份页夹具映射及阶段化暂存状态机。
- `crates/auction-test-support/src/forum/`：E-Hentai 论坛回环替身、分页与 PM 负载注入。
- `crates/auction-test-support/src/hvdata/`：hvdata 装备响应脚本化回放替身。
