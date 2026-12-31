// 反馈输入规整与本地校验：正反例各一组。

import { expect, test } from "bun:test";

import {
  codePointCount,
  feedbackBodyIssue,
  feedbackGuestNameIssue,
  normalizeFeedbackBody,
  normalizeGuestName,
} from "./input";

test("normalize_feedback_body_unifies_line_breaks_and_tabs：换行统一为 LF，制表符转空格并去首尾空白", () => {
  expect(normalizeFeedbackBody("  a\r\nb\rc\td  ")).toBe("a\nb\nc d");
});

test("feedback_body_issue_follows_server_rules：正文规则与服务端一致", () => {
  expect(feedbackBodyIssue("出价按钮点了没反应\n浏览器：Firefox", 2000)).toBeNull();
  expect(feedbackBodyIssue("", 2000)).toBe("empty");
  expect(feedbackBodyIssue("a\u0007b", 2000)).toBe("invalid_chars");
  expect(feedbackBodyIssue("a\u2028b", 2000)).toBe("invalid_chars");
  // 按码点计数：两个 U+1F600 是 2 个字符而不是 4 个码元。
  expect(codePointCount("\u{1F600}\u{1F600}")).toBe(2);
  expect(feedbackBodyIssue("\u{1F600}\u{1F600}", 2)).toBeNull();
  expect(feedbackBodyIssue("\u{1F600}\u{1F600}\u{1F600}", 2)).toBe("too_long");
});

test("feedback_guest_name_issue_checks_line_and_bytes：称呼单行且按 UTF-8 字节限长", () => {
  expect(normalizeGuestName("  玩家甲 ")).toBe("玩家甲");
  expect(feedbackGuestNameIssue("", 64)).toBeNull();
  expect(feedbackGuestNameIssue("玩家甲", 64)).toBeNull();
  expect(feedbackGuestNameIssue("a\nb", 64)).toBe("invalid_chars");
  expect(feedbackGuestNameIssue("a\u2028b", 64)).toBe("invalid_chars");
  expect(feedbackGuestNameIssue("a\u2029b", 64)).toBe("invalid_chars");
  expect(feedbackGuestNameIssue("玩家甲", 8)).toBe("too_long");
});
