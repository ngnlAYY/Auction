// 寄售 MoogleMail 互动通知总开关卡片：默认关闭展示、原因校验、二次确认与提交。

import { expect, test } from "bun:test";
import type { RuntimeSwitchListResponse } from "@auction/contracts/dto/admin/runtime-switches";
import { parseJson } from "@auction/web-shared/net/wire";
import { flush } from "solid-js";

import { findElement, required } from "../solid-dom-fixture";
import { configPage, maybeButton, settle } from "./config-page-fixture.test";
import { accepted, jsonObject } from "./config-projection-fixture.test";
import { loadConfigFixture } from "./config-render-fixture.test";

const fixture = await loadConfigFixture();
const READ_PATH = "/api/v1/admin/runtime-switches";
const WRITE_PATH = "/api/v1/admin/runtime-switches/consignment-mm-notifications";
const DB_TIME = "2026-12-06T00:00:00Z";

function switchesResponse(enabled: boolean, revision: number): Response {
  const data: RuntimeSwitchListResponse = {
    database_time: DB_TIME,
    database_intent: [
      {
        name: "external_access_paused",
        revision: 1,
        operation: "clear",
        value: null,
        expires_at: null,
        actor_id: "operator",
        entrypoint: "cli",
        reason: "ok",
      },
      {
        name: "consignment_mm_notifications_enabled",
        revision,
        operation: revision === 0 ? null : "set",
        value: revision === 0 ? null : enabled,
        expires_at: null,
        actor_id: revision === 0 ? null : "admin",
        entrypoint: revision === 0 ? null : "admin",
        reason: revision === 0 ? null : "toggle",
      },
    ],
    admin_last_success_age_seconds: 1,
    admin_applied: [],
  };
  return Response.json({ code: "ok", message: "", data });
}

test("寄售 MM 通知总开关默认为关闭，填写原因并确认后开启，再刷新展示已开启", async () => {
  let reads = 0;
  const sent: string[] = [];
  const page = configPage((request) => {
    if (request.method === "GET") {
      expect(request.path).toBe(READ_PATH);
      reads += 1;
      return switchesResponse(reads >= 2, reads >= 2 ? 1 : 0);
    }
    expect(request.method).toBe("POST");
    expect(request.path).toBe(WRITE_PATH);
    sent.push(request.body);
    const body = jsonObject(accepted(parseJson(request.body)));
    return Response.json({
      code: "ok",
      message: "",
      data: {
        accepted: {
          name: "consignment_mm_notifications_enabled",
          revision: 1,
          operation: "set",
          value: body.enabled,
          expires_at: null,
          actor_id: "admin",
          entrypoint: "admin",
          reason: body.reason,
        },
      },
    });
  });

  try {
    page.mount(() => fixture.createComponent(fixture.runtimeSwitches.RuntimeSwitchCard, {}));
    await settle();
    expect(page.root.textContent).toContain("admin-mm-notify-disabled");

    const reasonInput = required(
      page.document.getElementById("admin-mm-notify-reason"),
      "寄售 MM 通知原因输入框",
    );
    reasonInput.input("按维护要求开启寄售邮件通知");
    flush();

    const form = required(
      findElement(page.root, (element) => element.getAttribute("action") === WRITE_PATH),
      "寄售 MM 通知表单",
    );
    expect(maybeButton(page.root, "admin-mm-notify-enable")).not.toBeNull();
    expect(form.submit()).toBe(true);
    flush();
    expect(page.root.textContent).toContain("admin-mm-notify-confirm-enable");

    const confirmBtn = maybeButton(page.root, "admin-pause-confirm");
    expect(confirmBtn).not.toBeNull();
    confirmBtn?.click();
    await settle();

    expect(sent).toHaveLength(1);
    const posted = jsonObject(accepted(parseJson(sent[0] ?? "")));
    expect(posted.enabled).toBe(true);
    expect(posted.expected_revision).toBe(0);
    expect(posted.reason).toBe("按维护要求开启寄售邮件通知");
    expect(page.root.textContent).toContain("admin-mm-notify-enabled");
  } finally {
    page.dispose();
  }
});
