// 逐项核对 Rust 看板聚合投影的分区解码与失败关闭约束。

import { expect, test } from "bun:test";
import { AdminDashboardResponseSchema } from "@auction/contracts/dto/admin/audit";
import { apiResponseSchema } from "@auction/contracts/dto/response";
import { decode } from "@auction/contracts/wire";
import { err } from "@auction/web-shared/result";
import { jsonObjectAt } from "../api-request-fixture";
import { adminFixtureBody } from "../t11-contract-fixture.test";
import { completePayload, dashboardSnapshot, unknownSection } from "./dashboard-fixture";
import { decodeDashboardResponse } from "./decode";
import type { AdminDashboardSnapshot } from "./types";

function withField(payload: unknown, pointer: string, key: string, value?: unknown): unknown {
  const copy = structuredClone(payload);
  const object = jsonObjectAt(copy, pointer);
  if (value === undefined) {
    expect(Object.hasOwn(object, key)).toBe(true);
    delete object[key];
  } else {
    object[key] = value;
  }
  return copy;
}

function payloadWithoutLiveHeartbeats() {
  const summary = {
    status: "degraded",
    readiness: false,
    audit_failure_count: 0,
    missing_services: ["public", "admin", "worker"],
  };
  return {
    ...completePayload(),
    health: summary,
    process: {
      status: "degraded",
      data: { processes: [], summary, observed_at: "0001-01-01T00:00:00Z" },
    },
  };
}

function reconciliationSection(worldCount: number) {
  const world = {
    world: "main",
    custody_missing_count: 0,
    custody_in_transit_count: 5,
    solvency_shortfall_credits: 0,
    solvency_in_transit_count: 31,
    solvency_in_transit_credits: 38_668_000,
  };
  return {
    status: "ok",
    observed_at: "2026-01-01T00:00:00Z",
    data: {
      observed_at: "2026-01-01T00:00:00Z",
      custody_report_age_seconds: 1,
      solvency_report_age_seconds: 1,
      worlds: Array.from({ length: worldCount }, () => ({ ...world })),
    },
  };
}

function realtimeSection(totalLag: number) {
  return {
    status: "ok",
    observed_at: "2026-01-01T00:00:00Z",
    data: {
      observed_at: "2026-01-01T00:00:00Z",
      total_lag: totalLag,
      lags: [],
      failure: { count: 0, oldest_at: null, latest_code: "" },
    },
  };
}

function rejected(payload: unknown, label?: string): void {
  expect(decodeDashboardResponse(payload), label).toEqual(err("invalid_response"));
}

type SectionKey = Exclude<keyof AdminDashboardSnapshot, "health" | "worker">;

/** 单个分区形状或语义不符：整份快照仍可解码，只有该分区降级为不可用，其余分区不变。 */
function degraded(payload: unknown, key: SectionKey, label?: string): void {
  const result = decodeDashboardResponse(payload);
  expect(result.ok, label).toBe(true);
  if (!result.ok) {
    return;
  }
  expect(result.value[key], label).toEqual({
    status: "unknown",
    observed_at: null,
    error_code: "section_invalid",
    data: null,
  });
  for (const other of Object.keys(result.value) as SectionKey[]) {
    if (other !== key) {
      expect(result.value[other].error_code, label).not.toBe("section_invalid");
    }
  }
}

function sectionOf(path: string): SectionKey {
  return path.split("/")[1] as SectionKey;
}

test("degraded_empty_process_section_preserves_the_rest_of_the_snapshot", () => {
  const snapshot = dashboardSnapshot(payloadWithoutLiveHeartbeats());
  expect(snapshot.process.status).toBe("degraded");
  expect(snapshot.process.observed_at).toBeNull();
  expect(snapshot.process.data?.processes).toEqual([]);
  expect(snapshot.process.data?.summary.missing_services).toEqual(["public", "admin", "worker"]);
  expect(snapshot.fulfillment.data?.pending).toBe(2);
});

test("other_observed_sections_still_require_an_observation_time", () => {
  const payload = payloadWithoutLiveHeartbeats();
  expect(decodeDashboardResponse(payload).ok).toBe(true);
  degraded(withField(payload, "/process", "status", "ok"), "process");
  const observedAt = "2026-01-01T00:00:00.000000Z";
  const withHeartbeat = {
    ...payload,
    process: {
      ...payload.process,
      data: {
        ...payload.process.data,
        processes: [
          {
            service_name: "admin",
            process_role: "admin",
            instance_id: "admin-1",
            version: "0.1.0",
            started_at: observedAt,
            status: "ready",
            readiness: true,
            audit_failure_count: 0,
            tracing: {
              status: "disabled",
              dropped_span_count: 0,
              export_failure_count: 0,
              last_success_at: null,
              last_failure_at: null,
              last_error_code: "",
            },
            observed_at: observedAt,
            expires_at: "2026-01-01T00:01:00.000000Z",
          },
        ],
        observed_at: observedAt,
      },
    },
  };
  degraded(withHeartbeat, "process");
  expect(
    decodeDashboardResponse(withField(withHeartbeat, "/process", "observed_at", observedAt)).ok,
  ).toBe(true);
  const complete = completePayload();
  expect(decodeDashboardResponse(complete).ok).toBe(true);
  degraded(withField(complete, "/fulfillment", "observed_at"), "fulfillment");
});

test("complete_dashboard_payload_with_waiting_and_webhook_fields_decodes", () => {
  const { fulfillment, alerting, external_accounts: external } = dashboardSnapshot();
  expect(fulfillment.data).toMatchObject({
    waiting_payment: 4,
    waiting_prerequisite: 3,
    oldest_prerequisite_wait_age_seconds: 60,
    awaiting_collection: 5,
    awaiting_collection_unreadable: 2,
    oldest_awaiting_collection_age_seconds: 691_200,
    collection_overdue_count: 3,
  });
  expect(fulfillment.data?.collection_overdue_items).toHaveLength(1);
  expect(fulfillment.data?.collection_overdue_items[0]).toMatchObject({
    lot_number: 12,
    last_read_failed: true,
  });
  expect(alerting.data).toMatchObject({
    webhook_pending_count: 2,
    webhook_manual_reconcile_count: 1,
  });
  expect(external.data?.mail.busy).toBe(true);
  expect(external.data?.mail.busy_age_seconds).toBe(12);
  expect(external.data?.mail.pollers.items[0]?.paused).toBe(true);
  expect(external.data?.maintenance.state).toBe("running");
  expect(external.data?.forum.write_unknown_count).toBe(1);
  expect(external.data?.credentials.items[0]?.available).toBe(1);
});

test("unknown_external_accounts_section_decodes_without_data", () => {
  const snapshot = dashboardSnapshot({
    ...completePayload(),
    worker: { condition: "unavailable", state: "", ready: false, version: "", mail_pollers: 0 },
    external_accounts: unknownSection(),
    fulfillment: unknownSection(),
    alerting: unknownSection(),
  });
  expect(snapshot.external_accounts).toMatchObject({
    data: null,
    status: "unknown",
    error_code: "source_unavailable",
  });
});

test("missing_nullable_or_counter_fields_fail_closed", () => {
  const complete = completePayload();
  expect(decodeDashboardResponse(complete).ok).toBe(true);
  for (const [path, key] of [
    ["/external_accounts/data/mail", "last_success_at"],
    ["/external_accounts/data/mail", "busy_age_seconds"],
    ["/external_accounts/data/mail/pollers/items/0", "paused_since"],
    ["/external_accounts/data/forum", "last_request_at"],
    ["/external_accounts/data/maintenance", "running_age_seconds"],
    ["/alerting/data", "last_failure_at"],
    ["/alerting/data", "webhook_pending_count"],
    ["/alerting/data", "last_error_code"],
  ] as const) {
    degraded(withField(complete, path, key), sectionOf(path), `${path}/${key}`);
  }
});

test("awaiting_collection_counts_must_be_consistent", () => {
  const path = "/fulfillment/data";
  const complete = completePayload();
  expect(decodeDashboardResponse(complete).ok).toBe(true);
  for (const [key, value] of [
    ["awaiting_collection_unreadable", 6],
    ["awaiting_collection_unreadable", -1],
    ["awaiting_collection", -1],
    ["oldest_awaiting_collection_age_seconds", -1],
    ["collection_overdue_count", 6],
    ["collection_overdue_count", -1],
    ["collection_overdue_count", 0],
  ] as const) {
    degraded(withField(complete, path, key, value), "fulfillment", `${key}=${value}`);
  }
  const empty = completePayload();
  Object.assign(empty.fulfillment.data, {
    awaiting_collection: 0,
    awaiting_collection_unreadable: 0,
    collection_overdue_count: 0,
    collection_overdue_items: [],
  });
  degraded(empty, "fulfillment");
  const quiet = withField(empty, path, "oldest_awaiting_collection_age_seconds", 0);
  expect(decodeDashboardResponse(quiet).ok).toBe(true);
  degraded(withField(quiet, path, "collection_overdue_count", 1), "fulfillment");
});

test("collection_overdue_items_fail_closed", () => {
  const path = "/fulfillment/data/collection_overdue_items/0";
  const complete = completePayload();
  expect(decodeDashboardResponse(complete).ok).toBe(true);
  for (const [key, value] of [
    ["obligation_kind", "winner_equipment_cod"],
    ["obligation_kind", "seller"],
    ["world", "moon"],
    ["auction_sequence", 0],
    ["lot_number", 0],
    ["age_seconds", -1],
    ["recipient", ""],
    ["equipment_name", " "],
    ["sent_at", ""],
    ["obligation_id", ""],
    ["unexpected", 1],
  ] as const) {
    degraded(withField(complete, path, key, value), "fulfillment", key);
  }
  for (const kind of [
    "buyer_refund",
    "unsold_return",
    "withdrawn_return",
    "winner_equipment_handoff",
  ]) {
    expect(
      decodeDashboardResponse(withField(complete, path, "obligation_kind", kind)).ok,
      kind,
    ).toBe(true);
  }
});

test("unknown_fields_fail_closed", () => {
  const complete = completePayload();
  expect(decodeDashboardResponse(complete).ok).toBe(true);
  for (const path of ["", "/health", "/worker", "/alerting"]) {
    rejected(withField(complete, path, "unexpected", 1), path);
  }
  for (const path of [
    "/alerting/data",
    "/fulfillment/data",
    "/external_accounts/data/forum",
    "/external_accounts/data/credentials/items/0",
  ]) {
    degraded(withField(complete, path, "unexpected", 1), sectionOf(path), path);
  }
});

test("disabled_alerting_must_be_ok_without_observed_at", () => {
  const disabled = withField(completePayload(), "/alerting/data", "enabled", false);
  degraded(disabled, "alerting");
  const quiet = withField(disabled, "/alerting", "observed_at");
  expect(decodeDashboardResponse(quiet).ok).toBe(true);
  degraded(withField(quiet, "/alerting", "status", "degraded"), "alerting");
});

test("enabled_alerting_observed_at_must_match_last_scan", () => {
  degraded(
    withField(completePayload(), "/alerting", "observed_at", "2026-01-01T00:00:01Z"),
    "alerting",
  );
  const missing = withField(completePayload(), "/alerting", "observed_at");
  degraded(missing, "alerting");
  expect(
    decodeDashboardResponse(withField(missing, "/alerting/data", "last_observed_at", null)).ok,
  ).toBe(true);
});

test("busy_age_must_follow_mail_gate_state", () => {
  const path = "/external_accounts/data/mail";
  const idleWithAge = withField(completePayload(), path, "busy", false);
  degraded(idleWithAge, "external_accounts");
  expect(decodeDashboardResponse(withField(idleWithAge, path, "busy_age_seconds", null)).ok).toBe(
    true,
  );
  degraded(withField(completePayload(), path, "busy_age_seconds", null), "external_accounts");
  degraded(withField(completePayload(), path, "busy_age_seconds", -1), "external_accounts");
});

test("dashboard_mail_pollers_reject_diagnostics", () => {
  const poller = {
    mailbox_key: "main",
    last_poll_at: "2026-01-01T00:00:00Z",
    next_poll_at: "2026-01-01T00:01:00Z",
    consecutive_failures: 0,
    paused: false,
    state_version: 1,
    updated_at: "2026-01-01T00:00:00Z",
  };
  const plain = {
    ...completePayload(),
    mail: {
      status: "ok",
      observed_at: "2026-01-01T00:00:00Z",
      data: { observed_at: "2026-01-01T00:00:00Z", pollers: [poller] },
    },
  };
  expect(decodeDashboardResponse(plain).ok).toBe(true);
  degraded(
    withField(plain, "/mail/data/pollers/0", "diagnostics", {
      observed_at: "2026-01-01T00:00:00Z",
      cursor_status: "empty",
      completed_external_mail_id: null,
      worker_condition: "available",
      worker_observed_at: null,
      progress: null,
    }),
    "mail",
  );
});

const FULFILLMENT_KEYS = [
  "awaiting_collection",
  "awaiting_collection_unreadable",
  "oldest_awaiting_collection_age_seconds",
  "collection_overdue_count",
  "collection_overdue_items",
];
const RECONCILIATION_KEYS = [
  "custody_in_transit_count",
  "solvency_in_transit_count",
  "solvency_in_transit_credits",
];

test("baseline_shaped_sections_are_rejected", () => {
  const complete = completePayload();
  expect(decodeDashboardResponse(complete).ok).toBe(true);
  let baseline: unknown = complete;
  for (const key of FULFILLMENT_KEYS) {
    degraded(withField(complete, "/fulfillment/data", key), "fulfillment", key);
    baseline = withField(baseline, "/fulfillment/data", key);
  }
  degraded(baseline, "fulfillment");
  const extended = { ...complete, reconciliation: reconciliationSection(1) };
  expect(decodeDashboardResponse(extended).ok).toBe(true);
  for (const key of RECONCILIATION_KEYS) {
    degraded(withField(extended, "/reconciliation/data/worlds/0", key), "reconciliation", key);
  }
});

test("reconciliation_in_transit_must_be_non_negative", () => {
  const payload = { ...completePayload(), reconciliation: reconciliationSection(1) };
  const snapshot = dashboardSnapshot(payload);
  expect(snapshot.reconciliation.data?.worlds[0]).toMatchObject({
    custody_in_transit_count: 5,
    solvency_in_transit_credits: 38_668_000,
  });
  for (const key of RECONCILIATION_KEYS) {
    degraded(withField(payload, "/reconciliation/data/worlds/0", key, -1), "reconciliation", key);
  }
});

test("semantic_closed_sets_and_bounds_fail_closed", () => {
  for (const [path, key, valid, invalid, section] of [
    ["/external_accounts/data/maintenance", "state", "idle", "paused", "external_accounts"],
    [
      "/external_accounts/data/mail/pollers",
      "status",
      "unavailable",
      "partial",
      "external_accounts",
    ],
    ["/external_accounts/data/credentials", "status", "unavailable", "stale", "external_accounts"],
    ["/external_accounts/data/forum", "write_unknown_count", 0, -1, "external_accounts"],
    ["", "reconciliation", reconciliationSection(2), reconciliationSection(3), "reconciliation"],
    ["", "realtime", realtimeSection(0), realtimeSection(-1), "realtime"],
  ] as const) {
    expect(decodeDashboardResponse(withField(completePayload(), path, key, valid)).ok, key).toBe(
      true,
    );
    degraded(withField(completePayload(), path, key, invalid), section, key);
  }
});

test("dashboard_decodes_backend_fixture_with_no_live_heartbeats", () => {
  const baseline = adminFixtureBody("dashboard");
  const wire = decode(apiResponseSchema(AdminDashboardResponseSchema), baseline);
  expect(wire.ok).toBe(true);
  if (!wire.ok) {
    throw new Error("缺省响应外壳无法解码");
  }
  const fulfillment = jsonObjectAt(wire.value.data.fulfillment.data, "");
  expect(fulfillment.pending).toBe(5);
  expect(Object.hasOwn(fulfillment, "awaiting_collection")).toBe(false);
  const baselineSnapshot = decodeDashboardResponse(wire.value.data);
  expect(baselineSnapshot.ok).toBe(true);
  expect(baselineSnapshot.ok && baselineSnapshot.value.fulfillment.error_code).toBe(
    "section_invalid",
  );

  const extended = decode(
    apiResponseSchema(AdminDashboardResponseSchema),
    adminFixtureBody("dashboard-collection-wait"),
  );
  expect(extended.ok).toBe(true);
  if (!extended.ok) {
    throw new Error("等待领取响应外壳无法解码");
  }
  const snapshot = dashboardSnapshot(extended.value.data);
  expect(snapshot.process.observed_at).toBeNull();
  expect(snapshot.process.data?.processes).toEqual([]);
  expect(snapshot.fulfillment.data).toMatchObject({
    pending: 2,
    awaiting_collection: 3,
    collection_overdue_count: 1,
  });
  expect(snapshot.fulfillment.data?.collection_overdue_items).toHaveLength(1);
  expect(snapshot.fulfillment.data?.collection_overdue_items[0]).toMatchObject({
    lot_number: 12,
    age_seconds: 180,
    last_read_failed: true,
  });
  expect(snapshot.reconciliation.data?.worlds[0]?.solvency_in_transit_count).toBe(1);
});

test("unknown_section_may_carry_stale_data_and_observed_at", () => {
  const complete = completePayload();
  const stale = {
    ...complete,
    reconciliation: {
      ...reconciliationSection(1),
      status: "unknown",
      error_code: "reconciliation_report_stale",
    },
  };
  const snapshot = dashboardSnapshot(stale);
  expect(snapshot.reconciliation.status).toBe("unknown");
  expect(snapshot.reconciliation.error_code).toBe("reconciliation_report_stale");
  expect(snapshot.reconciliation.data?.worlds).toHaveLength(1);
  // 没有错误码的 unknown 仍然是非法外壳，只降级该分区。
  degraded(
    { ...stale, reconciliation: withField(stale.reconciliation, "", "error_code") },
    "reconciliation",
  );
});

test("degraded_section_may_carry_error_code_and_bad_section_does_not_fail_the_page", () => {
  const complete = completePayload();
  const mail = {
    status: "degraded",
    observed_at: "2026-01-01T00:00:00Z",
    error_code: "mailbox_scope_mismatch",
    data: { observed_at: "2026-01-01T00:00:00Z", pollers: [] },
  };
  const snapshot = dashboardSnapshot({ ...complete, mail });
  expect(snapshot.mail).toMatchObject({ status: "degraded", error_code: "mailbox_scope_mismatch" });
  degraded({ ...complete, mail: { ...mail, error_code: "" } }, "mail");
});
