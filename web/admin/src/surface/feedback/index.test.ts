// 反馈页核心行为：列表只给未处置条目提供操作；确认处置后结果未知时以原 command_id 与原正文重试。

import { expect, test } from "bun:test";
import {
  jsonObjectAt,
  parseJsonObject,
  type RecordedRequest,
  type Reply,
} from "../../api/api-request-fixture";
import { adminFixtureBody } from "../../api/t11-contract-fixture.test";
import { loadRenderModule } from "../../solid-render-fixture.test";
import {
  installT11Fetch,
  t11Buttons,
  t11Reply,
  withT11AdminPage,
} from "../dashboard/t11-page-fixture.test";
import { fireT11Event, oneT11Element, settleT11View } from "../dashboard/t11-solid-fixture.test";
import { findAll, type TestElement } from "../solid-dom-fixture";

const OPEN_FEEDBACK_ID = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f2002";

const UNAVAILABLE: Reply = {
  status: 503,
  body: '{"code":"storage_unavailable","message":"暂不可用","data":null,"request_id":null}',
};

/** 把共享样本调整为请求所选的筛选与每页数量，再按状态裁剪条目。 */
function listReply(request: RecordedRequest): Reply {
  const url = new URL(request.url, "https://auction.test");
  const status = url.searchParams.get("status");
  const body = adminFixtureBody("feedback-list");
  const data = jsonObjectAt(body, "/data");
  data.page_size = Number(url.searchParams.get("page_size"));
  if (status === "open") {
    data.entries = [jsonObjectAt(body, "/data/entries/0")];
    data.total = 1;
  }
  return { body: JSON.stringify(body) };
}

function retryButton(tree: TestElement): TestElement {
  const panel = oneT11Element(
    findAll(
      tree,
      (element) => element.tag === "section" && element.getAttribute("aria-label") === "未决操作",
    ),
    "反馈页未决面板",
  );
  return oneT11Element(
    findAll(panel, (element) => element.tag === "button"),
    "页内原样重试",
  );
}

async function withFeedbackPage(
  url: string,
  run: (page: {
    readonly tree: TestElement;
    readonly reads: string[];
    readonly writes: RecordedRequest[];
  }) => Promise<void>,
  respondToWrite: (request: RecordedRequest, attempt: number) => Reply = () => UNAVAILABLE,
): Promise<void> {
  const { page: Page } = await loadRenderModule<typeof import("./index")>(
    new URL("./index.tsx", import.meta.url).pathname,
    "page",
  );
  const reads: string[] = [];
  const writes: RecordedRequest[] = [];
  const fetch = installT11Fetch((request) => {
    if (request.url === "/health/ready") {
      return t11Reply({ ready: true });
    }
    if (request.method === "POST" && request.url.startsWith("/api/v1/browser-errors?")) {
      return t11Reply(null);
    }
    if (request.method === "POST") {
      writes.push(request);
      return respondToWrite(request, writes.length);
    }
    reads.push(request.url);
    return listReply(request);
  });
  try {
    await withT11AdminPage(url, Page, async ({ tree }) => {
      await run({ tree, reads, writes });
    });
  } finally {
    fetch.restore();
  }
}

test("feedback_list_offers_actions_only_for_open_entries_and_renders_plain_text", async () => {
  await withFeedbackPage("/feedback?status=all", async ({ tree }) => {
    // 两条反馈里只有一条未处置：只有它带“标记已处理”“不采纳”两个操作。
    expect(t11Buttons(tree, "标记已处理")).toHaveLength(1);
    expect(t11Buttons(tree, "不采纳")).toHaveLength(1);
    // 换行保留在文本节点里，由样式展示；不存在把正文当作标记解析的节点。
    expect(tree.textContent).toContain("出价按钮点了没反应");
    expect(tree.textContent).toContain("0.1.15 已修复");
    expect(tree.textContent).toContain("FixtureUser");
    expect(tree.textContent).toContain("未经核实");
  });
});

test("feedback_disposition_retries_with_the_original_command_id_and_body", async () => {
  await withFeedbackPage(
    "/feedback",
    async ({ tree, reads, writes }) => {
      expect(reads).toEqual(["/api/v1/admin/feedback?status=open&page=1&page_size=10"]);
      fireT11Event(oneT11Element(t11Buttons(tree, "标记已处理"), "行内处理按钮"), "onClick");
      await settleT11View();
      const note = oneT11Element(
        findAll(tree, (element) => element.id === "feedback-disposition-note"),
        "备注输入",
      );
      fireT11Event(note, "onInput", "  已核对  ");
      await settleT11View();
      fireT11Event(oneT11Element(t11Buttons(tree, "确认"), "确认处置"), "onClick");
      await settleT11View();

      // 首次发送得到 503（结果未知）：未决区保留命令，列表不重读。
      expect(writes).toHaveLength(1);
      expect(writes[0]?.url).toBe(`/api/v1/admin/feedback/${OPEN_FEEDBACK_ID}/disposition`);
      const first = parseJsonObject(writes[0]?.body ?? "", "首次处置");
      expect(first).toMatchObject({ disposition: "resolved", note: "已核对" });
      expect(reads).toHaveLength(1);

      fireT11Event(retryButton(tree), "onClick");
      await settleT11View();
      expect(writes).toHaveLength(2);
      expect(writes[1]).toEqual(writes[0]);
      // 重试成功后宿主推进读取世代，列表重读。
      expect(reads).toHaveLength(2);
    },
    // 第一次发送得到 503（结果未知），第二次（原样重试）成功。
    (_request, attempt) =>
      attempt === 1
        ? UNAVAILABLE
        : t11Reply({
            feedback: {
              id: OPEN_FEEDBACK_ID,
              disposition: "resolved",
              handled_at: "2026-12-18T10:00:00.000000Z",
              replayed: true,
            },
          }),
  );
});
