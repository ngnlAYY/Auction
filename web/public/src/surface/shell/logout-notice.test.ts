// 退出失败的说明显示在顶栏之外，并随会话身份变化清空。

import { expect, test } from "bun:test";
import { t } from "@auction/web-shared/ui/i18n";
import {
  type CompetitionPage,
  dispatch,
  hasClass,
  mountCompetition,
  renderedText,
  settle,
  waitFor,
} from "../commands/competition-fixture";
import { BOB, reject, success } from "./session-fixture";

function notice(page: CompetitionPage) {
  return page.find(
    (element) =>
      element.getAttribute("role") === "alert" && renderedText(element).includes(t("logout-error")),
  );
}

test.each([
  ["匿名", null],
  ["换号", BOB],
] as const)("退出失败提示不占顶栏，同账号复核后保留，确认%s后清空", async (_kind, next) => {
  const page = await mountCompetition("main", false, { href: "/status" });
  page.server.logout = () => reject("storage_unavailable", 503);
  const trigger = (element: { getAttribute(key: string): string | null }) =>
    element.getAttribute("id") === "public-account-session-trigger";
  await waitFor(() => page.find(trigger) !== null);
  dispatch(page.need(trigger), "Click");
  dispatch(
    page.need((element) => element.tag === "button" && renderedText(element) === t("logout")),
    "Click",
  );
  await waitFor(() => notice(page) !== null);
  const header = page.need(
    (element) => element.tag === "header" && hasClass(element, "console-ticker"),
  );
  expect(renderedText(header)).not.toContain(t("logout-error"));

  page.focus();
  await settle();
  expect(notice(page)).not.toBeNull();

  page.server.identity = next;
  page.server.readSession = () => success(next);
  page.focus();
  await waitFor(() => notice(page) === null);
});

test("退出与随后的会话复核都失败时，顶栏只留重试，恢复后账号入口可用", async () => {
  const page = await mountCompetition("main", false, { href: "/status" });
  const trigger = (element: { getAttribute(key: string): string | null }) =>
    element.getAttribute("id") === "public-account-session-trigger";
  await waitFor(() => page.find(trigger) !== null);
  page.server.logout = () => reject("storage_unavailable", 503);
  page.server.readSession = () => reject("storage_unavailable", 503);
  dispatch(page.need(trigger), "Click");
  dispatch(
    page.need((element) => element.tag === "button" && renderedText(element) === t("logout")),
    "Click",
  );
  const unavailable = () =>
    page.find(
      (element) =>
        element.getAttribute("role") === "alert" &&
        renderedText(element).includes(t("session-error")),
    );
  await waitFor(() => unavailable() !== null && notice(page) !== null);
  const header = page.need(
    (element) => element.tag === "header" && hasClass(element, "console-ticker"),
  );
  expect(renderedText(header)).not.toContain(t("session-error"));
  expect(renderedText(header)).not.toContain(t("logout-error"));

  page.server.readSession = () => success(page.server.identity);
  const retry = page.need(
    (element) =>
      element.tag === "button" &&
      hasClass(element, "console-ticker__action") &&
      renderedText(element) === t("data-retry"),
  );
  await waitFor(() => retry.attributes.disabled !== true);
  dispatch(retry, "Click");
  await waitFor(() => unavailable() === null && page.find(trigger) !== null);
  expect(notice(page)).not.toBeNull();
});
