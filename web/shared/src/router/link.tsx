// Link 组件：决定 href、激活态属性与点击拦截顺序。
// 拦截顺序必须保持不变；提前返回时调用方的 onClick 不会执行。

import type { JSX } from "@solidjs/web";
import { omit } from "solid-js";

import { createValueMemo } from "../reactive/memo";
import { useRouter } from "./context";
import { isInternalHref } from "./pattern";

type PassthroughAttributes = Omit<
  JSX.AnchorHTMLAttributes<HTMLAnchorElement>,
  "aria-current" | "children" | "class" | "href" | "onClick" | "rel" | "target"
>;

/** Link 的属性；其余属性原样透传给 `<a>`。 */
export interface LinkProps extends PassthroughAttributes {
  readonly href: string;
  readonly class?: JSX.ClassValue;
  /** 当前 href 与实际地址相同时追加的类名。 */
  readonly activeClass?: string;
  /**
   * 显式指定当前页语义；给出时覆盖按 href 与地址完全相等自动判定的结果。
   * 传 `"false"` 可明确表示不是当前页。
   */
  readonly "aria-current"?: JSX.AnchorHTMLAttributes<HTMLAnchorElement>["aria-current"];
  readonly rel?: string;
  /** 新标签页打开；同时决定 target 与是否拦截点击。 */
  readonly newTab?: boolean;
  /** 在拦截与可选的路由导航之后调用；见 onClickOnly。 */
  readonly onClick?: (event: MouseEvent) => void;
  /**
   * 与 onClick 一起给出且为 true 时禁止默认的客户端导航，但仍执行 preventDefault 并调用 onClick；
   * 此时外部链接同样会 preventDefault。没有 onClick 时本属性不影响点击（仅关闭路由预热）。
   */
  readonly onClickOnly?: boolean;
  readonly children?: JSX.Element;
}

function hasClassNames(value: JSX.ClassValue): boolean {
  if (value === undefined || value === null || typeof value === "boolean") {
    return false;
  }
  if (typeof value === "number") {
    return true;
  }
  if (typeof value === "string") {
    return value.trim() !== "";
  }
  if (Array.isArray(value)) {
    return value.some(hasClassNames);
  }
  return Object.entries(value).some(([name, enabled]) => enabled === true && name.trim() !== "");
}

/**
 * 客户端导航链接。
 *
 * 当前页判定使用 Router 的实际地址快照（pathname + search + hash）。
 * 路由导航和查询写入成功后，href 与地址栏完全一致才算当前页。
 * 导航链接带 query 时无法用整串 href 判断当前页，调用方可传 `aria-current` 显式覆盖该判定。
 */
export function Link(props: LinkProps): JSX.Element {
  const router = useRouter();
  // 在组件宿主内缓存 href：Solid 2.0 会把 `href={expr()}` 编译成懒 getter，
  // 事件处理器直接读取 `props.href` 会在无宿主上下文中触发 `useContext`/`useRouter` 异常。
  const href = createValueMemo(() => props.href);
  const active = createValueMemo(() =>
    router.isCurrentLocation !== undefined
      ? router.isCurrentLocation(href())
      : href() === router.currentLocationString(),
  );
  const external = createValueMemo(() => !isInternalHref(href()));
  const className = createValueMemo(() => {
    const mixed: JSX.ClassValue = [
      props.class,
      props.activeClass !== undefined && active() ? props.activeClass : undefined,
    ];
    return hasClassNames(mixed) ? mixed : undefined;
  });
  const rel = createValueMemo(() => props.rel ?? (external() ? "noopener noreferrer" : undefined));
  const newTab = createValueMemo(() => props.newTab === true);
  const onClickOnly = createValueMemo(() => props.onClickOnly === true);

  const handleClick = (event: MouseEvent): void => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.button !== 0) {
      return;
    }
    if (newTab()) {
      return;
    }
    const doDefault = props.onClick === undefined || !onClickOnly();
    if (doDefault && external()) {
      return;
    }
    event.preventDefault();
    if (doDefault && !external()) {
      router.push(href());
    }
    props.onClick?.(event);
  };

  const preloadRoute = (): void => {
    if (newTab() || onClickOnly() || external()) {
      return;
    }
    router.preload?.(href());
  };

  const attributes = omit(
    props,
    "href",
    "class",
    "activeClass",
    "aria-current",
    "rel",
    "newTab",
    "onClick",
    "onClickOnly",
    "children",
  );

  return (
    <a
      href={href()}
      onClick={handleClick}
      onPointerEnter={preloadRoute}
      onFocus={preloadRoute}
      class={className()}
      rel={rel()}
      target={newTab() ? "_blank" : undefined}
      aria-current={props["aria-current"] ?? (active() ? "page" : undefined)}
      {...attributes}
    >
      {props.children}
    </a>
  );
}
