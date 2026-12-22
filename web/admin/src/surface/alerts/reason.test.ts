// 告警备注校验与页面控件的播报、纠错及焦点迁移。

import { expect, test } from "bun:test";
import { spyOnAfterTest } from "../../test-scope-fixture";
import { fireEvent, settle } from "../solid-dom-fixture";
import { installManualSleep } from "../view-fixture";
import { expectReasonFeedback, withAlertsPage } from "./alerts-page-fixture.test";
import { validAlertReasonLength } from "./reason";

test("alert_reason_limit_counts_utf8_bytes_of_the_trimmed_payload", () => {
  const exactly = `${"告".repeat(682)}ab`;
  expect(new TextEncoder().encode(exactly).byteLength).toBe(2_048);
  expect(validAlertReasonLength(exactly)).toBe(true);
  expect(validAlertReasonLength(`${exactly}c`)).toBe(false);
  expect(validAlertReasonLength(`  ${exactly}  `)).toBe(true);
  expect(validAlertReasonLength("😀".repeat(512))).toBe(true);
  expect(validAlertReasonLength("😀".repeat(513))).toBe(false);
  expect(validAlertReasonLength("")).toBe(true);
});

test("reason_error_is_cleared_only_when_the_draft_is_corrected", async () => {
  const clock = await installManualSleep();
  await withAlertsPage(async (page) => {
    const input = page.reason();
    for (const announced of [false, true]) {
      fireEvent(input, "onInput", "😀".repeat(513));
      fireEvent(input, "onBlur");
      await settle(64);
      if (announced) {
        await clock.advance(500);
      }
      expectReasonFeedback(page.tree, true, announced);
      fireEvent(input, "onInput", "😀".repeat(513));
      await settle(64);
      expect(input.getAttribute("aria-invalid")).toBe("true");
      expectReasonFeedback(page.tree, true, announced);
      fireEvent(input, "onInput", "😀".repeat(512));
      await settle(64);
      expect(input.getAttribute("aria-invalid")).toBe("false");
      expectReasonFeedback(page.tree, false, false);
      expect(clock.pending(500)).toBe(0);
    }
  });
});

test("blocked_submit_moves_focus_or_uses_the_announcement", async () => {
  for (const [alreadyFocused, fails, moved, callsExpected] of [
    [false, false, true, 1],
    [true, false, false, 0],
    [false, true, false, 1],
  ] as const) {
    const clock = await installManualSleep();
    await withAlertsPage(async (page) => {
      const input = page.reason();
      if (alreadyFocused) {
        input.focus();
      }
      const focus = spyOnAfterTest(input, "focus");
      if (fails) {
        focus.mockImplementation(() => {
          throw new Error("焦点迁移失败");
        });
      }
      fireEvent(input, "onInput", "告".repeat(683));
      fireEvent(page.rowActions(false)[0], "onClick");
      await settle(64);
      expect(page.writes).toEqual([]);
      expect(input.getAttribute("aria-invalid")).toBe("true");
      expect(input.getAttribute("aria-describedby")).toBe(
        "alert-console-reason-limit alert-console-reason-error",
      );
      expect(focus).toHaveBeenCalledTimes(callsExpected);
      expect(page.document.activeElement === input).toBe(alreadyFocused || moved);
      expectReasonFeedback(page.tree, true, false);
      if (!moved) {
        await clock.advance(500);
        expectReasonFeedback(page.tree, true, true);
      } else {
        expect(clock.pending(500)).toBe(0);
      }
      focus.mockRestore();
    });
    clock.restore();
  }
});
