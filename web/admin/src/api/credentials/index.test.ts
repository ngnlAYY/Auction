// 凭据检查与导入的写入预算回归：各自的超时来自 Rust 对应入口，并经由内核统一发送。

import { expect, jest, test } from "bun:test";
import { setImmediate } from "node:timers";
import { DEFAULT_REQUEST_TIMEOUT_MILLIS } from "@auction/web-shared/net/transport";
import { err } from "@auction/web-shared/result";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";

import {
  installBrowserRequest,
  installMemoryWriteFetch,
  registerTestHost,
  SESSION_PATH,
} from "../api-request-fixture";
import type { AdminSessionHost } from "../session";
import {
  type AdminCredential,
  checkAdminCredential,
  createAdminCredential,
  prepareAdminCredentialCreate,
} from "./index";

const CREDENTIAL_ID = "11111111-1111-4111-8111-111111111111";
const COMMAND_ID = "00000000-0000-4000-8000-000000000002";

function settle(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve));
}

function credential(kind: string, world: string): AdminCredential {
  return {
    id: CREDENTIAL_ID,
    kind,
    world,
    label: "Worker",
    player_name: null,
    status: "active",
    state_version: 7,
    created_at: "2026-11-18T00:00:00Z",
    rotated_at: null,
    updated_at: "2026-11-18T00:00:00Z",
  };
}

/** 在假定时器下确认请求恰好在预算毫秒触发超时，并返回对应失败。 */
async function expectWriteBudget(
  start: (host: AdminSessionHost, signal: AbortSignal) => Promise<unknown>,
  budget: number,
  expectedPath: string,
  expectedFailure: unknown = err("request_timeout"),
): Promise<void> {
  jest.useFakeTimers();
  const restoreRequest = installBrowserRequest();
  const registration = registerTestHost();
  const memory = installMemoryWriteFetch();
  const lifetime = new AbortController();
  cleanupAfterTest(() => {
    lifetime.abort();
    memory.restore();
    registration.release();
    restoreRequest();
    jest.useRealTimers();
  });
  const pending = start(registration.host, lifetime.signal);
  let done = false;
  void pending.then(
    () => {
      done = true;
    },
    () => {
      done = true;
    },
  );
  await memory.writeStarted;
  jest.advanceTimersByTime(budget - 1);
  await settle();
  expect(done).toBe(false);
  jest.advanceTimersByTime(1);
  await settle();
  if (!done) {
    throw new Error(`写请求未在 ${budget} 毫秒触发超时`);
  }
  expect(await pending).toEqual(expectedFailure);
  expect(memory.requests).toEqual([SESSION_PATH, expectedPath]);
}

test("shared 邮件检查使用 18 秒预算", async () => {
  await expectWriteBudget(
    (host, signal) => checkAdminCredential(host, credential("mail_cookie", "shared"), signal),
    18_000,
    `/api/v1/admin/credentials/${CREDENTIAL_ID}/check`,
  );
});

test.each([
  ["mail_cookie", "main"],
  ["forum_cookie", "shared"],
])("%s/%s 凭据检查沿用默认预算", async (kind, world) => {
  await expectWriteBudget(
    (host, signal) => checkAdminCredential(host, credential(kind, world), signal),
    DEFAULT_REQUEST_TIMEOUT_MILLIS,
    `/api/v1/admin/credentials/${CREDENTIAL_ID}/check`,
  );
});

test("凭据导入使用 20 秒预算", async () => {
  const prepared = prepareAdminCredentialCreate({
    command_id: COMMAND_ID,
    kind: "mail_cookie",
    world: "main",
    label: "Main",
    secret: "fake-test-cookie=placeholder",
  });
  if (!prepared.ok) {
    throw new Error("测试导入命令准备失败");
  }
  await expectWriteBudget(
    (host, signal) => createAdminCredential(host, prepared, signal),
    20_000,
    "/api/v1/admin/credentials",
    err({ kind: "outcome-unknown", code: "request_timeout", responseStatus: null }),
  );
});
