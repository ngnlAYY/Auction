// 期号选项文案：世界已被筛选限定时省略世界名，全部世界时保留。

import { expect, test } from "bun:test";
import { envelopeText } from "@auction/web-shared/testing/envelope-fixture";
import { loadRenderModule } from "../../solid-render-fixture.test";
import { settle } from "../solid-dom-fixture";
import { withAdminTree } from "./settlement-tree-fixture.test";

const AUCTION_ID = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f1a2b";

function catalogReply(world: "main" | "isekai") {
  const data = {
    auctions: [
      {
        auction_id: AUCTION_ID,
        world_id: world,
        sequence: 5,
        settled_at: "2025-11-16T09:46:40.110000Z",
      },
    ],
    pagination: { page: 1, page_size: 10, total: 1 },
  };
  return { body: envelopeText(data, "ok", "结算目录已加载") };
}

async function periodOptionText(address: string): Promise<string> {
  const { page } = await loadRenderModule<typeof import("./page")>(
    `${import.meta.dir}/page.tsx`,
    "page",
  );
  let text = "";
  await withAdminTree(address, async (tree) => {
    tree.requests.installFetch([catalogReply("main")]);
    tree.mount(page);
    await settle();
    text =
      tree.find((node) => node.tag === "option" && node.getAttribute("value") === AUCTION_ID)
        ?.textContent ?? "";
  });
  return text;
}

test("选定单个世界后期号选项不再重复世界名，全部世界时保留", async () => {
  // 测试环境固定使用简体中文译文。
  const world = "主世界";
  const single = await periodOptionText("/settlement?world=main&page_size=10");
  expect(single).toContain("5");
  expect(single).not.toContain(world);
  const all = await periodOptionText("/settlement?page_size=10");
  expect(all).toContain(world);
});
