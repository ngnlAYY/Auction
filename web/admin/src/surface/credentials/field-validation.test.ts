// 凭据各文本控件的提交规则和 UTF-8 字节上限。

import { expect, test } from "bun:test";
import { createRoot } from "solid-js";

import { spyOnAfterTest } from "../../test-scope-fixture";
import { createAdminTranslator } from "../admin-locale-fixture";
import type { FieldAnnouncer } from "../field-announcement";
import { credentialFieldIssue, useCredentialFields } from "./field-validation";

test("each_text_field_uses_its_own_submission_rules", () => {
  for (const [field, valid, invalid, issue] of [
    ["label", "账号一", " ", "required"],
    ["label", "账号一", " 账号一", "label_invalid"],
    ["player_name", "", " ", "player_name_invalid"],
    ["player_name", "Player Name", "Player Name\n", "player_name_invalid"],
    ["secret", "example=value", " \u{3000}", "required"],
    ["username", "Forum User", "Forum User ", "username_invalid"],
    ["password", " Password ", "", "required"],
    ["password", "Password", "bad\npassword", "password_invalid"],
  ] as const) {
    expect(credentialFieldIssue(field, valid)).toBeNull();
    expect(credentialFieldIssue(field, invalid)).toBe(issue);
  }
  expect(credentialFieldIssue("label", "名".repeat(86))).toBe("label_invalid");
  expect(credentialFieldIssue("username", "名".repeat(86))).toBe("username_invalid");
  expect(credentialFieldIssue("password", "密".repeat(1366))).toBe("password_invalid");
});

test("服务端错误在未改动离焦时保留", () => {
  createRoot((dispose) => {
    const fields = useCredentialFields(silentAnnouncer([]));
    fields.edited("secret", "example=value");
    fields.show({ secret: "secret_invalid" });
    fields.blurred("secret", "example=value");
    expect(fields.error("secret")).toBe("secret_invalid");
    fields.edited("secret", "example=other");
    expect(fields.error("secret")).toBeNull();
    dispose();
  });
});

test("纠正后再次出现的同一错误仍会播报", async () => {
  const i18n = await import("@auction/web-shared/ui/i18n");
  spyOnAfterTest(i18n, "t").mockImplementation(createAdminTranslator());
  createRoot((dispose) => {
    const spoken: string[] = [];
    const fields = useCredentialFields(silentAnnouncer(spoken));
    fields.edited("label", " ");
    fields.blurred("label", " ");
    fields.edited("label", "账号一");
    fields.edited("label", " ");
    fields.blurred("label", " ");
    expect(spoken).toEqual(["import-label", "import-label"]);
    dispose();
  });
});

/** 只记录离焦播报的字段 id，其余播报方法为空操作。 */
function silentAnnouncer(spoken: string[]): FieldAnnouncer {
  return {
    message: () => "",
    clear: () => {},
    clearField: () => {},
    announce: () => {},
    announceOnBlur: (fieldId) => {
      spoken.push(fieldId);
    },
    announceLocalizedOnBlur: () => {},
    invalidSubmit: () => {},
  };
}
