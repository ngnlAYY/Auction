// 受限权利页：定位符只进请求正文、未知写只能原样重放、会话失效回到验权。

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { okResponse } from "@auction/web-shared/testing/envelope-fixture";
import { createComponent } from "solid-js";

import { fetchCurrentRight, rightWriteRejected } from "../../api/consignment-rights";

import { loadPages, mountPage, settle } from "./pages-fixture";
import { controlEvent, failure, fakeFetch, type RequestRecord, response } from "./read-fixture";

const FIXTURES = new URL(
  "../../../../../crates/auction-contracts/tests/fixtures/public/",
  import.meta.url,
);
const RIGHTS = "/api/v2/consignment/rights";
// 明显的假值：定位符与挑战码都不对应任何真实权利。
const LOCATOR = "R1-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const CODE = "FIXTV-RE000-00000-00000-00000";
const CLAIM_KEY = "hv.consignment.right.claim";

function fixture(name: string): { data: unknown } {
  return JSON.parse(readFileSync(new URL(`consignment-rights-${name}.json`, FIXTURES), "utf8"));
}

function accepted(data: unknown, status = 202): Response {
  return okResponse(data, { status, code: "accepted" });
}

function body(request: RequestRecord | undefined): Record<string, unknown> {
  return JSON.parse(String(request?.init?.body));
}

function posts(requests: readonly RequestRecord[], suffix: string): RequestRecord[] {
  return requests.filter(
    ({ url, init }) => init?.method === "POST" && url.pathname === `${RIGHTS}${suffix}`,
  );
}

async function openPage() {
  const { RightsPage } = await loadPages();
  return mountPage("/consignment/rights", () => createComponent(RightsPage, {}), null);
}

type Page = Awaited<ReturnType<typeof openPage>>;

/** 走完“定位符 → 挑战码 → 视图”，停在可办理的权利视图。 */
async function verified(page: Page) {
  controlEvent(page.input("password"), "onInput", LOCATOR);
  controlEvent(page.form("Send verification code"), "onSubmit");
  await settle();
  controlEvent(page.input("password"), "onInput", CODE);
  controlEvent(page.form("Verify"), "onSubmit");
  await settle();
}

function server(claim: (request: RequestRecord) => Response | Promise<Response>) {
  return fakeFetch((request) => {
    switch (request.url.pathname.slice(RIGHTS.length)) {
      case "/challenges":
        return accepted(fixture("challenge-accepted").data);
      case "/verify":
        return response(fixture("verified").data);
      case "/current":
        return response(fixture("view").data);
      case "/current/claim":
        return claim(request);
      default:
        return failure(404, "command_not_found");
    }
  });
}

test("定位符与挑战码只进请求正文；提交后输入清空，页面与存储都不留", async () => {
  const transport = server(() => failure(503, "outcome_unknown"));
  const page = await openPage();
  await verified(page);
  const [challenge] = posts(transport.requests, "/challenges");
  const [verify] = posts(transport.requests, "/verify");
  expect(body(challenge).right_locator).toBe(LOCATOR);
  expect(body(verify).code).toBe(CODE);
  for (const { url, init } of transport.requests) {
    expect(url.href).not.toContain(LOCATOR);
    expect(url.href).not.toContain(CODE);
    expect(new Headers(init?.headers).has("x-expected-user-id")).toBe(false);
  }
  expect(page.text()).not.toContain(LOCATOR);
  expect(page.text()).not.toContain(CODE);
  expect(page.storage.size).toBe(0);
  // 视图只来自服务端的权利视图：种类与动作，没有邮件正文。
  expect(page.text()).toContain("Payment claim");
  expect(page.button("Claim payment")).not.toBeNull();
});

test.each([
  ["定位符发码", "password", "Send verification code", "/challenges"],
  ["角色名找回", "text", "Look up my rights", "/locators"],
] as const)(
  "%s受理后一律显示额度提示：与目标是否真实、是否发信无关",
  async (_name, input, submit, suffix) => {
    const HINT = "at most one verification message every 10 minutes";
    const transport = fakeFetch((request) =>
      request.url.pathname === `${RIGHTS}${suffix}`
        ? accepted(fixture("challenge-accepted").data)
        : failure(404, "command_not_found"),
    );
    const page = await openPage();
    // 提交前不显示：提示只属于“已受理、等待输入验证码”的界面。
    expect(page.text()).not.toContain(HINT);
    controlEvent(page.input(input), "onInput", input === "password" ? LOCATOR : "FakePlayer");
    controlEvent(page.form(submit), "onSubmit");
    await settle();
    expect(posts(transport.requests, suffix)).toHaveLength(1);
    expect(page.form("Verify")).not.toBeNull();
    expect(page.text()).toContain(HINT);
  },
);

test.each([
  ["503 outcome_unknown", () => failure(503, "outcome_unknown")],
  ["504 超时", () => failure(504, "timeout")],
  [
    "断线",
    () => {
      throw new TypeError("network down");
    },
  ],
] as const)("续办遇%s：结果未知，只能原样重放同一命令，不生成新命令", async (_name, unknown) => {
  let calls = 0;
  const transport = server((request) => {
    calls += 1;
    return calls === 1
      ? unknown()
      : accepted({
          command_id: body(request).command_id,
          right_id: (fixture("claim-receipt").data as { right_id: string }).right_id,
          disposition: "claim_accepted",
        });
  });
  const page = await openPage();
  await verified(page);
  controlEvent(page.button("Claim payment"), "onClick");
  await settle();
  const first = body(posts(transport.requests, "/current/claim")[0]);
  // 记录只含命令、权利、版本与动作，不含任何秘密。
  expect(Object.keys(JSON.parse(page.storage.get(CLAIM_KEY) ?? "{}")).sort()).toEqual([
    "action",
    "command_id",
    "expected_version",
    "right_id",
  ]);
  // 未知结果期间不能再发起新的续办。
  expect(page.button("Claim payment")?.attributes.disabled).toBe(true);
  controlEvent(page.button("Retry original request"), "onClick");
  await settle();
  const claims = posts(transport.requests, "/current/claim");
  expect(claims).toHaveLength(2);
  expect(body(claims[1])).toEqual(first);
  expect(page.text()).toContain("Your request was accepted.");
  expect(page.storage.get(CLAIM_KEY)).toBe("null");
});

test("会话失效（401）回到验权：视图消失、输入验证码的表单不再保留，且无令牌痕迹", async () => {
  server(() => failure(401, "unauthenticated"));
  const page = await openPage();
  await verified(page);
  controlEvent(page.button("Claim payment"), "onClick");
  await settle();
  expect(page.text()).toContain("Your verification has ended");
  expect(page.button("Claim payment")).toBeNull();
  expect(page.form("Send verification code")).not.toBeNull();
  expect(page.form("Verify")).toBeNull();
  const stored = page.storage.get(CLAIM_KEY) ?? "";
  expect(stored).not.toMatch(/token|hv_right|cookie/iu);
  expect(page.text()).not.toMatch(/token|hv_right/iu);
});

test.each([
  ["challenge", "Send verification code", "/challenges"],
  ["verify", "Verify", "/verify"],
] as const)(
  "%s 遇 503 outcome_unknown：只重放同一 command_id 与同一正文",
  async (step, submit, suffix) => {
    let seen = 0;
    const transport = fakeFetch((request) => {
      const path = request.url.pathname.slice(RIGHTS.length);
      if (path === "/challenges" || path === "/verify") {
        if (path === suffix) seen += 1;
        if (path === suffix && seen === 1) return failure(503, "outcome_unknown");
        return path === "/verify"
          ? response(fixture("verified").data)
          : accepted(fixture("challenge-accepted").data);
      }
      return path === "/current"
        ? response(fixture("view").data)
        : failure(404, "command_not_found");
    });
    const page = await openPage();
    controlEvent(page.input("password"), "onInput", LOCATOR);
    controlEvent(page.form("Send verification code"), "onSubmit");
    await settle();
    if (step === "verify") {
      controlEvent(page.input("password"), "onInput", CODE);
      controlEvent(page.form(submit), "onSubmit");
      await settle();
    }
    const first = body(posts(transport.requests, suffix)[0]);
    controlEvent(page.button("Retry original request"), "onClick");
    await settle();
    const sent = posts(transport.requests, suffix);
    expect(sent).toHaveLength(2);
    expect(body(sent[1])).toEqual(first);
  },
);

test.each([
  [
    "成功外壳多出 request_id",
    () =>
      Response.json({ code: "ok", message: "ok", data: fixture("view").data, request_id: null }),
    200,
  ],
  [
    "错误外壳缺少 request_id",
    () => Response.json({ code: "rights_unavailable", message: "", data: null }, { status: 503 }),
    503,
  ],
] as const)(
  "当前权利读取与写入同样要求外壳顶层键精确：%s 判响应无效",
  async (_label, reply, status) => {
    fakeFetch(reply);
    expect(await fetchCurrentRight(new AbortController().signal)).toEqual({
      ok: false,
      error: { status, code: "invalid_response" },
    });
  },
);

test("rightWriteRejected 在重放期间禁止将守卫拒绝与未发送误判结案", () => {
  const guardErrors = [
    { status: 429, code: "rate_limited" },
    { status: 403, code: "origin_forbidden" },
    { status: 413, code: "body_too_large" },
    { status: 415, code: "unsupported_media_type" },
    { status: 400, code: "invalid_request" },
    { status: 0, code: "command_not_sent" },
  ] as const;
  for (const op of ["locate", "challenge", "verify", "claim"] as const) {
    for (const error of guardErrors) {
      expect(rightWriteRejected(op, error, false), `${op} 首次 ${error.code}`).toBe(true);
      expect(rightWriteRejected(op, error, true), `${op} 重放 ${error.code}`).toBe(false);
    }
  }
  expect(rightWriteRejected("claim", { status: 401, code: "unauthenticated" }, false)).toBe(true);
  expect(rightWriteRejected("claim", { status: 401, code: "unauthenticated" }, true)).toBe(false);
  expect(rightWriteRejected("claim", { status: 409, code: "stale_version" }, true)).toBe(true);
});

test("续办重放遇 429 rate_limited 时保留 CLAIM_KEY 与原 command_id", async () => {
  let calls = 0;
  const transport = server((request) => {
    calls += 1;
    if (calls === 1) return failure(503, "outcome_unknown");
    if (calls === 2) return failure(429, "rate_limited");
    return accepted({
      command_id: body(request).command_id,
      right_id: (fixture("claim-receipt").data as { right_id: string }).right_id,
      disposition: "claim_accepted",
    });
  });
  const page = await openPage();
  await verified(page);
  controlEvent(page.button("Claim payment"), "onClick");
  await settle();
  const first = body(posts(transport.requests, "/current/claim")[0]);
  const saved = page.storage.get(CLAIM_KEY);
  expect(saved).toBeTruthy();

  // 首次重试（重放）遇到 429 rate_limited：不能销毁 CLAIM_KEY。
  controlEvent(page.button("Retry original request"), "onClick");
  await settle();
  expect(page.storage.get(CLAIM_KEY)).toBe(saved);
  expect(page.button("Claim payment")?.attributes.disabled).toBe(true);

  // 再次重试仍用同一个 command_id。
  controlEvent(page.button("Retry original request"), "onClick");
  await settle();
  const claims = posts(transport.requests, "/current/claim");
  expect(claims).toHaveLength(3);
  expect(body(claims[2])).toEqual(first);
  expect(page.storage.get(CLAIM_KEY)).toBe("null");
});

test("损坏存储与切换另一权利均不得覆盖已占用的未决续办槽", async () => {
  const viewData = fixture("view").data as Record<string, unknown>;
  const otherRightId = "99999999-9999-4999-8999-999999999999";
  const pendingForRightA = JSON.stringify({
    command_id: "11111111-1111-4111-8111-111111111111",
    right_id: viewData.right_id,
    expected_version: 2,
    action: "claim_payment",
  });
  const { RightsPage } = await loadPages();

  // 1. 损坏存储：预置坏 JSON 挂载。
  const corruptStorage = new Map<string, string>([[CLAIM_KEY, "{broken-json"]]);
  const transport1 = server(() => {
    throw new Error("损坏存储不得发出续办请求");
  });
  const page1 = await mountPage(
    "/consignment/rights",
    () => createComponent(RightsPage, {}),
    null,
    corruptStorage,
  );
  await verified(page1);
  expect(page1.button("Claim payment")?.attributes.disabled).toBe(true);
  controlEvent(page1.button("Claim payment"), "onClick");
  await settle();
  expect(posts(transport1.requests, "/current/claim")).toHaveLength(0);
  expect(page1.storage.get(CLAIM_KEY)).toBe("{broken-json");
  page1.dispose();
  transport1.restore();

  // 2. 切换至另一权利（right_id 不同）：不得覆盖原权利的未决槽。
  const switchStorage = new Map<string, string>([[CLAIM_KEY, pendingForRightA]]);
  const transport2 = fakeFetch((request) => {
    switch (request.url.pathname.slice(RIGHTS.length)) {
      case "/challenges":
        return accepted(fixture("challenge-accepted").data);
      case "/verify":
        return response({ ...(fixture("verified").data as object), right_id: otherRightId });
      case "/current":
        return response({ ...viewData, right_id: otherRightId });
      default:
        throw new Error(`不应发起 ${request.url.pathname}`);
    }
  });
  const page2 = await mountPage(
    "/consignment/rights",
    () => createComponent(RightsPage, {}),
    null,
    switchStorage,
  );
  await verified(page2);
  expect(page2.button("Claim payment")?.attributes.disabled).toBe(true);
  controlEvent(page2.button("Claim payment"), "onClick");
  await settle();
  expect(posts(transport2.requests, "/current/claim")).toHaveLength(0);
  expect(page2.storage.get(CLAIM_KEY)).toBe(pendingForRightA);
});

test("回执与冻结记录对不上时给出可见错误并保留记录", async () => {
  const rightId = (fixture("claim-receipt").data as { right_id: string }).right_id;
  fakeFetch((request) => {
    const path = request.url.pathname.slice(RIGHTS.length);
    if (path === "/challenges") return accepted(fixture("challenge-accepted").data);
    if (path === "/verify") return response(fixture("verified").data);
    if (path === "/current") return response(fixture("view").data);
    if (path === "/current/claim") return failure(503, "outcome_unknown");
    return response({
      command_id: "00000000-0000-4000-8000-0000000000ff",
      right_id: rightId,
      disposition: "claim_accepted",
    });
  });
  const page = await openPage();
  await verified(page);
  controlEvent(page.button("Claim payment"), "onClick");
  await settle();
  const saved = page.storage.get(CLAIM_KEY);
  controlEvent(page.button("Retry"), "onClick");
  await settle();
  expect(page.text()).toContain("The service returned an invalid response.");
  expect(page.storage.get(CLAIM_KEY)).toBe(saved);
});

test("被拒后本地记录清除失败时保留记录并提示存储不可用", async () => {
  let storage: Map<string, string> | undefined;
  server(() => {
    if (storage !== undefined) {
      storage.set = () => {
        throw new Error("quota");
      };
    }
    return failure(409, "stale_version");
  });
  const page = await openPage();
  storage = page.storage;
  await verified(page);
  controlEvent(page.button("Claim payment"), "onClick");
  await settle();
  expect(page.text()).toContain("The service is temporarily unavailable.");
  expect(page.button("Claim payment")?.attributes.disabled).toBe(true);
});

test("核验成功但当前权利读取失败时可直接重读，不停在验码表单", async () => {
  let reads = 0;
  const transport = fakeFetch((request) => {
    const path = request.url.pathname.slice(RIGHTS.length);
    if (path === "/challenges") return accepted(fixture("challenge-accepted").data);
    if (path === "/verify") return response(fixture("verified").data);
    reads += 1;
    return reads === 1 ? failure(503, "rights_unavailable") : response(fixture("view").data);
  });
  const page = await openPage();
  await verified(page);
  expect(page.form("Verify")).toBeNull();
  controlEvent(page.button("Retry"), "onClick");
  await settle();
  expect(page.button("Claim payment")).not.toBeNull();
  expect(posts(transport.requests, "/verify")).toHaveLength(1);
});

test("续办受理后重读当前权利并保留受理提示", async () => {
  const transport = server((request) =>
    accepted({
      command_id: body(request).command_id,
      right_id: (fixture("claim-receipt").data as { right_id: string }).right_id,
      disposition: "claim_accepted",
    }),
  );
  const page = await openPage();
  await verified(page);
  controlEvent(page.button("Claim payment"), "onClick");
  await settle();
  const reads = transport.requests.filter(({ url }) => url.pathname === `${RIGHTS}/current`);
  expect(reads).toHaveLength(2);
  expect(page.text()).toContain("Your request was accepted.");
});
