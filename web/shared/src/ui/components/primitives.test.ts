// 共享原语的核心契约：状态块 role/aria-busy、提示与横幅 role、徽标类名映射、页头焦点、抽屉的对话框契约。
// 测试运行时把 JSX 求值为 jsx(tag, props) 调用；这里截获宿主元素的属性，不挂载真实 DOM。

import { expect, test } from "bun:test";
import { Show } from "solid-js";
import { Link } from "../../router/link";
import { AsyncState, type AsyncStateKind, asyncStateBusy, asyncStateRole } from "./async-state";
import { badgeClass } from "./badge";
import { Banner, bannerRole } from "./banner";
import { ConfirmActions } from "./dialog";
import { Drawer } from "./drawer";
import { KvRow } from "./kv";
import { Notice, noticeRole } from "./notice";
import { PageHeader } from "./page-header";

type Props = Record<string, unknown>;
interface Captured {
  readonly tag: unknown;
  readonly props: Props;
  /** jsx 的其余实参；条件渲染组件的子函数在这里。 */
  readonly rest?: readonly unknown[];
}

/** 截获一次渲染里的全部 jsx 调用（组件本身不会被展开）。 */
function capture(render: () => unknown): Captured[] {
  const calls: Captured[] = [];
  const previous = Object.getOwnPropertyDescriptor(globalThis, "jsx");
  Object.defineProperty(globalThis, "jsx", {
    configurable: true,
    value(tag: unknown, props: Props | null, ...rest: unknown[]) {
      calls.push({ tag, props: props ?? {}, rest });
      return null;
    },
  });
  try {
    render();
  } finally {
    if (previous === undefined) Reflect.deleteProperty(globalThis, "jsx");
    else Object.defineProperty(globalThis, "jsx", previous);
  }
  return calls;
}

function host(calls: readonly Captured[], tag: string): Props {
  const found = calls.find((call) => call.tag === tag);
  if (found === undefined) throw new Error(`未渲染 <${tag}>`);
  return found.props;
}

/** 展平 class 数组与对象写法，得到最终类名集合。 */
function classes(value: unknown): string[] {
  if (typeof value === "string") return value.split(" ").filter((name) => name !== "");
  if (Array.isArray(value)) return value.flatMap(classes);
  if (value !== null && typeof value === "object") {
    return Object.entries(value)
      .filter(([, on]) => on === true)
      .map(([name]) => name);
  }
  return [];
}

test("AsyncState 各 kind 的 role 与 aria-busy", () => {
  const expected: Record<AsyncStateKind, ["status" | "alert", "true" | undefined]> = {
    loading: ["status", "true"],
    empty: ["status", undefined],
    idle: ["status", undefined],
    error: ["alert", undefined],
    unavailable: ["status", undefined],
    "not-found": ["status", undefined],
  };
  for (const [kind, [role, busy]] of Object.entries(expected) as [
    AsyncStateKind,
    ["status" | "alert", "true" | undefined],
  ][]) {
    expect(asyncStateRole(kind)).toBe(role);
    expect(asyncStateBusy(kind)).toBe(busy);
    const section = host(
      capture(() => AsyncState({ kind, title: "标题" })),
      "section",
    );
    expect(section.role).toBe(role);
    expect(section["aria-busy"]).toBe(busy);
    expect(classes(section.class)).toContain(`ui-async-state--${kind}`);
  }
});

test("AsyncState 标题默认是段落，指定 headingLevel 才是标题；embedded 加修饰类", () => {
  const plain = capture(() => AsyncState({ kind: "empty", title: "没有数据" }));
  expect(plain.some((call) => call.tag === "p")).toBe(true);
  expect(classes(host(plain, "section").class)).not.toContain("ui-async-state--embedded");
  const embedded = capture(() =>
    AsyncState({ kind: "empty", title: "没有数据", variant: "embedded", headingLevel: 3 }),
  );
  expect(classes(host(embedded, "section").class)).toContain("ui-async-state--embedded");
  expect(embedded.some((call) => call.tag === "h3")).toBe(true);
});

test("AsyncState 只在给了 retry 时渲染重试入口", () => {
  const retryOf = (props: Props): unknown =>
    capture(() => AsyncState({ kind: "error", title: "失败", ...props })).find(
      (call) =>
        typeof call.props.when === "object" &&
        call.props.when !== null &&
        "onRetry" in call.props.when,
    )?.props.when;
  expect(retryOf({})).toBeUndefined();
  expect(retryOf({ retry: { label: "再试", onRetry: () => {} } })).toMatchObject({ label: "再试" });
});

test("Notice 与 Banner 的 role：危险与警告是 alert，其余是 status", () => {
  expect(noticeRole("danger")).toBe("alert");
  expect(noticeRole("warning")).toBe("alert");
  expect(noticeRole("info")).toBe("status");
  expect(noticeRole("success")).toBe("status");
  expect(bannerRole("danger")).toBe("alert");
  expect(bannerRole("warning")).toBe("status");
  const notice = host(
    capture(() => Notice({ tone: "danger", children: null })),
    "div",
  );
  expect(notice.role).toBe("alert");
  expect(classes(notice.class)).toEqual(["ui-notice", "ui-notice--danger"]);
  const banner = host(
    capture(() => Banner({ tone: "warning", children: null })),
    "div",
  );
  expect(banner.role).toBe("status");
  expect(classes(banner.class)).toEqual(["ui-banner", "ui-banner--warning"]);
});

test("badgeClass 把语气与修饰映射为类名", () => {
  expect(badgeClass("neutral")).toBe("ui-badge");
  expect(badgeClass("ok")).toBe("ui-badge ui-badge--ok");
  expect(badgeClass("info")).toBe("ui-badge ui-badge--info");
  expect(badgeClass("warn")).toBe("ui-badge ui-badge--warn");
  expect(badgeClass("danger", { size: "md", count: true, wrap: true })).toBe(
    "ui-badge ui-badge--danger ui-badge--md ui-badge--count ui-badge--wrap",
  );
});

test("PageHeader：标题是 h1，focusable 才带 tabindex=-1，hidden 视觉隐藏整个页头", () => {
  const focusable = capture(() => PageHeader({ title: "页面", headingId: "t", focusable: true }));
  expect(host(focusable, "h1").tabindex).toBe("-1");
  expect(host(focusable, "h1").id).toBe("t");
  const plain = capture(() => PageHeader({ title: "页面" }));
  expect(host(plain, "h1").tabindex).toBeUndefined();
  expect(classes(host(plain, "header").class)).toEqual(["ui-page-header"]);
  const hidden = capture(() => PageHeader({ title: "页面", hidden: true }));
  expect(classes(host(hidden, "header").class)).toContain("ui-page-header--hidden");
});

test("PageHeader 的返回链接是路由内 Link，不是整页刷新的 <a>", () => {
  const back = { label: "返回", href: "/lots" };
  const outer = capture(() => PageHeader({ title: "页面", back }));
  // 返回链接在 <Show when={back}> 的子函数里渲染；单独求值该子函数，截获其中的 jsx 调用。
  const show = outer.find((call) => call.tag === Show && call.props.when === back);
  const render = show?.rest?.[0] ?? show?.props.children;
  if (typeof render !== "function") throw new Error("缺少返回链接的 Show");
  const inner = capture(() => render(() => back));
  const link = inner.find((call) => call.tag === Link);
  expect(link?.props.href).toBe("/lots");
  expect(classes(link?.props.class)).toEqual(["ui-page-header__back"]);
  expect(inner.some((call) => call.tag === "a")).toBe(false);
});

function clickOf(call: Captured | undefined): (event: unknown) => void {
  const handler = call?.props.onClick;
  if (typeof handler !== "function") throw new Error("缺少 onClick");
  return (event) => handler(event);
}

function keyEvent(key: string, composing = false) {
  const log = { prevented: 0, stopped: 0 };
  return {
    log,
    event: {
      key,
      isComposing: composing,
      preventDefault: () => {
        log.prevented += 1;
      },
      stopPropagation: () => {
        log.stopped += 1;
      },
    },
  };
}

test("Drawer 保持根壳层焦点陷阱契约：role=dialog、aria-modal、tabindex=-1、labelledby", () => {
  let closed = 0;
  const calls = capture(() =>
    Drawer({
      title: "详情",
      closeLabel: "关闭",
      headingId: "drawer-title",
      onClose: () => (closed += 1),
      children: null,
    }),
  );
  const aside = host(calls, "aside");
  expect(aside.role).toBe("dialog");
  expect(aside["aria-modal"]).toBe("true");
  expect(aside.tabindex).toBe("-1");
  expect(aside["aria-labelledby"]).toBe("drawer-title");
  expect(classes(aside.class)).toEqual(["ui-drawer", "ui-drawer--end"]);
  expect(host(calls, "h2").id).toBe("drawer-title");

  const onKeyDown = aside.onKeyDown as (event: unknown) => void;
  const composing = keyEvent("Escape", true);
  onKeyDown(composing.event);
  expect(closed).toBe(0);
  const escapeKey = keyEvent("Escape");
  onKeyDown(escapeKey.event);
  expect(closed).toBe(1);
  expect(escapeKey.log).toEqual({ prevented: 1, stopped: 1 });
});

test("Drawer 关闭键默认带 autofocus，autofocusClose=false 时去掉（嵌套弹窗关闭后还焦到触发按钮）", () => {
  const closeButton = (autofocusClose?: boolean): unknown => {
    const calls = capture(() =>
      Drawer({
        title: "a",
        closeLabel: "x",
        ...(autofocusClose === undefined ? {} : { autofocusClose }),
        onClose: () => {},
        children: null,
      }),
    );
    const button = calls.find((call) => typeof call.tag === "function" && call.props.label === "x");
    return button?.props.autofocus;
  };
  expect(closeButton()).toBe(true);
  expect(closeButton(true)).toBe(true);
  expect(closeButton(false)).toBe(false);
});

test("Drawer 的 busy 阻止 Escape 与遮罩关闭，dismissOnScrim=false 时遮罩不关闭", () => {
  let closed = 0;
  const busy = capture(() =>
    Drawer({
      title: "a",
      closeLabel: "x",
      busy: true,
      onClose: () => (closed += 1),
      children: null,
    }),
  );
  (host(busy, "aside").onKeyDown as (event: unknown) => void)(keyEvent("Escape").event);
  const click = { stopPropagation: () => {} };
  const scrim = busy.find((call) => classes(call.props.class).includes("ui-drawer__scrim"));
  clickOf(scrim)(click);
  expect(closed).toBe(0);

  const sticky = capture(() =>
    Drawer({
      title: "a",
      closeLabel: "x",
      side: "bottom",
      dismissOnScrim: false,
      onClose: () => (closed += 1),
      children: null,
    }),
  );
  expect(classes(host(sticky, "aside").class)).toContain("ui-drawer--bottom");
  const stickyScrim = sticky.find((call) => classes(call.props.class).includes("ui-drawer__scrim"));
  clickOf(stickyScrim)(click);
  expect(closed).toBe(0);
});

test("KvRow 的类名与手写行一致，追加类排在基类之后", () => {
  const plain = capture(() => KvRow({ term: "术语", children: "值" }));
  expect(host(plain, "div").class).toBe("ui-kv__row");
  expect(host(plain, "dd").class).toBe("ui-kv__value");
  const extra = capture(() =>
    KvRow({ term: "术语", class: "row-x", valueClass: "value-x", children: "值" }),
  );
  expect(host(extra, "div").class).toBe("ui-kv__row row-x");
  expect(host(extra, "dd").class).toBe("ui-kv__value value-x");
});

test("ConfirmActions 按是否给出 onConfirm 决定确认键类型，取消键总是普通按钮", () => {
  const buttons = (onConfirm?: () => void): Props[] =>
    capture(() =>
      ConfirmActions({
        cancelLabel: "取消",
        confirmLabel: "确认",
        onCancel: () => {},
        ...(onConfirm === undefined ? {} : { onConfirm }),
      }),
    )
      .filter((call) => call.tag === "button")
      .map((call) => call.props);
  expect(buttons().map((props) => props.type)).toEqual(["button", "submit"]);
  expect(buttons(() => {}).map((props) => props.type)).toEqual(["button", "button"]);
});
