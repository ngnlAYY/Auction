// 实时 WebSocket 地址：同源、单拍卖，并声明能解码 hello 的 independent_build。

import { expect, test } from "bun:test";
import { stubGlobal } from "@auction/web-shared/testing/cleanup-fixture";

import { websocketUrl } from "./protocol";
import { AUCTION_ID } from "./subscription-fixture";

test("websocket url declares the independent_build capability", () => {
  stubGlobal("window", { location: new URL("https://example.test") });
  const url = websocketUrl(AUCTION_ID);
  expect(url.ok).toBe(true);
  if (url.ok) {
    expect(url.value).toBe(
      `wss://example.test/api/v1/ws?auction_id=${AUCTION_ID}&independent_build=1`,
    );
  }
});
