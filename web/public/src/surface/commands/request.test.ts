// 命令重试结果分类：结果未知只允许原样重试，明确业务拒绝才可结案。

import { expect, test } from "bun:test";

import { COMMAND_NOT_SENT } from "../../api/commands";
import { outcomeUnknown, replayConflict } from "./request";

// 与 request.ts 的重放拒绝名单逐项对应；名单被改动时本表必须同步。
const REPLAY_REJECTIONS = [
  "bid_too_low",
  "already_leading",
  "active_proxy_exists",
  "auction_not_open",
  "proxy_authorization_not_active",
  "proxy_maximum_not_lower",
  "proxy_maximum_below_binding",
  "proxy_reentry_maximum_not_higher",
  "proxy_disabled",
  "proxy_outbid_limit",
  "proxy_slow_final",
  "invalid_policy",
];

test("outcome unknown follows the retry truth table for every status band", () => {
  // 列：错误、首次提交是否未知、重试时是否未知。
  const rows: [string, { code: string; status: number }, boolean, boolean][] = [
    ["not sent", COMMAND_NOT_SENT, false, true],
    ["command conflict", { code: "command_conflict", status: 409 }, false, true],
    ["network failure", { code: "network_error", status: 0 }, true, true],
    ["lock unavailable", { code: "session_lock_unavailable", status: 0 }, true, true],
    ["server error", { code: "internal_error", status: 500 }, true, true],
    ["bad gateway", { code: "bad_gateway", status: 502 }, true, true],
    ["invalid response", { code: "invalid_response", status: 400 }, true, true],
    ["unexpected 2xx", { code: "unexpected", status: 200 }, true, true],
    ["plain 400", { code: "bad_request", status: 400 }, false, true],
    ["unauthorized", { code: "unauthorized", status: 401 }, false, true],
    ["ineligible bidder", { code: "bidder_ineligible", status: 403 }, false, false],
    ["other 403", { code: "forbidden", status: 403 }, false, true],
    ["unlisted 409", { code: "version_conflict", status: 409 }, false, true],
    ["rejection code off 409", { code: "invalid_policy", status: 422 }, false, true],
    ...REPLAY_REJECTIONS.map(
      (code): [string, { code: string; status: number }, boolean, boolean] => [
        code,
        { code, status: 409 },
        false,
        false,
      ],
    ),
  ];
  for (const [label, error, first, retry] of rows) {
    expect(outcomeUnknown(error, false), `${label} 首次`).toBe(first);
    expect(outcomeUnknown(error, true), `${label} 重试`).toBe(retry);
  }
  expect(replayConflict({ code: "command_conflict", status: 409 })).toBe(true);
  expect(replayConflict({ code: "command_conflict", status: 400 })).toBe(false);
});
