// 反馈提交状态转移：未知保留原命令，确定拒绝与受理结束命令。

import { expect, test } from "bun:test";
import { err, ok } from "@auction/web-shared/result";

import {
  classifyFeedbackRejection,
  type PendingFeedback,
  settleFeedbackSubmission,
} from "./submission";

const PENDING: PendingFeedback = {
  userId: null,
  request: {
    command_id: "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f3001",
    category: "problem",
    body: "内容",
  },
};

test("unknown_outcome_keeps_the_original_command：结果未知保留同一命令对象", () => {
  const next = settleFeedbackSubmission(PENDING, err({ kind: "unknown" }));
  expect(next.kind).toBe("unknown");
  expect(next.kind === "unknown" && next.pending).toBe(PENDING);
});

test("definite_outcomes_end_the_command：受理与确定拒绝都不再保留命令", () => {
  const receipt = { feedback_id: "x", created_at: "2026-12-18T08:00:00Z" };
  expect(settleFeedbackSubmission(PENDING, ok(receipt))).toEqual({ kind: "accepted", receipt });
  const conflict = settleFeedbackSubmission(
    PENDING,
    err({ kind: "rejected", status: 409, code: "command_conflict", retryAfterSeconds: null }),
  );
  expect(conflict).toEqual({ kind: "editing", failure: { kind: "conflict" } });
});

test("rejection_classification_uses_status_and_code：按状态与 code 分类，限流带等待时间", () => {
  expect(classifyFeedbackRejection(401, "unauthenticated", null)).toEqual({
    kind: "unauthenticated",
  });
  expect(classifyFeedbackRejection(422, "invalid_feedback", null)).toEqual({ kind: "invalid" });
  expect(classifyFeedbackRejection(429, "feedback_rate_limited", 90)).toEqual({
    kind: "rate_limited",
    retryAfterSeconds: 90,
  });
  expect(classifyFeedbackRejection(400, "invalid_json", null)).toEqual({ kind: "rejected" });
});
