// Admin 寄售页面行为测试的挂载与按路径应答样板；页面走真实 JSX 内存运行时与会话复核。

import type { JSX } from "@solidjs/web";

import {
  type AdminRequestHarness,
  type RecordedRequest,
  recordRequest,
  TEST_SESSION_BODY,
} from "../../api/api-request-fixture";
import { loadRenderModule } from "../../solid-render-fixture.test";
import { withAdminTree } from "../settlement/settlement-tree-fixture.test";
import { requestPath } from "./consignment-fixture";

/** 写命令发出前会话复核 GET 的路径部分。 */
export const SESSION = "/api/v1/admin/session";

type Tree = Parameters<Parameters<typeof withAdminTree>[1]>[0];

/** 一个路径的内存应答。 */
type Route = (request: RecordedRequest) => Response | Promise<Response>;

/**
 * 安装按请求路径应答的内存传输，随页面树一并还原。会话复核缺省回固定回执，可被
 * `routes` 覆盖；未登记的路径抛错。`calls` 按到达顺序记录全部路径，含会话复核。
 */
export function serveRoutes(
  requests: AdminRequestHarness,
  routes: Readonly<Record<string, Route>>,
): { readonly calls: readonly string[] } {
  const calls: string[] = [];
  requests.installBrowserRequest();
  requests.installFetchHandler(async (input, init) => {
    const request = recordRequest(input, init);
    const path = requestPath(request);
    calls.push(path);
    const route = routes[path];
    if (route !== undefined) return route(request);
    if (path === SESSION) return Response.json(TEST_SESSION_BODY);
    throw new Error(`未预期的内存请求 ${path}`);
  });
  return { calls };
}

/** 在内存页面树里装配本目录的一个寄售组件；`mount` 由用例在准备好传输后调用。 */
export function withConsignmentPage<M extends object>(
  path: string,
  file: string,
  exportName: keyof M & string,
  render: (module: M) => JSX.Element,
  run: (tree: Tree, mount: () => void) => Promise<void>,
): Promise<void> {
  return withAdminTree(path, async (tree) => {
    const module = await loadRenderModule<M>(`${import.meta.dir}/${file}`, exportName);
    await run(tree, () => tree.mount(() => render(module)));
  });
}
