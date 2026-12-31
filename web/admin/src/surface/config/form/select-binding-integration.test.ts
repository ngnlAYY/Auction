// 运行配置下拉框的挂载、预校验回填与暂停确认取消回归。

import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import { parseJson } from "@auction/web-shared/net/wire";
import { createCell } from "@auction/web-shared/reactive/cell";
import { errorResponse } from "@auction/web-shared/testing/envelope-fixture";
import type { JSX } from "@solidjs/web";
import { createRoot, flush } from "solid-js";
import {
  installBrowserRequest,
  installWriteFetch,
  type WriteReply,
} from "../../../api/api-request-fixture";
import { adminFixtureText } from "../../../api/contract-text-fixture";
import { loadRenderModule } from "../../../solid-render-fixture";
import { cleanupScope } from "../../../test-scope-fixture";
import { PendingCommandHostContext } from "../../pending";
import { createPendingHarness } from "../../pending/pending-command-fixture";
import {
  createComponent,
  createElement,
  findElement,
  insert,
  installTestDocument,
  required,
  type TestElement,
} from "../../solid-dom-fixture";
import { loadConfigFixture } from "../config-render-fixture";
import { beginConfigTestLock, endConfigTestLock } from "../config-test-scope-fixture";
import { ConfigDraftContext, useConfigDraft } from "../draft";
import {
  runtimeConfigFormDefault,
  runtimeConfigFormInput,
  runtimeConfigFormSetInput,
} from "../model";
import type { RuntimeConfigFieldReaders } from "./fields";

const [
  { RuntimeConfigFieldContext, SelectField },
  { AdminSessionHostContext },
  {
    document: { RuntimeConfigDocument },
    runtimeSwitches: { RuntimeSwitchCard },
  },
] = await Promise.all([
  loadRenderModule<typeof import("./fields")>(
    new URL("./fields.tsx", import.meta.url).pathname,
    "SelectField",
  ),
  loadRenderModule<typeof import("../../auth/shell")>(
    new URL("../../auth/shell.tsx", import.meta.url).pathname,
    "AdminSessionHostContext",
  ),
  loadConfigFixture(),
]);
const LISTENER_MODE = "listener.mode";
const PREVIEW_DAY = "operations.schedule.preview_day";
const scope = cleanupScope();

beforeEach(beginConfigTestLock);
afterEach(() => {
  try {
    scope.dispose();
  } finally {
    endConfigTestLock();
  }
});

function mount(view: () => JSX.Element): TestElement {
  const document = installTestDocument();
  scope.defer(document.restore);
  const root = createElement("div");
  document.add(root);
  createRoot((dispose) => {
    scope.defer(dispose);
    insert(root, view);
  });
  flush();
  return root;
}

function mountAdmin(view: () => JSX.Element, reply: WriteReply) {
  const pending = createPendingHarness();
  scope.defer(pending.dispose);
  scope.defer(installBrowserRequest());
  const fetch = installWriteFetch(reply);
  scope.defer(fetch.restore);
  const root = mount(() =>
    createComponent(AdminSessionHostContext, {
      value: pending.host.sessionHost,
      get children() {
        return createComponent(PendingCommandHostContext, {
          value: pending.host,
          get children() {
            return view();
          },
        });
      },
    }),
  );
  return { root, requests: fetch.writes };
}

function jsonObject(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("配置样本缺少 JSON 对象");
  }
  // 样本已通过 parseJson，剩下的容器均为可写 JSON 对象。
  return value as Record<string, unknown>;
}

function readProjection(name: string) {
  const parsed = parseJson(adminFixtureText(name));
  if (!parsed.ok) {
    throw new Error(`无法解析配置样本 ${name}`);
  }
  const envelope = jsonObject(parsed.value);
  return { ...envelope, data: jsonObject(envelope.data) };
}

function configProjection() {
  const projection = readProjection("runtime-config-default");
  const document = jsonObject(projection.data.document);
  Object.assign(jsonObject(document.listener), {
    mode: "unix",
    address: "",
    socket_path: "/run/hv-auction/admin.sock",
  });
  document.dashboard_mailboxes = [{ world_id: "isekai", mailbox_key: "fixture-box" }];
  jsonObject(projection.data.equipment_taxonomy).resolved_kinds = [];
  jsonObject(jsonObject(document.operations).schedule).managed = true;
  return projection;
}

async function settle(): Promise<void> {
  for (let round = 0; round < 12; round += 1) {
    await Promise.resolve();
    flush();
  }
}

function named(root: TestElement, tag: string, name: string): TestElement | null {
  return findElement(root, (node) => node.tag === tag && node.getAttribute("name") === name);
}

function select(root: TestElement, name: string): TestElement {
  return required(named(root, "select", name), name);
}

function selection(select: TestElement): [string, string | undefined] {
  const value = select.value;
  return [
    value,
    select.querySelectorAll("option").find((option) => option.value === value)?.textContent,
  ];
}

test("配置投影首次显示 Unix 和周三，预校验往返期间保持选中值", async () => {
  const projection = configProjection();
  const receipt = Promise.withResolvers<Response>();
  const page = mountAdmin(
    () =>
      createComponent(ConfigDraftContext, {
        value: useConfigDraft(),
        get children() {
          return createComponent(RuntimeConfigDocument, {});
        },
      }),
    (request) => {
      if (request.method === "GET" && request.path === "/api/v1/admin/config") {
        return Response.json({
          ...projection,
          data: { ...projection.data, worker_restart_state: "unknown" },
        });
      }
      if (request.method === "POST" && request.path === "/api/v1/admin/config:validate") {
        return receipt.promise;
      }
      throw new Error(`意外请求 ${request.method} ${request.path}`);
    },
  );
  await settle();

  const mode = select(page.root, LISTENER_MODE);
  const day = select(page.root, PREVIEW_DAY);
  expect(selection(mode)).toEqual(["unix", "Unix 套接字"]);
  expect(selection(day)).toEqual(["Wednesday", "星期三"]);
  expect(select(page.root, "mailboxes-0-world").value).toBe("isekai");
  required(named(page.root, "input", "listener.socket_path"), "Unix 套接字路径").input(
    "/run/hv-auction/new-admin.sock",
  );
  flush();

  required(page.root.querySelector("form"), "配置表单").submit();
  await settle();
  expect(mode.hasAttribute("disabled")).toBe(true);
  expect(day.hasAttribute("disabled")).toBe(true);
  expect(mode.value).toBe("unix");
  expect(day.value).toBe("Wednesday");
  const sent = required(
    page.requests.find((request) => request.method === "POST"),
    "预校验请求",
  );
  expect(parseJson(sent.body)).toMatchObject({
    ok: true,
    value: {
      document: {
        listener: { mode: "unix", socket_path: "/run/hv-auction/new-admin.sock" },
        operations: { schedule: { preview_day: "Wednesday" } },
      },
    },
  });

  receipt.resolve(Response.json(projection));
  await settle();
  expect(mode.hasAttribute("disabled")).toBe(false);
  expect(day.hasAttribute("disabled")).toBe(false);
  expect(select(page.root, LISTENER_MODE).value).toBe("unix");
  expect(select(page.root, PREVIEW_DAY).value).toBe("Wednesday");
  expect(page.root.textContent).toContain("候选已校验，可以写入。");
});

type Options = readonly (readonly [string, string])[];

function mountSelect(initial: string, initialOptions: Options) {
  const form = createCell(
    runtimeConfigFormSetInput(runtimeConfigFormDefault(), LISTENER_MODE, initial),
  );
  const options = createCell(initialOptions);
  // 单独挂载字段时补上整表上下文：读取器直接读草稿。
  const readers: RuntimeConfigFieldReaders = {
    readInput: (path) => runtimeConfigFormInput(form(), path),
    readSourceInput: () => null,
    readBoolean: () => false,
    hasIssue: () => false,
    form,
    disabled: () => false,
    onDirty() {},
  };
  const root = mount(() =>
    createComponent(RuntimeConfigFieldContext, {
      value: readers,
      get children() {
        return createComponent(SelectField, {
          path: LISTENER_MODE,
          label: "监听器模式",
          get options() {
            return options();
          },
        });
      },
    }),
  );
  return { form, options, select: select(root, LISTENER_MODE) };
}

const LISTENER_OPTIONS: Options = [
  ["tcp", "TCP"],
  ["unix", "Unix 套接字"],
];

test("草稿从 TCP 外部回填为 Unix 后显示 Unix", () => {
  const field = mountSelect("tcp", LISTENER_OPTIONS);
  expect(field.select.value).toBe("tcp");
  field.form.update((form) => runtimeConfigFormSetInput(form, LISTENER_MODE, "unix"));
  flush();
  expect(field.select.value).toBe("unix");
});

test("选项缺少当前值时显示首项，新增或换序后仍按草稿选中", async () => {
  const field = mountSelect("unix", [["tcp", "TCP"]]);
  expect(selection(field.select)).toEqual(["tcp", "TCP"]);
  expect(runtimeConfigFormInput(field.form.peek(), LISTENER_MODE)).toBe("unix");
  field.options.set(LISTENER_OPTIONS);
  await settle();
  expect(field.select.value).toBe("unix");
  field.options.set([["extra", "其他"], ...LISTENER_OPTIONS]);
  await settle();
  expect(field.select.value).toBe("unix");
  field.options.set([["tcp", "TCP"]]);
  await settle();
  expect(selection(field.select)).toEqual(["tcp", "TCP"]);
  expect(runtimeConfigFormInput(field.form.peek(), LISTENER_MODE)).toBe("unix");
});

test("选择 6 小时后打开确认并返回，重挂的暂停时长仍显示 6 小时", async () => {
  const snapshot = readProjection("runtime-switches");
  // 使用已过期的暂停投影，卡片应允许重新选择暂停时长。
  snapshot.data.database_time = "2026-11-20T00:00:00Z";
  // 浏览器时钟故意偏差：冻结期限须以数据库读取时刻为基准。
  const clock = spyOn(Date, "now").mockReturnValue(Date.parse("2020-01-01T00:00:00Z"));
  scope.defer(() => clock.mockRestore());
  const { root, requests } = mountAdmin(
    () => createComponent(RuntimeSwitchCard, {}),
    (request) => {
      if (request.method === "GET" && request.path === "/api/v1/admin/runtime-switches") {
        return Response.json(snapshot);
      }
      expect([request.method, request.path]).toEqual([
        "POST",
        "/api/v1/admin/runtime-switches/external-access-paused",
      ]);
      return errorResponse(503, "storage_unavailable", "暂不可用");
    },
  );
  await settle();
  const initial = select(root, "duration");
  expect(initial.value).toBe("2");
  initial.change("6");
  required(named(root, "input", "reason"), "暂停原因").input("测试暂停时长");
  required(root.querySelector("form"), "暂停表单").submit();
  await settle();
  expect(named(root, "select", "duration")).toBeNull();
  required(
    findElement(root, (node) => node.tag === "button" && node.textContent === "返回"),
    "取消暂停确认按钮",
  ).click();
  await settle();
  const restored = select(root, "duration");
  expect(restored).not.toBe(initial);
  expect(selection(restored)).toEqual(["6", "6 h"]);
  expect(requests.map((request) => request.method)).toEqual(["GET"]);
  required(root.querySelector("form"), "暂停表单").submit();
  await settle();
  required(
    findElement(root, (node) => node.tag === "button" && node.textContent === "确认"),
    "确认暂停",
  ).click();
  await settle();
  expect(requests.map((request) => request.method)).toEqual(["GET", "POST"]);
  expect(parseJson(required(requests[1], "暂停请求").body)).toMatchObject({
    ok: true,
    value: {
      command_id: expect.any(String),
      expected_revision: 1,
      paused: true,
      expires_at: "2026-11-20T06:00:00Z",
      reason: "测试暂停时长",
    },
  });
});
