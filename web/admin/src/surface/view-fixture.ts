// 页面用例装配内存节点、独立中文译文与 Solid 挂载生命周期，并提供控件查询与可控的等待时钟。

import { expect, spyOn } from "bun:test";
import { LocaleSessionContext } from "@auction/web-shared/ui/i18n";
import { createComponent, createRoot, flush, untrack } from "solid-js";
import { loadRenderModule } from "../solid-render-fixture.test";
import { cleanupScope } from "../test-scope-fixture";
import { adminLocaleSession, installAdminTranslation } from "./admin-locale-fixture.test";
import {
  installTestDocument,
  mountNode,
  settle,
  type TestDocument,
  TestElement,
} from "./solid-dom-fixture";

/** 装配凭据导入夹具，参数来自同一具名组件的声明。 */
export async function loadCredentialForm() {
  const { CredentialFormFixture } = await loadRenderModule<
    Pick<typeof import("./credentials/form-fixture"), "CredentialFormFixture">
  >(new URL("./credentials/form-fixture.tsx", import.meta.url).pathname, "CredentialFormFixture");
  return CredentialFormFixture;
}

/** 装配凭据行或列表夹具，参数来自同一具名组件的声明。 */
export async function loadCredentialTable() {
  const { CredentialTableFixture } = await loadRenderModule<
    Pick<typeof import("./credentials/table-fixture"), "CredentialTableFixture">
  >(new URL("./credentials/table-fixture.tsx", import.meta.url).pathname, "CredentialTableFixture");
  return CredentialTableFixture;
}

/** 装配用户创建夹具，参数来自同一具名组件的声明。 */
export async function loadUserCreate() {
  const { UserCreateFixture } = await loadRenderModule<
    Pick<typeof import("./users/create-fixture"), "UserCreateFixture">
  >(new URL("./users/create-fixture.tsx", import.meta.url).pathname, "UserCreateFixture");
  return UserCreateFixture;
}

/** 装配真实用户筛选表单，参数来自生产组件声明。 */
export async function loadUserFilters() {
  const { AdminUserFilters } = await loadRenderModule<
    Pick<typeof import("./users/table"), "AdminUserFilters">
  >(new URL("./users/table.tsx", import.meta.url).pathname, "AdminUserFilters");
  return AdminUserFilters;
}

/**
 * 挂载一次并等待落定；用例结束、断言失败或超时都会释放响应式作用域、文档与译文替身。
 *
 * `locale` 为真时在默认语言会话的 Provider 内渲染，多排几轮微任务，并在卸载后再落定一次。
 */
export async function withAdminView<T>(
  render: () => unknown,
  run: (document: TestDocument, tree: TestElement) => Promise<T> | T,
  options: { readonly locale?: boolean } = {},
): Promise<T> {
  const localized = options.locale === true;
  const rounds = localized ? 64 : 48;
  const scope = cleanupScope();
  let disposeRoot = (): void => {};
  scope.defer(installAdminTranslation());
  const document = installTestDocument();
  scope.defer(document.restore);
  scope.defer(() => disposeRoot());
  const tree = createRoot((cleanup) => {
    disposeRoot = cleanup;
    return mountNode(
      document,
      localized
        ? createComponent(LocaleSessionContext, {
            value: adminLocaleSession,
            get children() {
              return render() as ReturnType<typeof LocaleSessionContext>;
            },
          })
        : () => untrack(render),
    );
  });
  await settle(rounds);
  const result = await run(document, tree);
  if (localized) {
    disposeRoot();
    await settle(rounds);
  }
  scope.dispose();
  return result;
}

/** 派发可取消的表单事件，并核对真实处理器阻止了默认提交。 */
export function submitForm(node: TestElement): void {
  const handler = node.attributes.onSubmit;
  if (node.tag !== "form" || typeof handler !== "function") {
    throw new Error("表单没有提交处理器");
  }
  const event = new Event("submit", { bubbles: true, cancelable: true });
  Object.defineProperty(event, "currentTarget", { value: node });
  handler(event);
  expect(event.defaultPrevented).toBe(true);
}

/** 按 DOM id 获取节点；缺失时立即令用例失败。 */
export function field(document: TestDocument, id: string): TestElement {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`找不到控件 #${id}`);
  return node;
}

/** 取出恰好一个节点，避免重复控件时误触发其他分支。 */
export function onlyNode(nodes: readonly TestElement[], label: string): TestElement {
  const node = nodes[0];
  if (nodes.length !== 1 || node === undefined) throw new Error(`${label} 应恰有一个节点`);
  return node;
}

/** 按选择器唯一定位控件或容器。 */
export function onlyElement(document: TestDocument, selector: string): TestElement {
  return onlyNode(document.querySelectorAll(selector), selector);
}

/** 对控件发出焦点事件，并刷新事件造成的响应式更新。 */
export function focusControl(node: TestElement): void {
  node.focus();
  const handler = node.attributes.onFocus;
  if (typeof handler !== "function") throw new Error("控件没有焦点处理器");
  handler({ currentTarget: node });
  flush();
}

/** 查找实际渲染的按钮；无匹配时返回空供测试检查卸载。 */
export function findButton(document: TestDocument, label: string): TestElement | null {
  return document.querySelectorAll("button").find((node) => node.textContent === label) ?? null;
}

export function button(document: TestDocument, label: string): TestElement {
  const node = findButton(document, label);
  if (node === null) throw new Error(`找不到按钮「${label}」`);
  return node;
}

/** 在启用的真实按钮上触发真实处理器，并刷新异步和响应式更新。 */
export async function clickButton(document: TestDocument, label: string): Promise<void> {
  const node = button(document, label);
  if (node.hasAttribute("disabled") || typeof node.attributes.onClick !== "function") {
    throw new Error(`按钮「${label}」当前不可用`);
  }
  node.click();
  await settle();
}

/** 查询内存树中与目标文本完全相同的节点。 */
export function hasText(document: TestDocument, text: string): boolean {
  return containsText(document.roots, text);
}

function containsText(node: unknown, text: string): boolean {
  if (typeof node === "function") return containsText(node(), text);
  if (Array.isArray(node)) return node.some((child) => containsText(child, text));
  if (node instanceof TestElement) {
    return node.tag === "#text" ? node.text === text : containsText(node.nodes, text);
  }
  return node === text;
}

/** 内存版 `sleep`：由用例按延时推进，取消后的任务不会被唤醒。 */
export async function installManualSleep() {
  interface Waiter {
    readonly milliseconds: number;
    finish(completed: boolean): void;
  }
  const waiting = new Set<Waiter>();
  const timer = await import("@auction/web-shared/platform/timer");
  const sleep = spyOn(timer, "sleep").mockImplementation((milliseconds, signal) => {
    if (signal?.aborted) {
      return Promise.resolve(false);
    }
    return new Promise<boolean>((resolveWait) => {
      const abort = () => waiter.finish(false);
      const waiter: Waiter = {
        milliseconds,
        finish(completed) {
          waiting.delete(waiter);
          signal?.removeEventListener("abort", abort);
          resolveWait(completed);
        },
      };
      waiting.add(waiter);
      signal?.addEventListener("abort", abort, { once: true });
    });
  });
  // 后登记的先执行：先放走仍在等待的任务，再撤掉替身。
  const scope = cleanupScope();
  scope.defer(() => sleep.mockRestore());
  scope.defer(() => {
    for (const waiter of waiting) {
      waiter.finish(false);
    }
  });
  return {
    pending(milliseconds: number): number {
      return [...waiting].filter((waiter) => waiter.milliseconds === milliseconds).length;
    },
    async advance(milliseconds: number): Promise<void> {
      const due = [...waiting].filter((waiter) => waiter.milliseconds === milliseconds);
      expect(due.length).toBeGreaterThan(0);
      for (const waiter of due) {
        waiter.finish(true);
      }
      await settle(64);
    },
    restore: scope.dispose,
  };
}
