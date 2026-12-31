// 登录返回地址与需要认证入口的链接生成。
// 首次同源地址在 Router 规范化前保存；登录 key 不经过这里，也不进入任何地址状态。

import { createCell } from "@auction/web-shared/reactive/cell";
import { useRouter } from "@auction/web-shared/router";
import { percentDecode } from "@auction/web-shared/router/pattern";
import { createContext, useContext } from "solid-js";

import { queryPairsString } from "../query/serialization";

/** 在 Router 首次规范化地址期间才可以用首次同源 pathname + search 回退。 */
export class InitialLoginReturnLocation {
  readonly value: string;
  private readonly available = createCell(true);

  constructor(value: string) {
    this.value = value;
  }

  /** 首次规范化结束后，禁止在同一 pathname 上重新采用已经离开的查询。 */
  expire(): void {
    this.available.set(false);
  }

  /** 仅在首次规范化期间为同一路径提供备选地址。 */
  forPathname(pathname: string): string | null {
    return this.available() && this.value.split("?", 1)[0] === pathname ? this.value : null;
  }
}

export function initialLoginReturnLocation(): InitialLoginReturnLocation {
  const value = browserPathAndSearch() ?? "/";
  return new InitialLoginReturnLocation(safeReturnPath(value));
}

export const InitialLoginReturnLocationContext = createContext<InitialLoginReturnLocation | null>(
  null,
);

function hasAsciiControl(value: string): boolean {
  for (const character of value) {
    const code = character.codePointAt(0) ?? 0;
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

export function safeReturnPath(value: string | null): string {
  if (value === null) {
    return "/";
  }
  if (
    !value.startsWith("/") ||
    value.startsWith("//") ||
    value.includes("\\") ||
    value.includes("#") ||
    hasAsciiControl(value) ||
    pointsToLogin(value)
  ) {
    return "/";
  }
  return value;
}

/** 按浏览器消解点号段、路由解码路径段之后的结果判断，避免换个写法又回跳到登录页。 */
function pointsToLogin(value: string): boolean {
  const { pathname } = new URL(value, "https://return.invalid");
  const path = pathname.endsWith("/") ? pathname.slice(0, -1) : pathname;
  return path.split("/").map(percentDecode).join("/") === "/login";
}

/** 为需要认证的 CTA 保存当前 pathname 与 search；直接登录入口不携带返回地址。
 *
 * 本函数调用 `useRouter()` / `useContext()`，须在拥有组件宿主的上下文内求值：不能在事件处理器
 * 中调用；传给自定义组件（如 `<Link href={loginHrefForCurrentLocation()} />`）时，仅当目标组件在
 * 组件宿主体内通过 `createValueMemo` 固定该属性时才是安全的，否则事件读取懒 getter 仍会触发异常。
 * 初始地址上下文在 Router 启动后失效。链接节点复用时，由路由快照触发重读地址栏，
 * 使 href 随同路径导航和查询写入重算。
 */
export function loginHrefForCurrentLocation(): string {
  const router = useRouter();
  router.currentLocationString();
  const initial = useContext(InitialLoginReturnLocationContext);
  const returnTo = currentPathAndSearch(initial);
  if (returnTo === null) {
    return "/login";
  }
  // 旧版用 Router state 保存来源；根路径本就是登录页默认返回值，地址栏保持裸 `/login`。
  if (returnTo === "/") {
    return "/login";
  }
  return `/login?${queryPairsString([["return_to", returnTo]])}`;
}

function currentPathAndSearch(initial: InitialLoginReturnLocation | null): string | null {
  const current = browserPathAndSearch();
  if (current === null) {
    return null;
  }
  if (current.includes("?")) {
    return safeReturnPath(current) === current ? current : null;
  }
  const initialValue = initial?.forPathname(current) ?? null;
  if (initialValue !== null && safeReturnPath(initialValue) === initialValue) {
    return initialValue;
  }
  return safeReturnPath(current) === current ? current : null;
}

function browserPathAndSearch(): string | null {
  if (typeof window === "undefined") {
    return null;
  }
  let pathname: string;
  try {
    pathname = window.location.pathname;
  } catch {
    return null;
  }
  let search: string;
  try {
    search = window.location.search;
  } catch {
    search = "";
  }
  return `${pathname}${search}`;
}
