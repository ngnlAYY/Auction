// Admin 订单详情：处置面板宿主与反馈常驻外层 Detail，不随刷新卸载；证据列表无键碰撞且响应更新。

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

import {
  installFixtureFetch,
  parseJsonObject,
  recordRequest,
  TEST_SESSION_BODY,
} from "../../api/api-request-fixture";
import { loadRenderModule } from "../../solid-render-fixture.test";
import { requireElement, withAdminTree } from "../settlement/settlement-tree-fixture.test";
import { settle } from "../solid-dom-fixture";
import { failure, success } from "./fixtures";

type Tree = Parameters<Parameters<typeof withAdminTree>[1]>[0];

const FIXTURES = new URL(
  "../../../../../crates/auction-contracts/tests/fixtures/admin/",
  import.meta.url,
);
const ORDER_JSON = JSON.parse(
  readFileSync(new URL("consignment-order-v2.json", FIXTURES), "utf8"),
) as {
  data: Record<string, unknown> & { contract_id: string; version: number };
};
const CONTRACT = ORDER_JSON.data.contract_id;
const EVIDENCE_ID = "30000000-0000-4000-8000-000000000002";
const SESSION = "/api/v1/admin/session";
const ORDER = `/api/v2/admin/consignment/orders/${CONTRACT}`;
const EVIDENCE = `${ORDER}/evidence`;
const RESOLVE = `${ORDER}/resolve`;

function path(request: ReturnType<typeof recordRequest>): string {
  return new URL(request.url, "https://auction.test").pathname;
}

function reply(value: { readonly status?: number; readonly body: string }): Response {
  return new Response(value.body, { status: value.status ?? 200 });
}

function button(tree: Pick<Tree, "find">, text: string) {
  return tree.find((node) => node.tag === "button" && node.textContent === text);
}

function present(tree: Pick<Tree, "find">, text: string): boolean {
  return tree.find((node) => node.textContent.includes(text)) !== null;
}

function emptyEvidence() {
  return { items: [], total: 0, page: 1, page_size: 20 };
}

function submitResolve(tree: Tree): void {
  const select = requireElement(
    tree.find((node) => node.getAttribute("id") === "resolve-action"),
    "处置动作",
  );
  select.value = "refund_lost";
  select.change();
  requireElement(
    tree.find((node) => node.getAttribute("id") === "resolve-evidence"),
    "依据 ID",
  ).input(EVIDENCE_ID);
  requireElement(
    tree.find((node) => node.tag === "form"),
    "处置表单",
  ).submit();
}

async function withOrderDetail(
  run: (tree: Tree, mount: () => void) => Promise<void>,
): Promise<void> {
  await withAdminTree(`/consignment/orders/${CONTRACT}`, async (tree) => {
    const { detailPage } = await loadRenderModule<typeof import("./order-detail")>(
      `${import.meta.dir}/order-detail.tsx`,
      "detailPage",
    );
    await run(tree, () =>
      tree.mount(() => detailPage({ params: { contract_id: CONTRACT }, query: {} })),
    );
  });
}

test.each([
  ["成功回执", "success", `处置已记录，订单版本 ${Number(ORDER_JSON.data.version) + 1}。`],
  ["409 stale_version 拒绝", "stale", "订单版本已变化，请刷新后确认。"],
] as const)(
  "处置结果在订单刷新重载后仍保留在常驻 Detail（%s）",
  async (_name, scenario, expectedText) => {
    await withOrderDetail(async (tree, mount) => {
      tree.requests.installBrowserRequest();
      let orderReads = 0;
      const secondRead = Promise.withResolvers<Response>();
      const restore = installFixtureFetch(async (input, init) => {
        const request = recordRequest(input, init);
        switch (path(request)) {
          case SESSION:
            return Response.json(TEST_SESSION_BODY);
          case ORDER:
            orderReads += 1;
            if (orderReads === 1) return reply(success(ORDER_JSON.data));
            return secondRead.promise;
          case EVIDENCE:
            return reply(success(emptyEvidence()));
          case RESOLVE: {
            if (scenario === "stale") {
              return reply(failure(409, "stale_version"));
            }
            const body = parseJsonObject(request.body, "订单处置命令");
            return reply(
              success({
                schema_version: 2,
                operation: "resolve",
                disposition: "resolution_recorded",
                command_id: body.command_id,
                contract_id: CONTRACT,
                contract_version: Number(ORDER_JSON.data.version) + 1,
                action: "refund_lost",
                resolution_id: "30000000-0000-4000-8000-000000000003",
              }),
            );
          }
          default:
            throw new Error(`未预期请求 ${path(request)}`);
        }
      });
      try {
        mount();
        await settle();
        submitResolve(tree);
        await settle();
        // 第二次订单读取仍在途（<Match when={order()}> 已卸载 OrderResolvePanel），但反馈必须已保留。
        expect(orderReads).toBe(2);
        expect(present(tree, expectedText)).toBe(true);

        secondRead.resolve(
          reply(success({ ...ORDER_JSON.data, version: Number(ORDER_JSON.data.version) + 1 })),
        );
        await settle();
        expect(present(tree, expectedText)).toBe(true);
      } finally {
        secondRead.resolve(reply(success(ORDER_JSON.data)));
        restore();
      }
    });
  },
);

test("未知写后手动刷新订单详情时，未决命令面板仍保留在常驻 Detail", async () => {
  await withOrderDetail(async (tree, mount) => {
    tree.requests.installBrowserRequest();
    let resolves = 0;
    const restore = installFixtureFetch(async (input, init) => {
      const request = recordRequest(input, init);
      switch (path(request)) {
        case SESSION:
          return Response.json(TEST_SESSION_BODY);
        case ORDER:
          return reply(success(ORDER_JSON.data));
        case EVIDENCE:
          return reply(success(emptyEvidence()));
        case RESOLVE:
          resolves += 1;
          return reply(failure(503, "outcome_unknown"));
        default:
          throw new Error(`未预期请求 ${path(request)}`);
      }
    });
    try {
      mount();
      await settle();
      submitResolve(tree);
      await settle();
      expect(resolves).toBe(1);
      expect(button(tree, "原样重试")).not.toBeNull();

      requireElement(button(tree, "刷新记录"), "刷新记录").click();
      await settle();
      expect(button(tree, "原样重试")).not.toBeNull();
    } finally {
      restore();
    }
  });
});

test("重复类型的证据条目无键碰撞，且同键条目刷新后响应式更新字段", async () => {
  await withOrderDetail(async (tree, mount) => {
    tree.requests.installBrowserRequest();
    let evidenceReads = 0;
    const firstPage = {
      items: [
        { kind: "cash_use", purpose: "seller", state: "reserved", amount: 500 },
        { kind: "cash_use", purpose: "seller", state: "reserved", amount: 500 },
        {
          kind: "blocker",
          blocker: "funding_boundary",
          since: "2026-11-18T00:00:00Z",
          resolved: false,
        },
      ],
      total: 3,
      page: 1,
      page_size: 20,
    };
    const secondPage = {
      items: [
        { kind: "cash_use", purpose: "seller", state: "sent", amount: 500 },
        { kind: "cash_use", purpose: "seller", state: "reserved", amount: 500 },
        {
          kind: "blocker",
          blocker: "funding_boundary",
          since: "2026-11-18T00:00:00Z",
          resolved: true,
        },
      ],
      total: 3,
      page: 1,
      page_size: 20,
    };
    const restore = installFixtureFetch(async (input, init) => {
      const request = recordRequest(input, init);
      switch (path(request)) {
        case SESSION:
          return Response.json(TEST_SESSION_BODY);
        case ORDER:
          return reply(success(ORDER_JSON.data));
        case EVIDENCE:
          evidenceReads += 1;
          return reply(success(evidenceReads === 1 ? firstPage : secondPage));
        default:
          throw new Error(`未预期请求 ${path(request)}`);
      }
    });
    try {
      mount();
      await settle();
      const rows = tree.elements(
        (node) =>
          node.getAttribute("class")?.includes("admin-consignment-detail__evidence-item") ?? false,
      );
      expect(rows).toHaveLength(3);
      expect(rows[2]?.textContent).toContain("否");

      requireElement(button(tree, "刷新记录"), "刷新记录").click();
      await settle();
      const updatedRows = tree.elements(
        (node) =>
          node.getAttribute("class")?.includes("admin-consignment-detail__evidence-item") ?? false,
      );
      expect(updatedRows).toHaveLength(3);
      expect(updatedRows[2]?.textContent).toContain("是");
    } finally {
      restore();
    }
  });
});
