// 账号竞价警告偏好的闭集互换与权威响应键集合、重复根键及整数词法回归断言。

import { expect, spyOn, test } from "bun:test";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import { jsonHasExactKeys, parseJson } from "@auction/web-shared/net/wire";
import { err } from "@auction/web-shared/result";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import * as v from "valibot";

const { RESPONSE_KEYS, channelFlags, channelValue, fetchLotWatchPreference } = await import(
  "./watch-preference"
);
const { decodeIdentitySuccess } = await import("./session");
const { fetchSessionPreference } = await import("./session-preference");

const USER_ID = "44f6d78b-ad02-447e-897f-f89731f98566";
const UTF8_ENCODER = new TextEncoder();

function jsonTransportResponse(raw: string): TransportResponse {
  return {
    status: 200,
    statusText: "OK",
    headers: new Headers({ "Content-Type": "application/json" }),
    body: UTF8_ENCODER.encode(raw),
    text: () => raw,
    json: (policy) => {
      const parsed = parseJson(raw, policy);
      return parsed.ok ? parsed : err({ kind: "decode" });
    },
  };
}

test("channel_flags_and_value_round_trip_the_closed_set：渠道闭集往返一致", () => {
  for (const value of ["none", "mm", "pm", "both"] as const) {
    const flags = channelFlags(value);
    expect(flags).not.toBeNull();
    if (flags === null) {
      throw new Error(`闭集值 ${value} 必须可解析`);
    }
    const [mm, pm] = flags;
    expect(channelValue(mm, pm)).toBe(value);
  }
  expect(channelFlags("")).toBeNull();
  expect(channelFlags("MM")).toBeNull();
  expect(channelFlags("mm,pm")).toBeNull();
});

test("preference_response_requires_pm_available：偏好响应必须带 pm_available", () => {
  const full = {
    user_id: USER_ID,
    channel: "mm",
    version: 1,
    pm_available: false,
  };
  expect(jsonHasExactKeys(full, RESPONSE_KEYS)).toBe(true);
  const missing = { user_id: "u", channel: "mm", version: 1 };
  expect(jsonHasExactKeys(missing, RESPONSE_KEYS)).toBe(false);
});

test("decodeIdentitySuccess 合并保留 uniqueRootKeys 拒绝重复 code/message/data", () => {
  const schema = v.object({ version: v.number() });
  for (const duplicate of [
    '{"code":"bad","code":"ok","message":"","data":{"version":1}}',
    '{"code":"ok","message":"a","message":"b","data":{"version":1}}',
    '{"code":"ok","message":"","data":{"version":999},"data":{"version":1}}',
  ]) {
    expect(
      decodeIdentitySuccess(jsonTransportResponse(duplicate), schema, () => true),
    ).toMatchObject({ ok: false, error: "invalid_response" });
    expect(
      decodeIdentitySuccess(jsonTransportResponse(duplicate), schema, () => true, {
        integerPaths: [["data", "version"]],
      }),
    ).toMatchObject({ ok: false, error: "invalid_response" });
  }
  expect(
    decodeIdentitySuccess(
      jsonTransportResponse('{"code":"ok","message":"","data":{"version":1.0}}'),
      schema,
      () => true,
      { integerPaths: [["data", "version"]] },
    ),
  ).toMatchObject({ ok: false, error: "invalid_response" });
});

test("fetchLotWatchPreference 与 fetchSessionPreference 拒绝非整数词法与重复根键", async () => {
  const installed = installFakeWindow("/me");
  const fetchSpy = spyOn(globalThis, "fetch");
  try {
    for (const raw of [
      `{"code":"ok","message":"","data":{"user_id":"${USER_ID}","channel":"mm","version":1.0,"pm_available":true}}`,
      `{"code":"ok","message":"","data":{"user_id":"${USER_ID}","channel":"mm","version":1e0,"pm_available":true}}`,
      `{"code":"ok","code":"ok","message":"","data":{"user_id":"${USER_ID}","channel":"mm","version":1,"pm_available":true}}`,
    ]) {
      fetchSpy.mockImplementationOnce(
        Object.assign(async () => new Response(raw, { status: 200 }), { preconnect: () => {} }),
      );
      const result = await fetchLotWatchPreference(USER_ID, new AbortController().signal);
      expect(result).toMatchObject({ ok: false, error: { code: "invalid_response" } });
    }

    for (const raw of [
      `{"code":"ok","message":"","data":{"user_id":"${USER_ID}","duration_seconds":60,"version":1.0,"expires_at":"2099-01-01T00:00:00Z"}}`,
      `{"code":"ok","message":"","data":{"user_id":"${USER_ID}","duration_seconds":60.0,"version":1,"expires_at":"2099-01-01T00:00:00Z"}}`,
      `{"code":"ok","message":"","data":{"user_id":"${USER_ID}","duration_seconds":60,"version":1,"expires_at":"2099-01-01T00:00:00Z"},"data":null}`,
    ]) {
      fetchSpy.mockImplementationOnce(
        Object.assign(async () => new Response(raw, { status: 200 }), { preconnect: () => {} }),
      );
      const result = await fetchSessionPreference(USER_ID, new AbortController().signal);
      expect(result).toMatchObject({ ok: false, error: { code: "invalid_response" } });
    }
  } finally {
    fetchSpy.mockRestore();
    installed.restore();
  }
});
