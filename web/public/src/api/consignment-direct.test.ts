// 免登录登记与命令查询：本地失败关闭与回执身份绑定。

import { expect, test } from "bun:test";

import {
  acceptedReceipt,
  COMMAND_ID,
  EQUIPMENT_URL,
  receipt,
} from "../surface/consignment/private-fixture.test";
import { fakeFetch, LISTING_A, response } from "../surface/consignment/read-fixture.test";
import { fetchDirectCommand, registerDirectListing } from "./consignment-direct";

const SIGNAL = () => new AbortController().signal;
const OTHER_COMMAND = "00000000-0000-4000-8000-000000000011";
const REGISTER = {
  command_id: COMMAND_ID,
  seller_game_name: "Fake Seller",
  equipment_url: EQUIPMENT_URL,
  price: 101,
};

test("免登录登记在本地拒绝非法命令 ID 与标价，且不发请求", async () => {
  const transport = fakeFetch(() => acceptedReceipt());
  try {
    expect(
      await registerDirectListing({ ...REGISTER, command_id: "fixture-only" }, SIGNAL()),
    ).toEqual({ ok: false, error: { status: 400, code: "invalid_command_id" } });
    expect(await registerDirectListing({ ...REGISTER, price: 0 }, SIGNAL())).toEqual({
      ok: false,
      error: { status: 400, code: "invalid_listing_request" },
    });
    expect(transport.requests).toHaveLength(0);
  } finally {
    transport.restore();
  }
});

test("免登录登记与命令查询拒绝不属于本命令的回执", async () => {
  let receiptCommand = COMMAND_ID;
  const transport = fakeFetch(({ url }) =>
    url.pathname.startsWith("/api/v1/consignment/direct-commands/")
      ? response({
          result: { http_status: 202, code: "accepted", receipt: receipt(receiptCommand) },
          listing: {
            listing_id: LISTING_A,
            version: 1,
            effective_state: "resolving",
            effective_reason: null,
            expires_at: "2026-11-30T00:00:00Z",
          },
        })
      : acceptedReceipt(receipt(receiptCommand)),
  );
  try {
    expect((await registerDirectListing(REGISTER, SIGNAL())).ok).toBe(true);
    expect((await fetchDirectCommand(COMMAND_ID, SIGNAL())).ok).toBe(true);
    receiptCommand = OTHER_COMMAND;
    expect(await registerDirectListing(REGISTER, SIGNAL())).toEqual({
      ok: false,
      error: { status: 202, code: "invalid_response" },
    });
    expect(await fetchDirectCommand(COMMAND_ID, SIGNAL())).toEqual({
      ok: false,
      error: { status: 200, code: "invalid_response" },
    });
  } finally {
    transport.restore();
  }
});
