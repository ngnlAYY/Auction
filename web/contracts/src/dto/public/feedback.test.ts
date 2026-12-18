// 反馈契约 schema 对后端样本的解码与严格闭集回归。

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { decode } from "../../wire";
import { apiResponseSchema } from "../response";
import {
  PublicFeedbackPolicyResponseSchema,
  PublicFeedbackReceiptResponseSchema,
  type PublicSubmitFeedbackRequest,
} from "./feedback";

const FIXTURES = new URL(
  "../../../../../crates/auction-contracts/tests/fixtures/public/",
  import.meta.url,
);

function fixture(name: string): unknown {
  return JSON.parse(readFileSync(new URL(`${name}.json`, FIXTURES), "utf8"));
}

test("feedback_policy_decodes_fixtures：受理说明样本解码，未知键与错误类型失败关闭", () => {
  const schema = apiResponseSchema(PublicFeedbackPolicyResponseSchema);
  const open = decode(schema, fixture("feedback-policy-anonymous"));
  expect(open.ok && open.value.data).toEqual({
    anonymous_enabled: true,
    max_body_chars: 2000,
    max_guest_name_bytes: 64,
  });
  const closed = decode(schema, fixture("feedback-policy"));
  expect(closed.ok && closed.value.data.anonymous_enabled).toBe(false);
  const data = { anonymous_enabled: true, max_body_chars: 2000, max_guest_name_bytes: 64 };
  expect(decode(PublicFeedbackPolicyResponseSchema, { ...data, extra: 1 }).ok).toBe(false);
  expect(decode(PublicFeedbackPolicyResponseSchema, { ...data, max_body_chars: -1 }).ok).toBe(
    false,
  );
  expect(decode(PublicFeedbackPolicyResponseSchema, { ...data, anonymous_enabled: "yes" }).ok).toBe(
    false,
  );
});

test("feedback_receipt_decodes_fixture：回执样本解码，缺字段失败关闭", () => {
  const decoded = decode(
    apiResponseSchema(PublicFeedbackReceiptResponseSchema),
    fixture("feedback-receipt"),
  );
  expect(decoded.ok && decoded.value.data.feedback_id).toBe("0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f2001");
  expect(decode(PublicFeedbackReceiptResponseSchema, { feedback_id: "x" }).ok).toBe(false);
});

test("feedback_request_fixture_matches_dto_shape：请求样本与 TS 请求类型同形", () => {
  const request = fixture("feedback-request") as PublicSubmitFeedbackRequest;
  expect(Object.keys(request).sort()).toEqual(["body", "category", "command_id"]);
  expect(request.category).toBe("problem");
});
