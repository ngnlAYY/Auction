// 代理新建表单的初始模式跟随冻结策略，上限输入预填以 K 为单位的纯数字。

import { expect, test } from "bun:test";
import { useConfirmCommand } from "@auction/web-shared/net/commands";
import { createCell } from "@auction/web-shared/reactive/cell";
import { cleanupAfterTest, stubGlobal } from "@auction/web-shared/testing/cleanup-fixture";
import { children, createEffect, createRoot, flush, Show, untrack } from "solid-js";

import { type PendingProxyCommand, PublicCommandIdentityContext } from "../pending";

const { initialProxyMode, ProxyCreateForm } = await import("./create");
const { ProxyAuthorizationForm } = await import("./authorization");
const { initialProxyAmount } = await import("../pending");
const { parseCreditAmount } = await import("../../catalog/presentation");

test("代理上限预填为以 K 为单位的纯数字，并仍按 K 解析", () => {
  expect(initialProxyAmount(61_500)).toBe("62");
  expect(initialProxyAmount(1_005_000)).toBe("1005");
  expect(initialProxyAmount(0)).toBe("");
  expect(parseCreditAmount(initialProxyAmount(61_500))).toBe(62_000);
  expect(parseCreditAmount("62")).toBe(62_000);
  expect(parseCreditAmount("1.5M")).toBe(1_500_000);
});

test("代理上限输入仍拒绝非法写法", () => {
  expect(parseCreditAmount("62.5")).toBeNull();
  expect(parseCreditAmount("1.0005M")).toBeNull();
});

test("initial_mode_follows_the_frozen_default：初始模式跟随冻结默认值", () => {
  expect(initialProxyMode("slow", true)).toBe("slow");
  expect(initialProxyMode("slow", false)).toBe("fast");
  expect(initialProxyMode("fast", true)).toBe("fast");
  expect(initialProxyMode("fast", false)).toBe("fast");
  expect(initialProxyMode(null, true)).toBeNull();
  expect(initialProxyMode("Slow", true)).toBeNull();
  expect(initialProxyMode("", true)).toBeNull();
});

class CapturedElement {
  constructor(
    readonly tag: string,
    readonly attributes: Record<string, unknown>,
    readonly children: readonly unknown[],
  ) {}
}

function captureJsx(
  tag: unknown,
  attributes: Record<string, unknown> | null,
  ...nodes: unknown[]
): unknown {
  const props = attributes ?? {};
  if (typeof tag === "string") return new CapturedElement(tag, props, nodes);
  const child = nodes.length === 1 ? nodes[0] : nodes;
  if (tag === Show) {
    const when = props.when;
    return when ? (typeof child === "function" ? child(() => when) : child) : props.fallback;
  }
  return typeof tag === "function" ? tag({ ...props, children: child }) : nodes;
}

function renderedElements(node: unknown): CapturedElement[] {
  if (node instanceof CapturedElement) {
    return [node, ...node.children.flatMap(renderedElements)];
  }
  return Array.isArray(node) ? node.flatMap(renderedElements) : [];
}

/** 收集表单首帧节点；后续经实际事件处理器观察响应式状态。 */
function renderOnce(form: () => unknown): CapturedElement[] {
  const restoreJsx = stubGlobal("jsx", captureJsx);
  let elements: CapturedElement[] = [];
  const fixture = PublicCommandIdentityContext({
    value: { userId: "viewer" },
    get children() {
      elements = untrack(() => renderedElements(form()));
      return null;
    },
  });
  // 由一个 effect 持续读取：无人订阅的 memo 会连同其中的 effect 一起被回收，后续更新就看不到了。
  createEffect(
    children(() => fixture),
    () => {},
  );
  flush();
  restoreJsx();
  return elements;
}

test("终阶段与最低价上涨后，未改写的草稿退为快速并跟随新下限", () => {
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    const command = useConfirmCommand<PendingProxyCommand>();
    const allowSlow = createCell(true);
    const minimum = createCell(62_000);
    const elements = renderOnce(() =>
      ProxyCreateForm({
        lotId: "lot-1",
        get initialMinimum() {
          return minimum();
        },
        lotStatus: "live",
        get allowSlow() {
          return allowSlow();
        },
        defaultMode: "slow",
        canSubmit: true,
        blocked: false,
        blockedReason: "",
        command,
        onSubmit: () => {},
        onClose: () => {},
      }),
    );
    allowSlow.set(false);
    minimum.set(90_000);
    flush();
    const submit = elements.find((node) => node.tag === "form")?.attributes.onSubmit;
    if (typeof submit !== "function") throw new Error("表单未绑定提交事件");
    submit({ preventDefault() {} });
    expect(command.confirmation.peek()).toMatchObject({ amount: 90_000, mode: "fast" });
  });
});

test("不能再降低上限时撤销不可见的确认草稿", () => {
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    const command = useConfirmCommand<PendingProxyCommand>();
    command.begin("150000", (commandId) => ({
      kind: "lower",
      userId: "viewer",
      authorizationId: "authorization-1",
      amount: 150_000,
      commandId,
    }));
    const nextBid = createCell(62_000);
    renderOnce(() =>
      ProxyAuthorizationForm({
        lotId: "lot-1",
        currentPrice: 61_000,
        get nextBid() {
          return nextBid();
        },
        lotStatus: "live",
        proxy: {
          authorization_id: "authorization-1",
          status: "active",
          maximum_amount: 200_000,
          capabilities: { can_lower: true, waiting: true, at_maximum: false },
        } as unknown as Parameters<typeof ProxyAuthorizationForm>[0]["proxy"],
        canSubmit: true,
        command,
        onSubmit: () => {},
        onClose: () => {},
      }),
    );
    flush();
    expect(command.confirmation.peek()).not.toBeNull();
    nextBid.set(200_000);
    flush();
    expect(command.confirmation.peek()).toBeNull();
  });
});
