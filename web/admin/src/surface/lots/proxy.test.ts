// 代理竞价历史翻页读取期间保留上一页与翻页按钮；读取失败时撤下旧页并可重试。

import { expect, test } from "bun:test";
import { createCell } from "@auction/web-shared/reactive/cell";
import { jsonObjectAt, setAt } from "../../api/api-request-fixture";
import { LOT_ID } from "../../api/auction-contract-fixture";
import { adminFixtureBody } from "../../api/contract-text-fixture";
import { loadRenderModule } from "../../solid-render-fixture";
import { type EditorTest, present, settleEditor, withEditor } from "../auctions/editor-fixture";
import { createComponent } from "../solid-dom-fixture";

const LOADING = "正在加载代理历史……";

/** 每页用户名不同的代理历史回执；第 1 页满页，第 2 页只有一条。 */
function historyReply(page: number, size: number): Response {
  const body = adminFixtureBody("proxy-events");
  const event = { ...jsonObjectAt(body, "/data/proxy_events/0"), username: `Player${page}` };
  setAt(body, "/data/pagination", { page, page_size: size, total: size + 1 });
  setAt(
    body,
    "/data/proxy_events",
    Array.from({ length: page === 1 ? size : 1 }, () => event),
  );
  return Response.json(body);
}

/** 挂载真实弹窗；第 1 页立即返回，第 2 页的每次读取由用例决定。 */
async function withHistory(
  secondPage: (size: number, attempt: number) => Response | Promise<Response>,
  run: (page: EditorTest) => Promise<void>,
): Promise<void> {
  const { AdminProxyHistory } = await loadRenderModule<typeof import("./proxy")>(
    `${import.meta.dir}/proxy.tsx`,
    "AdminProxyHistory",
  );
  let attempts = 0;
  await withEditor(
    ({ reload }) =>
      createComponent(AdminProxyHistory, {
        lotId: LOT_ID,
        lotCode: "1",
        selectedLot: createCell<readonly [string, string] | null>([LOT_ID, "1"]),
        reloadGeneration: reload,
      }),
    run,
    async (path) => {
      const url = new URL(path, "https://auction.test");
      expect(url.pathname).toBe(`/api/v1/admin/lots/${LOT_ID}/proxy-events`);
      const size = Number(url.searchParams.get("page_size"));
      if (url.searchParams.get("page") === "1") return historyReply(1, size);
      attempts += 1;
      return secondPage(size, attempts);
    },
  );
}

test("翻页读取期间保留上一页与翻页按钮，落定后显示新页", async () => {
  const second = Promise.withResolvers<Response>();
  let requestedSize = 0;
  await withHistory(
    (size) => {
      requestedSize = size;
      return second.promise;
    },
    async (page) => {
      const next = present(page.button("下一页"), "下一页按钮");
      expect(page.text()).toContain("Player1");
      await page.click("下一页");
      expect(page.hasText(LOADING)).toBe(true);
      expect(page.button("下一页")).toBe(next);
      expect(page.text()).toContain("Player1");

      second.resolve(historyReply(2, requestedSize));
      await settleEditor();
      expect(page.hasText(LOADING)).toBe(false);
      expect(page.button("下一页")).toBe(next);
      expect(page.text()).toContain("Player2");
      expect(page.text()).not.toContain("Player1");
    },
  );
});

test("翻页失败时撤下上一页，重试成功后显示新页", async () => {
  await withHistory(
    (size, attempt) =>
      attempt === 1
        ? Response.json(
            { code: "storage_unavailable", message: "暂不可用", data: null, request_id: null },
            { status: 503 },
          )
        : historyReply(2, size),
    async (page) => {
      await page.click("下一页");
      expect(page.hasText("所需服务暂时不可用。请稍后再试。")).toBe(true);
      expect(page.text()).not.toContain("Player1");
      await page.click("重试");
      expect(page.text()).toContain("Player2");
    },
  );
});
