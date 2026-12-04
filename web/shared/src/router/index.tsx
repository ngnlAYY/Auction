// 共享路由模块入口：路由表、匹配上下文、Link 与 RouteOutlet 的公共导出。

export type { Router } from "./context";
export { createRouter, RouterContext, useRouter } from "./context";
export { writeLocationPreservingScroll } from "./history";
export { Link } from "./link";
export type {
  RoutePage,
  RoutePageComponent,
  RoutePageLoader,
  RoutePageProps,
} from "./outlet";
export { lazyPage, pageComponent, RouteOutlet } from "./outlet";
export type {
  RouteDefinition,
  RouteMatch,
} from "./pattern";
