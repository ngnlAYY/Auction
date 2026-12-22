# web

[docs/README.md](../docs/README.md) · [web/public/DESIGN.md](public/DESIGN.md) · [web/admin/DESIGN.md](admin/DESIGN.md)

Public 与 Admin 两个浏览器应用的 TypeScript 源码、构建配置与编码规则。两个应用都是纯客户端渲染的单页应用，用 SolidJS 2.0 编写，由 Vite 打包；两端的产物都经后端各自的 `web-embed` 内嵌分发。

本文是 `web/` 下全部代码的规则来源。业务规则、路由与数据契约仍以[docs/contracts](../docs/contracts)与[docs/business-rules.md](../docs/business-rules.md)为准。

## 目录

| 目录 | 导入名 | 职责 | 不得越过的边界 |
| --- | --- | --- | --- |
| `web/contracts` | `@auction/contracts/…` | 与后端 `auction-contracts` 一一对应的 DTO 类型与运行期 schema | 不依赖 Solid，不访问 DOM，不含页面逻辑 |
| `web/shared` | `@auction/web-shared/…` | 两端通用、无业务偏向的浏览器能力：响应式内核、传输、存储、定时、路由、i18n 装配与通用组件 | 不出现业务键名、业务路由与业务文案 |
| `web/public` | 包内相对路径 | Public 应用的入口、API 封装、页面、交互与译文装配 | 不导入 `web/admin`；跨包只用登记的别名 |
| `web/admin` | 包内相对路径 | Admin 应用的入口、API 封装、页面、交互与译文装配 | 不导入 `web/public`；跨包只用登记的别名 |
| `web/tooling` | 包内相对路径 | 构建配置、构建期类型声明、包边界检查脚本与测试用 Solid 渲染辅助 | 不进入浏览器产物 |

- 包内用相对路径导入，跨包只能用[web/tooling/boundary-rules.ts](tooling/boundary-rules.ts)里登记的别名；`web/contracts` 与 `web/shared` 互不反向依赖页面包。
- 每个包的源码都在自己的 `src/` 下。目录名按职责命名，不用 `common`、`helpers`、`shared`、`misc`、`utils`。
- 运行期依赖只有 `solid-js`、`@solidjs/web`、`valibot` 与 `@fluent/bundle`。新增依赖要先得到维护者同意。

## 命令

工具版本由仓库根的 `mise.toml` 固定，依赖由 `web/bun.lock` 固定。下表命令除注明“仓库根”外均在 `web/` 下执行。门禁使用已安装的 `web/node_modules`，自身不安装依赖、不联网；首次或锁文件变化后先在仓库根运行 `mise run web-prepare`。该任务安装成功后写入 `web/node_modules/.auction-prepared` 凭据，发布构建只接受凭据相符的依赖；直接运行 `bun install` 不会写凭据，随后的构建会被拒绝。

| 命令 | 作用 |
| --- | --- |
| `mise run web-prepare`（仓库根） | 按锁文件执行 `bun install --frozen-lockfile` 并写入依赖准备凭据，是唯一会安装 Web 依赖的入口 |
| `mise run web-check`（仓库根） | 依次运行 `bun run typecheck`、`bun run lint` 与包边界检查，已包含在 `mise run verify` 中 |
| `mise run web-test`（仓库根） | 在 `web/` 下运行 `bun run test`，不并入默认门禁；CI 的 `test` 作业运行它 |
| `bun run typecheck` | 检查四个包、构建脚本与测试配置。`typecheck:contracts`、`typecheck:shared`、`typecheck:public`、`typecheck:admin`、`typecheck:tooling` 与 `typecheck:test` 分别只检查各自范围 |
| `bun run lint` | Biome 的格式与静态规则检查，不写文件 |
| `bun run test` | 单元测试（`bun test`）；测试文件与被测模块同目录，以 `.test.ts` 结尾 |
| `bun run format` | 按 Biome 规则改写格式并应用安全修复 |
| `bun run build:public` | 生产构建，产物写入 `target/web/public/public` |
| `bun run build:admin` | 生产构建，产物写入 `target/web/admin/public` |
| `bun run dev:public` | 启动 Public 开发服务器；`/favicon.ico` 由仅对 `serve` 生效的插件映射到共享 SVG |
| `bun run dev:admin` | 启动 Admin 开发服务器；`/favicon.ico` 同样映射到共享 SVG |

包边界由 `web/tooling/check-boundaries.ts` 用 TypeScript 编译器解析语法树检查，规则见上文目录表：`contracts` 不导入其他三个包，`shared` 只可导入 `contracts` 与自身，`public`/`admin` 互不导入且只能再导入 `contracts` 与 `shared`，四个包都不导入 `web/tooling/**`（例外：测试文件可导入[web/tooling/boundary-rules.ts](tooling/boundary-rules.ts)的 `TEST_TOOLING_MODULES` 点名的测试辅助）、`web/` 里四个包之外的源码，以及仓库里 `web/` 之外的源码。说明符只接受闭集：相对路径（`./`、`../` 开头，或表示目录入口的 `.`、`..`）（含反斜杠的路径违规）、[web/tooling/boundary-rules.ts](tooling/boundary-rules.ts)中登记的 `@auction/contracts/*` 与 `@auction/web-shared/*` 两个别名、`web/package.json` 的 `dependencies`/`devDependencies` 中登记的第三方包（含子路径），以及测试文件里的 `node:`/`bun:` 内置模块。跨包只能用登记的别名，相对路径跨包同样违规；别名只允许登记在 `web/tsconfig.base.json`，其他 tsconfig 出现 `paths`（包括空对象）或基配置的别名表与检查器不一致时，检查器以退出码 2 失败；`web/package.json` 的 `imports` 只用于核对。

资产按归属放行：`web/shared/{assets,style}` 四个包都可引用，`web/public/{assets,i18n}` 只给 `public`，`web/admin/{assets,i18n}` 只给 `admin`。普通 `.css` 可直接引用，其他资产须带 `?raw` 或 `?url`；查询参数不改变目标路径的归属。受检源码目录不允许符号链接；允许目标在磁盘上存在时，其真实路径必须等于规范化后的词法路径，经过符号链接即违规。动态 `import()` 只接受字符串字面量或无插值模板字面量，带插值或非字面量参数报错；只有[web/tooling/boundary-rules.ts](tooling/boundary-rules.ts)的 `VIRTUAL_MODULE_TEST_FILES` 点名的测试夹具里的非字面量 `import()` 例外（`${NAMESPACE}:…` 虚拟模块；新增同类夹具优先经[web/tooling/test-solid-render.ts](tooling/test-solid-render.ts)加载，只给出源码名单与独立命名空间，不再进这张清单），其他文件与所有非字面量 `require()` 都报错；括号包裹的 `require` 仍按 `require` 识别。检查器退出码 1 表示发现越界，2 表示工具、配置、读取或解析失败；纯规则测试用 `bun test tooling/check-boundaries.test.ts`（在 `web/` 下），回归用例用仓库根的 `bash ci/checks/web-boundaries-test.sh` 运行。

除 `test` 外，脚本用 bun 直接执行 `node_modules/.bin/` 下的 `tsc`、`biome` 与 `vite`；本地工具缺失时立即以“找不到模块”失败，不经 `bun x` 临时解析或下载，也不额外要求 Node。`bunfig.toml` 的 `install.auto = "disable"` 关闭自动安装，工具或其传递依赖缺失时都不会联网补装。

## 测试支撑

- 测试文件与被测模块同目录，以 `.test.ts` 结尾；测试夹具以 `-fixture.ts` 结尾（需要被 bun 当作测试加载的夹具仍用 `-fixture.test.ts`），包边界检查把两者都按测试文件处理，可导入 `bun:` 内置模块与 `TEST_TOOLING_MODULES` 点名的辅助。
- 用例收尾只有一种机制：[web/shared/src/testing/cleanup-fixture.ts](shared/src/testing/cleanup-fixture.ts)的 `cleanupAfterTest`，登记的还原函数挂在 bun 的 `onTestFinished` 上、后进先出执行，用例通过、断言失败、抛错或超时都会执行。`stubGlobal`、`stubFetch`、`overrideContext`、`installFakeWindow`、`openRouter`、`mountReadPage`、`mountPublicPage`、`fakeFetch` 与 Admin 的 `cleanupScope().defer`、`installFixtureFetch`、`installWriteFetch` 都在创建时自行登记，用例体不再写 `try/finally`；收尾函数必须幂等，用例体可以提前手动释放。同一用例内需要“每轮独立释放”的循环仍在循环体内显式释放。
- 等待异步落定用 [web/shared/src/testing/settle-fixture.ts](shared/src/testing/settle-fixture.ts)的 `settleTurns`（宏任务）与 `settleMicrotasks`（微任务）。Public 寄售页挂载用 `web/public/src/surface/consignment/page-mount-fixture.ts` 的 `mountPublicPage`。

## 构建与发布

生产构建的输入只有仓库源码、样式与译文，根 `Cargo.toml` 的 `workspace.package.version`，以及调用方显式传入的 `AUCTION_BUILD_ID`（取值合法时作为构建号，否则退回工作区版本）。构建在入口 `index.html` 的 `<meta charset="utf-8">` 后注入 `<meta name="auction-build-id">` 与 `<meta name="auction-package-version">`（避免经 JS `define` 内联导致全站分块哈希随构建号级联变化），并经插件剥离内嵌默认 `.ftl?raw` 中的注释行与空行。构建不读取 `.env*`：`bunfig.toml` 的 `env = false` 同时关闭外层 `bun run` 与脚本内层 Bun 的自动加载，Vite 配置再以 `envDir: false` 关闭 Vite 自己的加载（Vite 8 中 `envFile: false` 已弃用）；环境文件里的 `AUCTION_BUILD_ID` 与 `VITE_` 变量都不会进入产物。发布入口固定以 `NODE_ENV=production` 调用 Vite，外部同名变量不能改变 `import.meta.env.DEV`。

发布构建经 `ci/release/web-bundle.sh` 调用时，会核对 `mise run web-prepare` 留下的 `web/node_modules/.auction-prepared` 凭据（锁文件摘要与 bun 版本），再直接调用本地 `web/node_modules/.bin/vite` 构建到临时目录，校验通过后换入 `target/web/<surface>/public`；该阶段不联网，也不自动安装依赖。首次、锁文件变化或 bun 版本变化后先运行 `mise run web-prepare`。正式发行由 tag 触发的 CI 构建；在 tag 上手动触发的仍是候选构建，包名带 `-candidate`，不可部署。

发布构建的体积预算见[ci/README.md#web-payload-体积预算](../ci/README.md#web-payload-体积预算)；发布链与 `AUCTION_WEB_STACK` 守卫见[ci/README.md#制品变体](../ci/README.md#制品变体)。共享样式与译文的变化会同时影响 Public 与 Admin，改完两端都要核对。

生产构建校验最终 HTML 恰有一个模块入口脚本，且 `data-cfasync="false"` 位于 `src` 之前。Public 与 Admin 的入口都必须以 `?url` 引入[共享 SVG](shared/assets/favicon.svg)，产物因此各有一个唯一的 `assets/favicon-<指纹>.svg`；入口 HTML 的图标链接固定为 `/favicon.ico`，生产由后端映射到该文件，开发服务器则由仅对 `serve` 生效的插件提供同样的映射。发布校验要求入口恰好有一个该图标链接、`assets/` 恰好有一个带指纹的 `favicon-*.svg`，两者缺一即失败。

Public 与 Admin 都按路由分块，并在 `rolldownOptions.output.codeSplitting` 中配置 `minSize: 4096`（收敛小于 `4 KiB` 的微型共享块）及 `locale-default`（`.ftl?raw`）、`vendor`（`solid-js`、`@solidjs`、`valibot`、`@fluent`）命名分组。Admin 的认证外壳、登录页、未决命令宿主、导航和仪表盘随入口交付，登录成功后可直接读取仪表盘数据，且入口 `web/admin/src/main.ts` 静态导入 `web/admin/assets/consignment.css`；Public 入口不静态导入寄售样式，而由寄售路由页面分块按需导入 `web/public/assets/consignment.css` 与 `consignment-account.css`。入口 HTML 的 `modulepreload` 只声明入口模块的静态依赖。页面分块（含首次设置页 `/setup`）及其按需依赖在进入对应路由时获取。

## 文件与命名

- 文件与目录一律小写连字符（`browser-lock.ts`）。有子模块的模块以 `name/index.ts` 为入口，叶子模块是单个 `name.ts`，两者不并存。含 JSX 的文件用 `.tsx`。
- 源码导入省略扩展名与 `/index`。Vite 入口配置导入共用配置时显式写 `.ts`，供 Vite 原生加载器解析。
- 每个源码文件以 `//` 注释开头说明模块职责；导出的类型、函数与组件用 `/** … */` 说明。注释与文档用中文，只写本地的不变量与理由，不复述代码。
- 类型、接口与组件用 `PascalCase`；函数、变量与非 DTO 字段用 `camelCase`；模块级常量用 `SCREAMING_SNAKE_CASE`。DTO 字段与线上 JSON 完全一致，保持 `snake_case`。
- 单个文件不超过 600 行；超过时按职责拆成子模块（`name.ts` 变成 `name/index.ts` 加若干子模块，对外导入路径不变）。不靠删除空行、合并语句或压缩注释来凑行数；接近上限就应当拆分。
- 只用具名导出与具名导入，不写 `export default`（Vite 配置文件除外），不写 `export *`。类型导入用 `import type`。

## TypeScript 规则

- 不用 `any`、非空断言 `!`、`@ts-ignore` 与 `@ts-expect-error`。类型断言 `as` 只用于已经由运行期检查证明的收窄，并在同一处写明依据。
- 不用 `enum` 与 `namespace`。闭集取值用字符串字面量联合：`type Theme = "dark" | "light";`。带数据的多种形态用带 `kind` 字段的可辨识联合。
- `switch` 覆盖联合类型时，`default` 分支调用 `unreachable(value)`（`@auction/web-shared/result`），漏掉成员时编译失败。
- “没有值”统一用 `null`。`undefined` 只表示“尚未加载”（`createTaskResource` 的结果）与组件的可选 props。
- 预期内的失败作为值返回：`Result<T, E>`、`ok(value)`、`err(error)`（`@auction/web-shared/result`）。不用异常表达网络失败、解码失败或校验失败；`try`/`catch` 只包住会抛异常的浏览器接口，`catch` 分支要么处理、要么转成 `Result`；确实可以忽略的失败（例如移除监听、释放观察器）在分支里用注释写明忽略的理由，不留没有说明的空分支。
- 整数金额、版本与序号是 `number`，取值必须是安全整数，由解码器保证。UUID 是 `string`，新 `command_id` 用 `@auction/web-shared/platform/uuid` 的 `createUuidV4()` 生成。明文环境缺少 `crypto.randomUUID()` 时使用 `getRandomValues`。
- 文本长度上限若在后端按 UTF-8 字节计，这里也按字节计：`utf8ByteLength(text)`（`@auction/web-shared/text`），不用 `text.length` 代替。
- 字符串的大小比较与排序用 `compareText(a, b)`（同一模块，按 Unicode 码点）。JS 的 `<`、`>` 与默认 `sort()` 按 UTF-16 码元比较，对 U+10000 以上的字符与后端顺序相反；相等判断仍用 `===`。
- 去除首尾空白与空白字符判定对齐 Rust `str::trim` / `str::trim_start`（不吞 `\uFEFF`），统一使用 `@auction/web-shared/text` 的 `rustTrim`、`rustTrimStart`、`isRustWhitespace` 与 `isRustWhitespaceCode`，不直接使用原生 `String.prototype.trim` 或 `trimStart`。
- 解析 JSON 文本统一用 `parseJson(text)`（`@auction/web-shared/net/wire`），不直接调用 `JSON.parse`：后者会接受超出范围的数与孤立代理项，后端的解析器会拒绝。
- 秘密值（登录 key、Cookie、口令、CSRF token、完整装备链接）不写入 `console`、错误信息、`localStorage` 与 URL。

## 响应式内核

`@auction/web-shared/reactive/*` 是全部状态代码的地基，页面代码不直接调用 `createSignal`。

| 接口 | 用途 |
| --- | --- |
| `createCell(initial)` | 本地状态。`cell()` 响应式读取，`cell.peek()` 不订阅并立即看到最近一次写入，`cell.set(value)` 写入，`cell.update(fn)` 以当前值计算新值 |
| `createMutableState(initial)` / `MutableState<T>` | 无订阅的本地可变状态，仅提供 `{ peek, set }`；用于组件内部或跨回调游标，避免无消费者时的信号分发开销 |
| `createValueMemo(compute)` | 按结构相等去重的派生值；结果与上次按值相等时不通知下游 |
| `nextGeneration(value)`（`reactive/cell`） | 读取代次与修订号的饱和自增，到安全整数上限后停住；页面不手写 `Math.min` |
| `createRefMemo(compute)` | 按引用相等（`Object.is`）去重的派生值；用于已稳定对象引用或大列表快照，避免全树深比较 |
| `@auction/web-shared/reactive/selector`（`createKeySelector`、`createKeyedMapReader`、`createKeyedRecordReader`、`createKeyedSetReader`） | 按键细粒度订阅选择器，分别对应单值相等、`ReadonlyMap`、`Record<string, V>` 与 `ReadonlySet` 成员关系，把整表或整组更新从 `O(N)` 广播降为 `O(ΔK)` 精准唤醒 |
| `createTaskScope()` | 与组件同生命周期的任务集合；`scope.spawn(async (context) => …)` |
| `createAliveFlag()`（`reactive/tasks`） | 当前作用域的存活判定，清理后返回 `false`；回执回调与 `await` 之后写状态前先判它，不手写 `let alive` |
| `createTaskResource(dependencies, task)` | 随依赖重跑的异步读取，`resource()` 取结果，`resource.state()` 取阶段。`restart()` 与本轮依赖变化合并，另有 `cancel()`、`clear()` |
| `structuralEquals(a, b)` | 按值比较 JSON 形状的数据 |

与后端字符串语义对齐的文本原语在 `@auction/web-shared/text`（排序、UTF-8 长度、`str::trim`、`str::lines`（`rustLines`）、`hasControlCharacter`、`asciiEqualsIgnoreCase`），两端不另写副本。

必须遵守的语义：

1. **组件函数体只执行一次。** 函数体里读取 `cell()` 或 `props.x` 得到的是一次性的值，之后不会更新。凡是依赖状态或 props 的值，都写成 `createValueMemo(() => …)` 或箭头函数，并在 JSX、另一个 memo 或 effect 的 compute 里调用。
2. **不解构 props。** 写 `props.lot.name`，不写 `const { lot } = props`。调用组件时传值不传访问器：`<LotRow lot={lot()} />`。
3. **写入始终通知。** `cell.set` 即使新旧值相等也会让订阅者重跑；需要“相等则不传播”时，让下游读取一个 `createValueMemo`。
4. **effect 分两段。** `createEffect(compute, apply)`：`compute` 只读取依赖并返回它们，`apply` 收到返回值后执行副作用（写状态、操作 DOM、发请求）。`apply` 里读取其他状态用 `peek()`。`apply` 可以返回清理函数。
5. **await 之后先检查存活。** 任务体每次 `await` 之后、写状态之前执行 `if (!context.alive()) return;`。请求把 `context.signal` 传给传输层。`createTaskResource` 已经替被取代的任务丢弃结果，任务体本身仍不得在 `await` 之后直接写其他状态。
6. **不使用 Solid 的异步派生与过渡机制。** 不写返回 Promise 的 `createMemo`，不用 `<Loading>`、`<Errored>`、`action`、`createOptimistic`、`isPending`、`refresh`。加载中、失败与结果未知都是显式状态。
7. **状态对象不可变更新。** `cell.update((current) => ({ ...current, page: 2 }))`，不原地修改 `cell.peek()` 返回的对象或数组。
8. **清理。** 组件卸载时要释放的资源（事件监听、定时器、观察器）在创建处用 `onCleanup` 登记；需要等首次渲染完成后再做的事（测量、聚焦）放进 `onSettled`，并从中返回清理函数。

## 组件

```tsx
// 黑名单页面：分页读取并展示被封禁的用户。

import type { JSX } from "@solidjs/web";
import { createEffect, For, Match, Show, Switch } from "solid-js";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";

/** 黑名单表格的一行。 */
function BlacklistRow(props: {
  entry: PublicBlacklistEntryResponse;
  selected: boolean;
  onSelect: (userName: string) => void;
}): JSX.Element {
  return (
    <tr
      class={["public-blacklist__row", { "public-blacklist__row--selected": props.selected }]}
      onClick={() => props.onSelect(props.entry.user_name)}
    >
      <td>{props.entry.user_name}</td>
      <td>{props.entry.reason}</td>
    </tr>
  );
}

/** 黑名单页面。 */
export function Blacklist(): JSX.Element {
  const pageNumber = createCell(1);
  const selected = createCell<string | null>(null);
  const blacklist = createTaskResource(
    () => pageNumber(),
    (requested, context) => fetchBlacklist(requested, context.signal),
  );
  const title = createValueMemo(() => t("blacklist-title", { page: pageNumber() }));

  // 换页后清除选中行，避免沿用上一页的选择。
  createEffect(
    () => pageNumber(),
    () => {
      selected.set(null);
    },
  );

  return (
    <section class="public-blacklist" aria-busy={blacklist.state() === "pending" ? "true" : "false"}>
      <h1>{title()}</h1>
      <Switch fallback={<p role="status">{t("loading")}</p>}>
        <Match when={blacklist()?.ok === false}>
          <p role="alert">{t("load-failed")}</p>
        </Match>
        <Match when={blacklist()}>
          {(loaded) => (
            <table>
              <tbody>
                <For each={entriesOf(loaded())} keyed={(entry) => entry.user_name}>
                  {(entry) => (
                    <BlacklistRow
                      entry={entry()}
                      selected={selected() === entry().user_name}
                      onSelect={(userName) => selected.set(userName)}
                    />
                  )}
                </For>
              </tbody>
            </table>
          )}
        </Match>
      </Switch>
    </section>
  );
}
```

- 条件渲染用 `<Show>`、`<Switch>`/`<Match>`，列表用 `<For>`；不在组件函数体里用 `if` 提前返回不同的 JSX。`<Show>` 与 `<Match>` 的函数子节点收到的是访问器，要调用：`{(value) => <p>{value()}</p>}`。
- 列表项有稳定标识时写 `keyed={(item) => item.id}`，回调收到的是访问器 `item()`；没有稳定标识时写 `keyed={false}`，按下标复用节点。不使用默认的按对象引用配对，否则每次重新取数都会重建整张表。
- `class` 用字符串、数组或对象形式组合：`class={["a", { "a--active": active() }]}`。不拼接字符串。
- 属性名用小写的 HTML 原名（`tabindex`、`for`、`maxlength`、`colspan`）。`disabled`、`hidden`、`checked` 等布尔属性传布尔值；`aria-*` 与 `data-*` 属性传字符串（`aria-busy={busy() ? "true" : "false"}`），不存在时传 `undefined`。
- 事件处理器写成稳定的函数：`onClick={(event) => …}`。处理器表达式只在挂载时求值一次，需要按状态选择行为时把判断写进函数体。
- 元素引用用 `ref`：`let input: HTMLInputElement | undefined;` 加 `<input ref={input} />`，或回调形式 `ref={(element) => …}`。`ref` 回调执行时元素尚未挂到文档，量尺寸与聚焦放进 `onSettled`。
- 受控输入用 `value={draft()}` 加 `onInput={(event) => draft.set(event.currentTarget.value)}`。
- 上下文用 `createContext<T>()` 定义并与类型放在同一模块；提供方直接把上下文当组件用：`<SessionContext value={session}>…</SessionContext>`，使用方 `useContext(SessionContext)`。
- 新写的浮层挂到 `document.body` 或所属弹窗时用 `Portal`（`@solidjs/web`）。`web/public` 的寄售手机筛选面板（`filter-sheet.tsx`）是首个用法。从现有实现迁移来的、靠移动已渲染节点实现的浮层保持原来的命令式做法，不改用 `Portal`，以免多出一层容器改变 DOM 结构。
- 界面文案全部走 `t("message-id", { name: value })`，不写字面量文案。

## 契约

`web/contracts/src` 的目录结构与 `crates/auction-contracts/src` 相同。两边的字段名、可空性、默认值与取值集合必须保持一致；后端 DTO 变化时在同一个提交里同步。

- 类型按需导出：只在有调用方时才写类型别名或 `interface`。
- 浏览器接收的 DTO：导出 `XxxSchema`（valibot）；需要类型时写 `type Xxx = v.InferOutput<typeof XxxSchema>`。
- 浏览器发出的 DTO：只导出 `interface`，不为浏览器不发送的后端请求写镜像。后端带 `skip_serializing_if` 的字段写成可选属性并在值缺失时省略，其余可空字段写成 `T | null` 并原样发送 `null`。
- 结构体用 `@auction/contracts/wire` 的 `struct({...})`；后端带 `deny_unknown_fields` 时用 `strictStruct({...})`。不直接用 `v.object`、`v.strictObject`：它们会把数组当成对象解码。
- `flatten`：把被平铺结构体的字段表单独导出为 `XxxEntries`，在外层写 `struct({ ...XxxEntries, 其余字段 })`。`untagged` 枚举用 `v.union` 并保持声明顺序。

字段原语在 `@auction/contracts/wire`，按后端属性选择：

| 后端字段 | 原语 | 读到的类型 |
| --- | --- | --- |
| `i64`、`isize` | `integer` | `number` |
| 只用于展示的非负 `i64` 纳秒时长 | `displayDurationNanos` | `number` |
| `u64`、`usize` | `unsignedInteger` | `number` |
| `i32`、`u32`、`u16`、`u8` | `int32`、`uint32`、`uint16`、`uint8` | `number` |
| `f64` | `float` | `number` |
| 普通 `Option<T>` | `optionalNullable(T)` | `T \| null` |
| `deserialize_required_option`（键必须出现） | `requiredNullable(T)` | `T \| null` |
| `default` + `deserialize_optional_field`（可缺省、不可为 `null`） | `optionalField(T)` | `T \| null` |
| `default`（缺省取默认值） | `withDefault(T, value)` | `T` |
| `BTreeMap<String, T>`、`HashMap<String, T>` | `stringMap(T)` | `Readonly<Record<string, T>>` |
| `serde_json::Value` | `jsonValue` | `unknown` |

整数默认必须在 JavaScript 安全整数范围内。唯一例外是只用于展示的非负 `i64` 纳秒时长，目前用于 Public 补偿逐件明细与 Admin 结算报告的 `leader_held_nanos`。`displayDurationNanos` 接受有限的非负整数 `number`，上界为 `2^63`（`i64::MAX` 解析后会舍入到该值）。展示精度差异见下方差异表。金额、计数、版本、身份、分页、排序和其他判定继续使用各自的原语。

映射字段不用 `v.record`：它会接受数组，并丢弃 `__proto__`、`constructor` 等键名。

解码统一经 `decode(schema, data)`：返回 `{ ok: true, value }` 或 `{ ok: false }`，调用方把失败映射为 `invalid_response` 并上报 `dto_decode`。不用 `null` 表示失败，因为 `data: null` 对可空 schema 是合法的成功值。路由专属的闭集键与跨字段校验留在各应用的 `api/` 下，先校验原始 JSON，再用 schema 解码。

需要按字段校验原始词法时，通过 `response.json` 显式传入规则。Public 错误信封的 `code`、`message` 和 `data` 各只能出现一次，标记读取与写回执的 `version` 使用整数词法。

Admin 的写回执测试使用[写回执裁定样本](../crates/auction-contracts/tests/fixtures/admin/write-receipt-rejections.json)。修改拒绝码表时同步更新样本。

## 样式

本节是前端样式约定的 owner；[AGENTS.md](../AGENTS.md)与[ci/checks/README.md](../ci/checks/README.md#web-样式)链接到这里。Public 与 Admin 共用同一套令牌与原语，surface 只在各自 `assets/` 与 `src/styles/` 里写本页独有的排布；两端的差异只剩信息密度（如多行表格用 `ui-table--roomy`）与页面行为，设计取向见[web/public/DESIGN.md](public/DESIGN.md)与[web/admin/DESIGN.md](admin/DESIGN.md)。浏览器支持口径见[AGENTS.md#web](../AGENTS.md#web)：较新的特性先做特性检测并保留退路，不引入 polyfill。

### 令牌

令牌只在[web/shared/style/base.css](shared/style/base.css)的 `:root` 与 `:root[data-theme="light"]` 定义，其他文件（含 surface 与 `console.css`）不得再定义颜色变量，也不写颜色、圆角、字重、层级的字面量，一律经 `var()` 取用；十六进制颜色只允许出现在 `base.css` 的变量定义行。

- 颜色：默认深色，浅色主题只改写令牌。语气色为 `--color-success`、`--color-warning`、`--color-danger`、`--color-info`，各带 `-muted`（淡底）与 `-border`（语气边）；`--color-live` 是 success 的别名。浅色主题的语气色整体加深，使文字对自身淡底仍达到 4.5:1，输入框与字段底在浅色下为白色（`--color-field-bg`、`--color-field-border`）。实心危险钮用 `--color-danger-solid` 配 `--color-on-danger`。控件与可点击元素的边框用 `--color-border-control`，分隔线与卡片边框用 `--color-border`。
- 字号、间距、圆角：字号只用 `--text-*` 阶梯，标题阶梯 `--text-page-title`（桌面 24px、触控布局 20px）、`--text-section-title`、`--text-subsection-title`；间距用 `--space-*`；圆角为 `--radius-sm`（徽标、代码）、`--radius-control`（按钮、输入、选择器，6px）、`--radius-md`（卡片、面板、状态块、提示，8px）、`--radius-lg`（弹窗、底部面板、登录卡）与 `--radius-full`。字重只用 `--font-weight-*`。
- 尺寸与密度：控件高度 `--size-control`、`--size-control-compact` 与触控目标 `--size-target`（触控布局内前两者回到 `--size-target`，原语里不写 44px 字面量）；表格密度 `--table-*`（正文 13px、表头 12px、行最小 2.25rem）、卡片表 `--card-table-*`、面板与页面留白 `--panel-pad`、`--page-*`、`--measure-*`；这些变量在触控布局内有各自的手机取值。
- 层级、阴影与动效：`--z-*` 阶梯、`--shadow-1`/`--shadow-2`、`--accent-bar-width`（状态块与提示的左强调条宽度）、`--motion-*`、焦点环 `--focus-ring-*`；组件不得改焦点环颜色。

### 层序与共享文件

层序 `foundation, surface, desktop, mobile, page` 在 `base.css` 声明，其余样式文件的同名声明行与之逐字相同。层内含义：

| 层 | 放什么 |
| --- | --- |
| `foundation` | 令牌、重置、元素默认与共享原语的基础外观 |
| `surface` | surface 的设备无关组件样式（`public.css`、`admin.css`）与控制台外壳（`console.css`） |
| `desktop` | 桌面紧凑密度（`width > 64rem`） |
| `mobile` | 手机与触控布局，含共享原语在手机上的取值（`ui-card-table` 卡片、导航菜单等） |
| `page` | 本页独有的规则，如寄售、历史成交价、顶栏两行布局；用来压过前几层，但不得改变共享原语的视觉体 |

所有规则都写在某个层内，只有 `@media print` 可以留在层外（见[已登记的例外](#已登记的例外)）。`web/shared/style/` 的六个共享文件按职责划分：

| 文件 | 职责 |
| --- | --- |
| `base.css` | 全部令牌、层序声明、重置、元素默认与标题基线（`:where(.console-main)` 零优先级覆盖 h1–h4）、分页器与弹窗外壳等通用组件、手机默认值、打印样式 |
| `controls.css` | 按钮、输入、字段、勾选、开关、互斥分段、芯片与语言/主题选择器；另以零优先级的 `:where(button:not([class]))` 等选择器给漏写类的原生控件兜底外观 |
| `layout.css` | 页面根与页头、面板、无框分区、键值、指标、工具条、页内标签页与折叠块 |
| `data-display.css` | 表格与表格外框、手机卡片表、徽标、编号 |
| `feedback.css` | 状态块、区块提示、页面级横幅、Toast、弹出层、Tooltip、抽屉、弹窗补充、单行字段消息、关闭键 |
| `console.css` | 控制台外壳：顶栏、侧栏、导航、跳过链接、状态点与指标条 |

入口按固定顺序装配：`base` → `controls` → `layout` → `data-display` → `feedback` → surface 的 `assets/` → `console`，随后（Public）才是 `src/styles/`；发布构建把样式表固定为同一顺序（见[ci/README.md](../ci/README.md#web-payloadcireleaseweb-bundlesh)）。

### 类名前缀与原语

类名用小写连字符与 BEM，前缀表明归属：`ui-` 是共享原语，`console-` 是控制台外壳，`public-`、`admin-` 是 surface 专属；`shared-` 只留给 Markdown 渲染与 stale-build 横幅。可复用的外观先找共享原语，缺口补进共享文件而不是在 surface 里另写一份。主要原语（修饰类写在括号里，组件在 `web/shared/src/ui/components/`）：

| 原语 | 说明 |
| --- | --- |
| `ui-button` | `button` 与 `a` 通用；默认是次要按钮，修饰类 `--primary`、`--danger`、`--ghost`、`--icon`、`--sm`、`--block`；一个操作区至多一个 `--primary`，行内表格动作用 `--sm` |
| `ui-input`、`ui-field`、`ui-fieldset` | 输入（`--sm`、`--select`；`aria-invalid="true"` 显示危险边框）与字段包装（`__label`、`__required`、`__hint`、`__error`） |
| `ui-check`、`ui-switch` | 勾选框与开关外观（`__track`）；两者都是原生 `checkbox`，是否立即生效由页面决定 |
| `ui-segmented`、`ui-chip` | 互斥分段（`__item`，选中为实心主色）与多选芯片（`--removable`，选中为淡底加主色边） |
| `ui-picker` | 语言与主题选择器（`__label`、`__select`、`__error`）；修饰类 `--language`、`--theme` 只供页面区分，不带样式，内部是 `ui-input ui-input--select` |
| `ui-page`、`ui-page-header` | 页面根（`--narrow`、`--form`、`--prose`、`--tight`）与页头（`__row`、`__title`、`__back`、`__lede`、`__actions`、`__badges`、`--hidden`）；组件 `PageHeader` 的返回链接走路由内导航，`hidden` 时视觉隐藏只留给辅助技术 |
| `ui-panel` | 有框面板（`--raised`、`--flush`、`--status-ok`/`--status-warn`/`--status-error`；`__header`、`__title`、`__note`、`__footer`）；含表单、键值与表格的分区用它 |
| `ui-section` | 无框分区（`--divided`、`__header`），用于纯文档与说明 |
| `ui-kv`、`ui-stat` | 键值（`--aligned`、`--stat`；`__row`、`__term`、`__value`）与指标（`--card`、`--ok`/`--warn`/`--error`；`__label`、`__value`、`__hint`）；键值行用组件 `KvRow`（`kv.tsx`，外层 `dl` 由调用方书写） |
| `ui-toolbar`、`ui-tabs` | 工具条（`--card` 套面板外观，筛选项不少于 3 个或带高级折叠时使用；`__actions`）与页内标签页（`__tab`，选中带 `aria-current`） |
| `ui-disclosure` | 折叠块（`--panel`、`--link`；`__summary`、`__body`、`__meta`），触控布局内摘要不低于 `--size-target` |
| `ui-table`、`ui-table-wrap` | 表格与外框：`--roomy`（多行表）、`--sticky-head`、`--fit`；单元格类 `__num`、`__actions`、`__wrap`、`__empty`、`__sort`，行标记 `__row--mark` |
| `ui-card-table` | 手机卡片表，须与 `ui-table` 同用；修饰类 `--compact`、`--cols-2`，单元格类 `__title`、`__full`、`__wide`、`__actions`、`__corner`，行类 `__dialog-row` |
| `ui-badge`、`ui-code` | 徽标（`--ok`、`--info`、`--warn`、`--danger`，另有 `--md`、`--count`、`--wrap`）与编号（`--muted`、`--chip`）；徽标类名一律经 `badgeClass(tone)`（`badge.ts`）生成，业务状态到语气的映射写在各页的 `labels.ts`，CSS 里不出现业务名 |
| `ui-async-state`（`AsyncState`） | 数据读取状态块，`kind` 为 `loading`、`empty`、`idle`、`error`、`unavailable`、`not-found`，形态 `variant` 为独立卡片（默认）或 `embedded`；角色由组件按 `kind` 决定，`retry` 与 `action` 渲染为 `ui-button`；外观是实线、左对齐、按语气着色的左强调条卡片，`embedded` 无边无底，用于卡片、抽屉、弹窗与分区内部；不用虚线、不居中、不加图标 |
| `ui-notice`（`Notice`） | 区块内语气提示：`--info`、`--success`、`--warning`、`--danger`，带 `__title`、`__actions`；危险与警告为 `role="alert"`，其余为 `status` |
| `ui-banner`（`Banner`） | 页面级横幅，语气同上，带 `__message`、`__actions`，`onDismiss` 与 `dismissLabel` 同时提供才显示关闭键 |
| `ui-field-message` | 单行字段消息（`--error`、`--success`、`--hint`）；Admin 用 `surface/fields.tsx` 的 `FieldMessage` |
| `ui-sr-only` | 只给辅助技术的内容；只用于无条件隐藏的元素 |
| `ui-toast-region`、`ui-toast` | 浮动反馈，`--success`、`--warning`、`--danger` |
| `ui-popover`、`ui-columns-menu`、`ui-tooltip` | 弹出层、列设置菜单（`TableColumns`）与提示 |
| `ui-dialog`（`Dialog`） | 模态弹窗：`__panel`（`--wide` 对应 `size="wide"`）、`__header`、`__title`、`__body`、`__actions`（`DialogActions`，取消在前；只有取消与确认两个按钮时用 `ConfirmActions`）；桌面居中，触控布局贴底 |
| `ui-drawer`（`Drawer`） | 抽屉与底部面板：`--end`（右侧，宽度经 `--drawer-inline-size` 设置）、`--bottom`；`__scrim`、`__head`、`__title`、`__body`、`__foot`；经 `Portal` 渲染，暴露 `[role="dialog"][aria-modal="true"]` 接入根壳层的焦点陷阱 |
| `ui-overlay-close` | 弹窗、抽屉与横幅共用的关闭键（`--sm`）；`ui-dialog__close` 暂作别名 |
| `ui-pager`、`ui-truncated-text` | 分页器（`Pager`）与截断文本（只有一套 DOM） |
| `console-*` | 外壳：`console-ticker`（含 `__action`、`__menu`）、`console-sidebar`、`console-nav`（`console-nav--menu` 是手机导航菜单，只在触控布局内由各 surface 按展开状态显示）、`console-status`（`--ok`、`--warn`、`--danger`、`--idle`、`--dot-only`）、`console-kpi`、`console-skip` |

### 交互状态

- **按压反馈**：共享可点控件（chip、分段按钮、页内标签页、分页按钮、表头排序、列设置按钮、弹出选项、`--panel` 折叠头、导航链接与顶栏动作）的 `:active` 集中在 `web/shared/style/base.css`：在原背景上叠一层 `--color-text` 12% 的 inset 阴影（不支持 `color-mix` 时退回半透明灰），不改尺寸与边框；禁用、`aria-disabled` 与 `aria-busy` 不响应，强制颜色模式改用 `Highlight` 边框色。`.ui-button` 三个变体在 `controls.css` 自带按压底色，不在此列。
- **点击高亮**：同一文件里有 `:active` 反馈的控件把 `-webkit-tap-highlight-color` 设为透明，没有反馈的链接与表单控件保留系统高亮。新增共享可点控件时，把选择器同时加进点击高亮与按压反馈两份清单。
- **surface 覆盖**：surface 与页面样式不得用 `box-shadow: none` 之类的声明盖掉按压叠层。为 `.ui-button` 改写 `background`/`background-color` 的规则会压过 foundation 层的按压底色，须在同层补一条同公式的 `:active` 加深（排除 `:disabled`、`aria-disabled`、`aria-busy`，以及已标记的 `aria-pressed="true"`），或者不设底色。
- **悬停**：悬停样式一律写在 `@media (hover: hover)` 内（含链接下划线与 `.console-collapse:hover`），触屏点按后不残留；`:focus-visible` 不受此限。

### 断点

`@media` 条件按原子特性取自下面的允许集，特性之间的组合方式不限，媒体类型只用 `screen`、`print`、`all`。允许集以[ci/checks/web-css.pl](../ci/checks/web-css.pl)开头的列表为准；新增断点先改本节，再同步脚本与[ci/checks/README.md#web-样式](../ci/checks/README.md#web-样式)。

| 条件 | 含义 |
| --- | --- |
| `(max-width: 48rem)`，或 `(max-width: 64rem)` 且 `(pointer: coarse)` | 触控布局（手机与触屏平板）；`web/public/src/surface/consignment/touch-layout.ts` 的 `createTouchLayoutCell` 与之逐字一致，改一处要同步另一处 |
| `(width > 48rem)` | 触控窄屏的补集，与 `not (pointer: coarse)` 同用 |
| `(width > 64rem)` | 桌面 |
| `(width > 80rem)`、`(width <= 80rem)` | 宽桌面与窄桌面（与 `(width > 64rem)` 同用） |
| `(min-width: 40rem)` | 只叠加在触控布局内：宽度不小于 40rem 的平板与手机横屏，卡片字段增列、卡片排两列 |
| `(max-width: 23rem)` | 极窄手机 |
| `(orientation: landscape)` 与 `(max-height: 30rem)` | 矮横屏 |
| `(max-height: 40rem)` | 矮视口：小屏手机竖屏与横屏共用（如拍品抽屉底部操作栏） |
| `(hover: hover)` | 悬停效果只在支持悬停的设备上启用 |
| `(prefers-reduced-motion: reduce)`、`(forced-colors: active)`、`(prefers-contrast: more)` | 用户偏好；强制颜色下选中态与边界不得只靠颜色区分 |

### 已登记的例外

- `@media print`：打印样式不分层，必须压过全部层，所以写在层外（`base.css` 的存证打印块，以及 `public.css`、`admin.css`、`consignment.css` 里各页的隐藏规则）。
- `!important` 只有三类：`base.css` 的全局减弱动效块（`prefers-reduced-motion: reduce` 下的滚动、过渡与动画时长）、`base.css` 打印块里的去阴影与隐藏弹窗，以及 `web/public/assets/public.css` 往期拍卖表的最后一列宽度（列宽写在 `col` 的 `style` 属性里，只有 `!important` 能改写）。按钮色等其他场景不得再用。

### 应用专属样式与登记

surface 专属规则只放在下列位置，且只用共享变量；新增这类文件或规则时在后面的表中登记。

| 位置 | 层 | 说明 |
| --- | --- | --- |
| `web/public/assets/public.css`、`desktop.css`、`mobile.css` | `surface`、`desktop`、`mobile` | Public 的设备无关样式、桌面紧凑密度与手机布局，入口静态导入 |
| `web/public/src/styles/`（`mobile-topbar.css`、`round-pages.css`、`history-toolbar.css`、`mobile-catalog-filters.css`、`settings-page.css`、`world-tabs.css`） | `page` | Public 页面级排布，入口在共享样式与 `assets/` 之后导入 |
| `web/public/assets/consignment.css`、`consignment-account.css` | `page` | Public 寄售路由样式，只在寄售懒加载分块按需导入；后者须晚于前者加载 |
| `web/admin/assets/admin.css`、`desktop.css`、`mobile.css` | `surface`、`desktop`、`mobile` | Admin 的设备无关样式、桌面布局与手机布局，入口静态导入 |
| `web/admin/assets/consignment.css` | `page` | Admin 寄售页的布局规则；入口 `web/admin/src/main.ts` 静态导入 |

下表登记页面行为与展示取舍：

| 位置 | 行为 |
| --- | --- |
| `web/shared/style/base.css` 末尾 `@layer page` 块、`web/shared/src/ui/components/pager/`、`web/shared/style/console.css` | 单页分页器：`Pager` 在总数不超过每页数量时加 `ui-pager--single`，触控断点只留条目摘要、隐藏翻页与数量控件并取消 Public 页面级吸底；总数为 0 时不渲染。手机 `.ui-pager__range` 规则只归 `base.css`，其他样式表不得再写。手机 ticker 的 select 上限为 `7.5rem`，`23rem` 以下为 `6.25rem`；`23rem` 以下页码键收窄到 `2.5rem`，让页码与每页数量同行。`base.css` 的 `@layer page` 块另含矮横屏（`orientation: landscape` 且 `max-height: 30rem`）规则：弹窗头部与操作区吸附（Public 出价弹窗在支持 `:has()` 时让表单 `display: contents`），Public 展开的导航菜单自身滚动、顶栏首行保持；这些规则要压过 `public.css` 与 `mobile-topbar.css` 的同类规则，所以放在最后一层 `page`。 |
| `web/shared/src/ui/components/truncated-text/tooltip.ts` | 站内浮层按 `visualViewport` 宽度回退并限制宽度，并补偿祖先 transform/filter 形成的包含块偏移，避免最右列提示被裁。 |
| `web/contracts/src/wire/index.ts`、`web/contracts/src/dto/public/catalog/compensation.ts`、`web/contracts/src/dto/admin/settlement.ts` | 超过 `2^53` 纳秒（约 104 天）的展示时长是近似值，整分钟前 1–2 纳秒的值可能舍入并显示为下一分钟（例如 `9071999999999999` 纳秒显示为 `105d 00h 00m`）。 |
| `web/admin/src/surface/lots/presentation.ts`、`web/admin/src/surface/audit/table.tsx`、`web/admin/src/surface/returns/labels.ts`、`web/admin/src/surface/json.ts`、`web/admin/src/surface/config/runtime-switches.tsx`、`web/admin/src/surface/config/review.tsx` | Admin 展示自由 JSON（拍品的装备属性、审计 `metadata`、退件事件 `details`、运行时开关的值与配置评审差异）时，数字按 JavaScript 数值的写法显示：`1.0` 显示为 `1`，超出双精度的长小数与大整数可能与后端 JSON 原文的写法不同；拿得到响应原文的装备属性保留原文写法。只影响显示，不参与任何判定 |
| `web/admin/src/api/realtime/replay.ts` | 实时事件重放的表单在提交前拒绝任意层的重复键，以及无法原样往返的数字写法（`1.0`、`1e3`、`-0`、双精度表示不了的大整数），草稿保留供修正。 |
| `web/admin/src/api/intake.ts`、`web/admin/src/surface/intake/validation.ts` | 手工录入的装备 JSON：同名属性重复出现时只校验最后一次出现的值（发出的正文只含最后一个值）。属性的 `base` 为负零时，浏览器没有 `JSON.rawJSON` 则按 `0` 发送，有则发送 `-0.0` |
| `web/admin/src/surface/setup/host.ts` | 首次设置对数据库主机与站点 Origin 的预检使用浏览器的 URL 与 IDNA 实现，个别国际化域名的接受范围与后端 `url` 库不同（例如预先拒绝 `xn---bcher-4ya.example`）。最终校验以后端为准 |
| `web/admin/src/surface/index.tsx`、`web/admin/src/surface/auth/redirect.ts` | 直接打开带片段的后台地址（如 `/#dashboard-deliveries-title`），或未登录时打开后完成登录：在目标挂载后滚到片段指向的位置。登录回跳的 `return` 地址会被规范化（去掉尾斜杠与裸 `?`） |
| `web/admin/src/surface/realtime/filters.tsx` | 无效书签的错误提示里回显原始参数时，未分配码点是否转义取决于浏览器的 Unicode 版本，同一条书签在不同浏览器的提示文字可能不同 |
| Admin 的文本输入 | 输入里未配对的代理项（畸形 UTF-16，键盘输入与正常粘贴不会产生）：原样序列化，请求可能被服务端以 400 拒绝。首次设置表单例外，提交前替换为 U+FFFD |
| `web/public/src/styles/mobile-topbar.css` | 手机顶栏改为两行应用栏：第一行是当前场次与所在世界（放不下时先截断世界名），第二行是状态标签与倒计时（倒计时不截断）；不显示品牌名；`48rem`–`64rem` 的触屏平板同走这一布局；菜单、刷新与会话入口命中区为 `--size-target`，语言与主题移到设置页，顶栏没有任何切换器；菜单与刷新是无边框图标 |
| `web/public/src/styles/round-pages.css` | 出价记录与履约进度的场次区：场次下拉框就是场次标题；手机上去掉卡片，下拉框与搜索框共两行。成交历史页的“筛选条件”面板由本文件把世界筛选渲染为独占一行的相连按钮组 |
| `web/public/src/styles/mobile-catalog-filters.css` | 手机上看板筛选区排成带标签的三行（分组按钮、窄等级输入框与复选项、类型下拉框与列设置）；列设置面板改为整宽多列网格 |
| `web/public/src/surface/query/world-scope.ts`、`web/public/src/surface/board/world.tsx`、`web/public/src/styles/world-tabs.css` | 世界切换是页面里的按钮组（`WorldTabs`，“世界 [全部世界][主世界][异世界]”），顶栏与页面里都没有世界下拉框；状态与写回逻辑在外壳的控制器里。按钮只列配置里开放的世界，只有一个可选时整组不显示；关闭的世界不作为选项，但它的历史在跨世界页仍可见。往期拍卖、出价记录、履约进度是跨世界页：有“全部世界”，`world` 缺省 = 全部；看板与论坛同步只有各个世界，缺省 = 主世界。导航链接把显式选择的世界带到目标页。历史成交价是例外：世界是该页“筛选条件”面板里的一项搜索条件（默认全部世界，点“应用”生效），不参与导航继承；未提交任何筛选条件时不自动查询 |
| `web/public/src/surface/reads/history/`、`web/public/src/styles/history-toolbar.css` | 历史成交价：① 本页分组缺省为平铺的一张表；地址栏省略的是 `history_group=flat`，选择按装备名分组时显式写出 `history_group=equipment`。② 没有任何有效筛选条件或条件非法/重复时不发起查询，空条件时展示搜索引导卡片。③ 顶部筛选卡片只放装备名称、“筛选条件”与“应用”（展开的高级筛选面板融入卡片内分隔区，有已应用条件时下方呈现可逐项移除的条件标签条与一键清空），名称分词说明在筛选栏只作无障碍描述与悬停提示（未搜索时也在引导卡片展示）；全部结果排序与本页分组仅在已发起搜索后呈现在结果区顶部的视图栏。④ 按装备名分组时组头已是完整名称，行内装备列只显示拍品编号 |
| `web/public/src/surface/pages/history.tsx` | 往期拍卖没有状态筛选，只列已结算；地址栏里的 `status` 读到后即移除 |
| `web/public/src/surface/account/index.tsx`、`web/public/src/surface/account/watches/table.tsx` | “我的”页的出价、代理、关注三个列表是数字页码并显示条目范围（无每页数量选择器，每页仍 10 条，不固定到页面底部，单页时仍隐藏） |
| `web/public/src/surface/reads/bid-log/`、`web/public/src/surface/reads/fulfillment/` | 场次下拉框并入场次标题（全部世界时按世界分组），页面上方不再有单独的控件行；出价记录的选项只显示期数，状态由旁边的标签给出 |
| `web/public/src/surface/query/category.ts`、`web/public/src/surface/presentation/desktop.tsx`、`web/public/src/surface/presentation/mobile.tsx` | 装备分类多选：地址栏 `type` 与接口 `category` 是逗号分隔的分类键列表；桌面是可多选的开关按钮，手机是多选下拉面板，面板里的勾选是草稿、关闭面板时一次生效 |
| `web/shared/src/router/outlet.tsx`、`web/shared/src/ui/bootstrap/page-load-recovery.ts`、`web/admin/src/surface/router/page-load.tsx`、`web/public/src/surface/shell/index.tsx` | Public 与 Admin 在目标页面的代码尚未加载时立即卸载上一个页面。分块加载失败时，用当前标签页在 `sessionStorage` 保留的最近 8 条路径与时间判断是否重载，路径不含查询与片段。30 秒内已重载过同一路径或存储不可用时显示错误横幅。Admin 有在途或结果未知的命令、未关闭的回执（含一次性 Key）、退出在途或退出未确认、运行配置或“规则”“关于”的未保存草稿时，跳过自动重载。会话内仍有运行配置的通用重启提醒时也跳过自动重载。Admin 的失败提示和手动刷新按钮位于页面区，认证外壳与导航继续可用。手动刷新时，有未保存草稿就沿用草稿的原生离开确认；没有草稿但仍有上述任一会话状态时，先弹出确认说明将清除哪些记录，取消则留在当前页。手动刷新不写入自动重载标记。Public 同样在页面区提供恢复入口，自动重载须先检查[Public 竞价命令恢复](#public-竞价命令恢复)所述的在途请求、未知结果与回执 |
| `web/public/src/surface/catalog/detail/lookup-bid.tsx`、`web/public/src/surface/account/index.tsx` | “我的”页（标记、出价、代理三张列表）的“查看”抽屉：带出价与代理入口，资格、提示文案、确认流程与结果反馈与目录详情抽屉一致；进行中的拍品先读取所在场次（世界、是否开放出价、代理默认模式），读取失败或不可出价时不提供入口（失败关闭）。看板拍品直达链接的回退抽屉保持只读 |
| `web/public/src/surface/settings.tsx`、`web/public/src/styles/settings-page.css` | 设置页 `/settings`（语言与主题）：入口只在手机导航里，桌面顶栏仍保留两个切换器；`.public-settings-page__title.public-mobile` 也供 `/status`、`/auctions` 的手机页标题使用 |
| `web/public/src/surface/consignment/filter-sheet.tsx`、`web/public/src/surface/consignment/touch-layout.ts`、`web/public/src/surface/consignment/preview-focus.ts`、`web/public/assets/consignment.css` | 寄售目录手机筛选面板与整卡预览（`preview-focus.ts` 记录被点的行，抽屉关闭后把焦点还给该行装备名链接）：触控布局下目录只常驻名称搜索、“筛选 (n)”、世界分段与登记入口，其余条件在底部面板（`public-consignment-filter-sheet__*`）里改草稿，关闭时一次写入查询。面板是 `web/public` 里第一个用 `Portal` 的组件，不再调用 `useDialogFocusTrap`：根壳层已接管 `[role=dialog][aria-modal=true]` 的焦点循环、滚动锁与还焦。`createTouchLayoutCell` 的媒体条件与 CSS 触控断点逐字一致，改一处要同步另一处；目录卡片与世界分段只在触控布局内再叠加 `min-width: 40rem`（两列），不是新断点 |
| `web/public/assets/consignment-account.css` | 详情、购买确认与个人页在触控布局下用 `order` 重排信息次序（互动区 `display: contents`），视觉顺序与 Tab 顺序在装备属性处不一致；本文件须晚于 `consignment.css` 加载（私有页的导入顺序保证），手机规则依赖这一顺序覆盖目录样式 |
| `web/public/src/surface/account/section-nav.tsx`、`web/public/src/surface/proxy.ts` | “我的”页手机分区导航是常驻的横向滚动标签行（`AccountSectionChips`），取代原先的折叠入口；代理授权状态历史由 `proxyTransitionSteps` 逐步给出，手机逐步横排，桌面用 `proxyTransitionSummary` 的逗号摘要 |
| `web/shared/style/data-display.css`、`web/admin/assets/mobile.css`、`web/admin/assets/admin.css` | 手机与触屏平板的表转卡片统一用共享类 `ui-card-table`（表同时带 `ui-table ui-card-table`，`td` 带 `data-label`，修饰类 `ui-card-table__wide`、`__actions`、`__full`、`__title`；`td[data-empty="true"]` 在卡片里隐藏），不再逐表写选择器。字段区默认两列网格；触控断点内卡片宽度不小于 `40rem` 时字段随宽度自动增列，加 `ui-card-table--cols-2` 的列表把卡片本身排两列。投递次要筛选与退件说明是带 `admin-expand-on-desktop` 的 `details`（`ui-disclosure--link`）：支持 `::details-content` 的浏览器在桌面保持展开排布（摘要隐藏），触控布局恢复折叠，有已填值或校验错误时默认展开；不支持时桌面也显示可折叠摘要。审计页的高级条件始终保持折叠 |
| `web/admin/src/surface/auth/frame.tsx`、`web/admin/assets/admin.css` | `AdminAuthFrame` 供登录、首次设置与会话错误页共用：跳过链接、精简的 `console-ticker` 顶栏（品牌、语言与主题选择）与主区 `main#admin-auth-main`；卡片与表单仍由各页面持有，对应 `.admin-auth-frame`、`.admin-login-page`、`.admin-login-card`。登录卡片没有光晕，用 `--radius-lg` 与 `--shadow-2` |
| `web/admin/src/api/dashboard/decode.ts` | 仪表盘单个分区的形状或跨字段语义不符时，只把该分区降级为 `status=unknown`、`error_code=section_invalid`、`data=null`，界面显示“不可用”，其余分区照常显示；`health`、`worker` 与响应外壳不符仍整份失败关闭。`section_invalid` 是前端本地约定，不属于后端契约 |
| `web/public/src/surface/consignment/`、`web/admin/src/surface/consignment/` | 提供寄售市场页面。Public 为 `/consignment`、`/consignment/new`、`/consignment/me`、`/consignment/me/{listing_id}`、`/consignment/listings/{listing_id}`，Admin 为 `/consignment`、`/consignment/listings/{listing_id}`。Public 导航由状态接口的服务能力控制：“登记装备”在寄售目录页世界与挂单模式工具栏的右端，登记就绪时显示、不看是否登录；“我的挂单”“我的订单”两个入口不在寄售页上，放在账号弹出框的“寄售信息”分组，随同一能力显示。目录筛选沿用拍卖页的查询键（世界 `world`、挂单模式 `mode`、装备分类 `type` 多选逗号列表、名称 `name`），只有分页使用独立的 `consignment_page`、`consignment_page_size`；`/consignment` 属于跨世界（multi）路由，世界缺省为全部。Admin 已认证的历史入口受会话控制，可以直接打开列表和详情。Solid Admin 的会话与状态读取没有寄售服务开关投影，寄售菜单常显，页面按 API 结果显示。浏览器入口见[路由契约](../docs/contracts/routes.md#浏览器入口) |
| `web/public/src/surface/consignment/deposit-instructions.tsx`、`web/public/src/surface/router/route.ts` | `/consignment/me/{listing_id}/deposit-instructions` 经 `lazyPage` 动态加载、不进入首屏。本地访问方式见[docs/development.md#本地寄售市场预览](../docs/development.md#本地寄售市场预览) |
| `web/admin/src/surface/consignment/quarantine.tsx`、`web/admin/src/surface/router/route.ts`、`web/admin/src/surface/router/index.tsx` | `/consignment/deposits/{quarantine_id}` 经 `lazyPage` 动态加载、不进入首屏。本地访问方式见[docs/development.md#本地寄售市场预览](../docs/development.md#本地寄售市场预览) |
| `web/public/src/surface/consignment/purchase-confirm.tsx`、`web/public/src/surface/consignment/orders.tsx`、`web/public/src/surface/consignment/order-detail.tsx`、`web/public/src/surface/consignment/rights.tsx`、`web/public/src/surface/consignment/relist.tsx`、`web/public/src/surface/consignment/loss-receipt.tsx`、`web/public/src/surface/router/route.ts` | `/consignment/listings/{listing_id}/purchase`、`/consignment/orders[/{contract_id}]`、`/consignment/rights`、`/consignment/me/{listing_id}/relist`、`/consignment/loss/{position_id}` 经 `lazyPage` 动态加载、不进入首屏；全部在 `/consignment` 独立入口前缀下 |
| `web/admin/src/surface/consignment/orders.tsx`、`web/admin/src/surface/consignment/order-detail.tsx`、`web/admin/src/surface/consignment/loss.tsx`、`web/admin/src/surface/consignment/resolve.tsx`、`web/admin/src/surface/consignment/evidence-recovery.tsx`、`web/admin/src/surface/router/route.ts`、`web/admin/src/surface/router/index.tsx` | `/consignment/orders[/{contract_id}]` 与 `/consignment/positions/{position_id}/loss-case` 经 `lazyPage` 动态加载、不进入首屏；订单详情内嵌 `OrderResolvePanel`（`resolve.tsx`，排入复核与 6 项闭集处置动作）及 `RecoveryEvidenceFields`（`evidence-recovery.tsx`，只展示封闭、处置与复核记录的 ID、动作和时刻） |
| `web/admin/src/surface/consignment/detail.tsx`、`web/admin/src/surface/consignment/position-loss.tsx`、`web/admin/src/api/consignment/loss.ts` | Admin 挂单详情显示代管 position 摘要与损失案件链接，并在 position 仍占用实物（`in_custody`、`committed`、`in_transit`、`reconcile`）时提供“录入灭失证据 → 确认灭失”：先调 `POST /api/v2/admin/consignment/positions/{position_id}/loss-proofs`，再以回执的 `proof_id` 与详情读到的 position 版本调 `/confirm-loss`，成功后进入损失案件页。两个写动作各带命令 ID，结果未知只能原样重送；`stale_version` 只提示刷新详情 |
| `web/admin/src/surface/consignment/` | 下架没有命令回执查询入口。整页重载会清除内存中的未决记录，运营人员先重读详情，再按当前状态和版本确认是否再次下架，由服务端按版本仲裁 |
| `web/admin/src/surface/consignment/list.tsx`、`web/admin/src/surface/consignment/detail.tsx`、`web/admin/src/surface/consignment/release-hold.tsx`、`web/admin/src/api/consignment/read-v2.ts`、`web/admin/src/api/consignment/quarantine.ts` | Solid Admin 寄售列表与详情已采用 v2 读模型（`GET /api/v2/admin/consignment/listings` 与 `/listings/{listing_id}`），呈现代管态（`position`）与有效止售（`hold`）；详情页的下架按钮走 v2 `POST /api/v2/admin/consignment/listings/{listing_id}/delist`（未代管件关闭并返回 `closed`，代管件设置运营止售并返回 `hold_set`），并在 `admin_actions` 包含 `release_hold` 且存在有效止售时由 `release-hold` 提供解除运营止售（`POST /api/v2/admin/consignment/listings/{listing_id}/release-hold`，绑定 `hold_id` 与预期版本，返回 `hold_released`） |
| `web/public/assets/consignment.css` | 寄售目录筛选区在非触控布局（`(width > 48rem) and (not (pointer: coarse))` 或 `(width > 64rem)`，即触控布局的补集）下由同一个块排布：筛选组整组换行、组标签淡色、名称搜索占满剩余宽度；不是新断点，行为见[web/public/DESIGN.md#寄售市场](public/DESIGN.md#寄售市场) |
| `web/public/src/surface/catalog/tables/empty.tsx`、`web/public/src/surface/filter-focus.ts` | 拍卖目录空态 `CatalogEmptyState` 区分没有数据与筛选后无结果；清除全部用户筛选后的焦点交接统一由 `useClearFiltersWithFocus` 处理，新增带用户筛选的 Public 列表用它包装清除函数。行为见[web/public/DESIGN.md#空态与筛选](public/DESIGN.md#空态与筛选) |
| `web/admin/src/surface/filter-empty.tsx` | 筛选感知的列表空态 `FilterEmptyState`：新增带用户筛选的 Admin 列表必须用它，不直接用 `AsyncState` 的 `kind="empty"`。行为见[web/admin/DESIGN.md#交互模式](admin/DESIGN.md#交互模式) |
| `web/shared/src/ui/bootstrap/index.ts` | `installErrorHook` 忽略 `error` 为空、且消息精确匹配 ResizeObserver 循环文本的 `error` 事件；其余未处理错误与 `unhandledrejection` 照常显示失败横幅，只上报一次信标（见[docs/contracts/routes.md#浏览器错误信标publicadmin](../docs/contracts/routes.md#浏览器错误信标publicadmin)）。其他代码不在 `window` 的 `error` 监听里重复过滤 |
| `web/public/src/surface/catalog/presentation.ts`（`countdownDisplay`） | 倒计时按整秒向上取整：剩余 61.5 秒显示 `00:01:02`，最后不足一秒仍显示 `00:00:01`，到真实截止才显示“已结束”。只影响显示，竞价资格与截止仍以服务端为准 |

## 译文

- 译文是各应用 `i18n/` 下的五个 `.ftl` 文件（en、zh-CN、zh-TW、ja、ko），键集合一致，键名用连字符。译文只使用 Fluent 的平铺子集：每条消息占一行，写成 `键 = 文本`，文本里的占位只有 `{ $变量 }` 与字符串字面量 `{"…"}` 两种；加载器遇到子集之外的写法会拒绝整份译文。该子集由 `i18n` 门禁的[ci/checks/i18n-flat-subset.pl](../ci/checks/i18n-flat-subset.pl)静态核对，扩展加载器语法时两边一起改。Public 默认 en，Admin 默认 zh-CN；偏好键 `hv.lang` 与 `hv.theme` 是固定契约。

## Public 竞价命令恢复

直接出价、创建代理和降低代理上限沿用[Public 的竞价命令规则](public/DESIGN.md#竞价代理与标记)。表单只持有未发送的确认草稿。外壳按权威会话确认的用户在内存中持有已发送的请求、冻结目标和回执，同一拍品同时最多有一条未结记录。切换路由或进入登录页不取消请求。同一账号复核期间暂停重试，确认退出或换号时销毁原记录与在途任务。

外壳提示区和拍品弹窗只能原样重试未知命令，或由玩家二次确认后放弃本地记录。刷新或关闭标签页会清除记录。“查看拍品”按冻结的世界及场次定位。命令答复触发权威重读，价格、领先关系和代理状态均由读取投影更新。

页面分块加载失败时，外壳先检查在途请求、未知结果和未确认回执，宿主没有这些记录时才允许写防循环标记并自动重载。保留竞价记录、同路径近期已重载或存储不可写时，错误横幅和手动刷新按钮留在页面区，导航与竞价提示区继续可用。点页内刷新时若仍有这些记录，须确认接受清除本标签页记录后才会重载。防循环标记仅用于自动重载。页面处于分块加载失败状态时，页头“立即刷新”也执行同样的确认。

已读取的本人代理授权按场次和拍品保存在同一身份的外壳中。目录或场次暂时读不到时，同一账号回到原目录仍沿用已有的授权判定。确认匿名、退出或换号时销毁旧账号的快照。

## 禁止事项

- 不引入服务端渲染、hydration、虚拟 DOM 库或其他 UI 框架。
- 不在浏览器重建业务状态机：金额、资格、幂等与状态迁移以服务端结果为准；改变状态的请求携带 `command_id`，结果未知时只允许原样重试。
- 不用 `innerHTML`、`eval`、`new Function` 与内联脚本；内容安全策略只放行同源脚本。
- `fetch`、`localStorage`、`sessionStorage` 与 `setTimeout` 统一经 `@auction/web-shared` 的传输、存储与定时模块。共享层内部直接 `fetch` 的两处例外是译文文件的按需加载（3 秒超时）与浏览器错误信标。
