// 反馈表单在会话重读失败时保留内容与未决命令，确认换号后销毁。

import { expect, mock, test } from "bun:test";
import { t } from "@auction/web-shared/ui/i18n";
import { requestPageReload } from "@auction/web-shared/ui/reload-guard";
import {
  type CompetitionPage,
  dispatch,
  mountCompetition,
  renderedText,
  waitFor,
} from "../commands/competition-fixture";
import { ALICE, BOB, reject, success } from "../shell/session-fixture";

const BODY = "看板倒计时停住了";

function textarea(page: CompetitionPage) {
  return page.find((element) => element.tag === "textarea");
}

function button(page: CompetitionPage, key: string) {
  return page.find((element) => element.tag === "button" && renderedText(element) === t(key));
}

async function openFeedback() {
  const page = await mountCompetition("main", false, { href: "/status" });
  const sent: { body: unknown; expectedUser: string | null }[] = [];
  page.server.readPage = (url, init) => {
    if (url.pathname === "/api/v1/feedback/policy") {
      return success({ anonymous_enabled: true, max_body_chars: 2000, max_guest_name_bytes: 64 });
    }
    if (url.pathname === "/api/v1/feedback" && init?.method === "POST") {
      sent.push({
        body: init.body,
        expectedUser: new Headers(init.headers).get("x-auction-expected-user-id"),
      });
      return reject("storage_unavailable", 503);
    }
    return null;
  };
  page.go("/feedback");
  await waitFor(() => textarea(page) !== null);
  const input = page.need((element) => element.tag === "textarea");
  Object.assign(input, { value: BODY });
  dispatch(input, "Input");
  return { page, sent };
}

function submit(page: CompetitionPage): void {
  dispatch(
    page.need((element) => element.tag === "form" && element.attributes["aria-busy"] !== undefined),
    "Submit",
  );
}

test("会话读取失败保留正文与未决命令，恢复同一账号后原样重试", async () => {
  const { page, sent } = await openFeedback();
  submit(page);
  await waitFor(() => button(page, "feedback-retry-same") !== null);

  page.server.readSession = () => reject("storage_unavailable", 503);
  page.focus();
  await waitFor(() => renderedText(page.need(isMain)).includes(t("feedback-session-unconfirmed")));
  expect(textarea(page)?.attributes.value).toBe(BODY);
  expect(button(page, "feedback-retry-same")?.attributes.disabled).toBe(true);
  submit(page);
  expect(sent).toHaveLength(1);

  const reload = mock(() => {});
  const ask = mock((_message: string) => false);
  Object.assign(window, { confirm: ask });
  Object.assign(window.location, { reload });
  expect(requestPageReload()).toBe("declined");
  expect(ask).toHaveBeenCalledWith(t("feedback-reload-confirm"));
  expect(reload).not.toHaveBeenCalled();

  page.server.readSession = () => success(ALICE);
  page.focus();
  await waitFor(() => button(page, "feedback-retry-same")?.attributes.disabled === false);
  submit(page);
  await waitFor(() => sent.length === 2);
  expect(sent[1]).toEqual(sent[0]);
  expect(sent[0]?.expectedUser).toBe(ALICE.user_id);
});

test.each([
  ["换号", BOB],
  ["退出", null],
] as const)("确认%s后清空正文并丢弃未决命令", async (_kind, next) => {
  const { page } = await openFeedback();
  submit(page);
  await waitFor(() => button(page, "feedback-retry-same") !== null);
  page.server.identity = next;
  page.focus();
  await waitFor(
    () => button(page, "feedback-submit") !== null && button(page, "feedback-retry-same") === null,
  );
  expect(textarea(page)?.attributes.value).toBe("");
  const reload = mock(() => {});
  Object.assign(window.location, { reload });
  expect(requestPageReload()).toBe("requested");
});

function isMain(element: { getAttribute(key: string): string | null }): boolean {
  return element.getAttribute("id") === "public-content";
}
