// Admin 订单详情：处置面板宿主与反馈常驻外层 Detail，不随刷新卸载；证据列表无键碰撞且响应更新。

import { expect, test } from "bun:test";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";

import { parseJsonObject } from "../../api/api-request-fixture";
import { adminFixtureText } from "../../api/contract-text-fixture";
import { requireElement, type withAdminTree } from "../settlement/settlement-tree-fixture";
import { settle } from "../solid-dom-fixture";
import { button, failure, present, reply, success } from "./consignment-fixture";
import { serveRoutes, withConsignmentPage } from "./consignment-page-fixture";

type Tree = Parameters<Parameters<typeof withAdminTree>[1]>[0];

const ORDER_JSON = JSON.parse(adminFixtureText("consignment-order-v2")) as {
  data: Record<string, unknown> & { contract_id: string; version: number };
};
const CONTRACT = ORDER_JSON.data.contract_id;
const EVIDENCE_ID = "30000000-0000-4000-8000-000000000002";
const ORDER = `/api/v2/admin/consignment/orders/${CONTRACT}`;
const EVIDENCE = `${ORDER}/evidence`;
const RESOLVE = `${ORDER}/resolve`;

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

function withOrderDetail(run: (tree: Tree, mount: () => void) => Promise<void>): Promise<void> {
  return withConsignmentPage<typeof import("./order-detail")>(
    `/consignment/orders/${CONTRACT}`,
    "order-detail.tsx",
    "detailPage",
    ({ detailPage }) => detailPage({ params: { contract_id: CONTRACT }, query: {} }),
    run,
  );
}

test.each([
  ["成功回执", "success", `处置已记录，订单版本 ${Number(ORDER_JSON.data.version) + 1}。`],
  ["409 stale_version 拒绝", "stale", "订单版本已变化，请刷新后确认。"],
] as const)(
  "处置结果在订单刷新重载后仍保留在常驻 Detail（%s）",
  async (_name, scenario, expectedText) => {
    await withOrderDetail(async (tree, mount) => {
      let orderReads = 0;
      const secondRead = Promise.withResolvers<Response>();
      // 断言中途失败时也放行第二次读取。
      cleanupAfterTest(() => secondRead.resolve(reply(success(ORDER_JSON.data))));
      serveRoutes(tree.requests, {
        [ORDER]: () => {
          orderReads += 1;
          if (orderReads === 1) return reply(success(ORDER_JSON.data));
          return secondRead.promise;
        },
        [EVIDENCE]: () => reply(success(emptyEvidence())),
        [RESOLVE]: (request) => {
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
        },
      });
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
    });
  },
);

test("未知写后手动刷新订单详情时，未决命令面板仍保留在常驻 Detail", async () => {
  await withOrderDetail(async (tree, mount) => {
    let resolves = 0;
    serveRoutes(tree.requests, {
      [ORDER]: () => reply(success(ORDER_JSON.data)),
      [EVIDENCE]: () => reply(success(emptyEvidence())),
      [RESOLVE]: () => {
        resolves += 1;
        return reply(failure(503, "outcome_unknown"));
      },
    });
    mount();
    await settle();
    submitResolve(tree);
    await settle();
    expect(resolves).toBe(1);
    expect(button(tree, "原样重试")).not.toBeNull();

    requireElement(button(tree, "刷新记录"), "刷新记录").click();
    await settle();
    expect(button(tree, "原样重试")).not.toBeNull();
  });
});

test("退件接管条目给出资产腿与处置表单要填的接管、消费、处置 ID", async () => {
  const intake = "30000000-0000-4000-8000-000000000011";
  const consumption = "30000000-0000-4000-8000-000000000012";
  const disposition = "30000000-0000-4000-8000-000000000013";
  await withOrderDetail(async (tree, mount) => {
    serveRoutes(tree.requests, {
      [ORDER]: () => reply(success(ORDER_JSON.data)),
      [EVIDENCE]: () =>
        reply(
          success({
            items: [
              {
                kind: "return_take",
                intake_id: intake,
                work_id: "30000000-0000-4000-8000-000000000014",
                original_round_id: "30000000-0000-4000-8000-000000000015",
                fence: 1,
                state: "consumed",
                return_evidence: {
                  leg: "cash_payout",
                  consumption_id: consumption,
                  disposition_id: disposition,
                },
              },
            ],
            total: 1,
            page: 1,
            page_size: 20,
          }),
        ),
    });
    mount();
    await settle();
    const codes = tree.elements((node) => node.tag === "code").map((node) => node.textContent);
    expect(codes).toEqual([intake, consumption, disposition]);
    // 腿与 ID 一起显示：卖款腿的消费 ID 不能用于原件退款，由维护者按表单说明取用。
    expect(present(tree, "资产腿: 现金卖款")).toBe(true);
  });
});

test("重复类型的证据条目无键碰撞，且同键条目刷新后响应式更新字段", async () => {
  await withOrderDetail(async (tree, mount) => {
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
    serveRoutes(tree.requests, {
      [ORDER]: () => reply(success(ORDER_JSON.data)),
      [EVIDENCE]: () => {
        evidenceReads += 1;
        return reply(success(evidenceReads === 1 ? firstPage : secondPage));
      },
    });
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
  });
});

test("证据翻页读取期间分页按钮保留；失败页可退回上一页", async () => {
  await withOrderDetail(async (tree, mount) => {
    let evidenceReads = 0;
    const secondPage = Promise.withResolvers<Response>();
    cleanupAfterTest(() => secondPage.resolve(reply(failure(503, "storage_unavailable"))));
    const firstPage = {
      items: [{ kind: "cash_use", purpose: "seller", state: "reserved", amount: 500 }],
      total: 40,
      page: 1,
      page_size: 20,
    };
    serveRoutes(tree.requests, {
      [ORDER]: () => reply(success(ORDER_JSON.data)),
      [EVIDENCE]: () => {
        evidenceReads += 1;
        return evidenceReads === 2 ? secondPage.promise : reply(success(firstPage));
      },
    });
    mount();
    await settle();
    const next = requireElement(button(tree, "下一页"), "下一页");
    next.click();
    await settle();
    expect(evidenceReads).toBe(2);
    expect(button(tree, "下一页")).toBe(next);

    secondPage.resolve(reply(failure(503, "storage_unavailable")));
    await settle();
    expect(button(tree, "下一页")).toBeNull();
    requireElement(button(tree, "上一页"), "上一页").click();
    await settle();
    expect(evidenceReads).toBe(3);
    expect(button(tree, "下一页")).not.toBeNull();
  });
});
