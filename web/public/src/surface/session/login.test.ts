// 登录页注册名单的加载、失败与成功状态。

import { expect, spyOn, test } from "bun:test";
import { t } from "@auction/web-shared/ui/i18n";
import { createRoot, flush } from "solid-js";

import {
  dispatch,
  mountCompetition,
  renderedText,
  waitFor,
} from "../commands/competition-fixture.test";
import { reject } from "../shell/session-fixture";
import { useRegistrationAccounts } from "./login";

function registrationInfo(players: readonly string[]): Response {
  return Response.json({ code: "ok", message: "ok", data: { bot_players: players } });
}

function mountRegistration(initialResponse: Response) {
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("缺少测试响应"));
  fetcher.mockResolvedValueOnce(initialResponse);
  const root = createRoot((dispose) => {
    const registration = useRegistrationAccounts();
    flush();
    return { ...registration, dispose };
  });
  return {
    ...root,
    fetcher,
    dispose() {
      root.dispose();
      fetcher.mockRestore();
    },
  };
}

async function settleRead(): Promise<void> {
  await Bun.sleep(0);
  flush();
}

test("注册名单失败后单独重试，等待期间显示加载并按接口顺序展示成功名单", async () => {
  const mounted = mountRegistration(
    Response.json({ code: "service_unavailable", message: "Unavailable" }, { status: 503 }),
  );
  try {
    expect(mounted.view()).toEqual({ kind: "loading" });
    await settleRead();
    expect(mounted.view()).toEqual({ kind: "error" });
    expect(mounted.fetcher).toHaveBeenCalledTimes(1);

    mounted.fetcher.mockResolvedValueOnce(registrationInfo(["First", "Second"]));
    mounted.retry();
    flush();
    expect(mounted.view()).toEqual({ kind: "loading" });
    await settleRead();
    expect(mounted.view()).toEqual({ kind: "ready", accounts: "First, Second" });
    expect(mounted.fetcher).toHaveBeenCalledTimes(2);
    for (const [url, request] of mounted.fetcher.mock.calls) {
      expect(url).toBe("/api/v1/registration-info");
      expect(request?.method).toBe("GET");
    }
  } finally {
    mounted.dispose();
  }
});

test("成功空名单与加载及失败状态区分", async () => {
  const mounted = mountRegistration(registrationInfo([]));
  try {
    expect(mounted.view()).toEqual({ kind: "loading" });
    await settleRead();
    expect(mounted.view()).toEqual({ kind: "ready", accounts: "" });
    expect(mounted.fetcher).toHaveBeenCalledTimes(1);
  } finally {
    mounted.dispose();
  }
});

test("登录提交中和 Key 校验失败后输入框清空值且保持正常占位文本，不出现假密码圆点", async () => {
  const page = await mountCompetition("main", false, { href: "/login" });
  const keyInput = () => page.need((element) => element.attributes.id === "public-login-key");
  const form = () =>
    page.need((element) => element.attributes.class === "public-account-login-form");
  const errorBox = () => page.find((element) => element.attributes.id === "public-login-error");

  try {
    await waitFor(
      () => page.find((element) => element.attributes.id === "public-login-key") !== null,
    );
    expect(keyInput().attributes.placeholder).toBe(t("login-key-placeholder"));
    expect(keyInput().attributes["data-masked"]).toBeUndefined();
    expect(keyInput().attributes["aria-invalid"]).toBe("false");

    // 1. 空 Key 本地校验失败。
    dispatch(form(), "Submit");
    await waitFor(() => errorBox() !== null);
    expect(keyInput().attributes.value).toBe("");
    expect(keyInput().attributes.placeholder).toBe(t("login-key-placeholder"));
    expect(keyInput().attributes["data-masked"]).toBeUndefined();
    expect(keyInput().attributes["aria-invalid"]).toBe("true");

    // 2. 输入错误 Key 并在挂起中与 401 失败后依次校验输入框状态。
    const pendingLogin = Promise.withResolvers<Response>();
    page.server.login = () => pendingLogin.promise;
    Object.assign(keyInput(), { value: "wrong-bidder-key" });
    dispatch(keyInput(), "Input");
    expect(errorBox()).toBeNull();
    expect(keyInput().attributes["aria-invalid"]).toBe("false");

    dispatch(form(), "Submit");
    await waitFor(() => keyInput().attributes.disabled === true);
    expect(keyInput().attributes.value).toBe("");
    expect(keyInput().attributes.placeholder).toBe(t("login-key-placeholder"));
    expect(keyInput().attributes["data-masked"]).toBeUndefined();
    expect(errorBox()).toBeNull();

    pendingLogin.resolve(reject("invalid_credentials", 401));
    await waitFor(() => keyInput().attributes.disabled !== true && errorBox() !== null);
    expect(keyInput().attributes.value).toBe("");
    expect(keyInput().attributes.placeholder).toBe(t("login-key-placeholder"));
    expect(keyInput().attributes["data-masked"]).toBeUndefined();
    expect(keyInput().attributes["aria-invalid"]).toBe("true");
    expect(renderedText(errorBox())).toContain(t("login-invalid-credentials"));

    // 3. 重新输入后清掉失败标志。
    Object.assign(keyInput(), { value: "retry" });
    dispatch(keyInput(), "Input");
    expect(keyInput().attributes.value).toBe("retry");
    expect(keyInput().attributes["aria-invalid"]).toBe("false");
    expect(errorBox()).toBeNull();
  } finally {
    page.dispose();
  }
});
