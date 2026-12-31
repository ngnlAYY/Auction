// Admin 登录表单与就绪状态徽标。
// secret 只交给外壳发起一次 Basic Auth 请求；表单只做校验、展示与失焦恢复。

import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { unreachable } from "@auction/web-shared/result";
import { rustTrim } from "@auction/web-shared/text";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import { createEffect, onSettled, Show } from "solid-js";
import type { AdminSessionHost } from "../../api/session";
import type { AdminReadinessState } from "../../api/status";
import { adminApiErrorMessage } from "../presentation";
import { useAdminSessionHost } from "./shell";

/** 只交给外壳使用一次的登录凭据。 */
export interface LoginSubmission {
  /** 表单挂载时取得的宿主；外壳只用它派发这次登录。 */
  readonly host: AdminSessionHost;
  readonly actor: string;
  readonly secret: string;
}

/** Admin 登录表单；请求、在途票与失败码都由外壳持有。 */
export function AdminLogin(props: {
  readonly submitting: boolean;
  readonly loginError: string | null;
  readonly onEdit: () => void;
  readonly onSubmit: (submission: LoginSubmission) => void;
}) {
  // 认证上下文覆盖未认证子树；表单不再通过属性借用外壳的句柄。
  const host = useAdminSessionHost();
  const actor = createCell("");
  const secret = createCell("");
  const validationError = createCell<string | null>(null);
  const errorCode = createValueMemo(() => validationError() ?? props.loginError);
  let actorInput: HTMLInputElement | null = null;
  let secretInput: HTMLInputElement | null = null;

  // 每次本地校验失败都要恢复焦点，即使错误码与上次相同。
  createEffect(
    () => [props.submitting, props.loginError, validationError()] as const,
    ([submitting, loginError, localError]) => {
      if (submitting || (localError === null && loginError === null)) {
        return;
      }
      // DOM 更新完成后聚焦；与提交校验共用 Rust `str::trim` 的空白判定。
      onSettled(() => {
        const input = rustTrim(actor.peek()) === "" ? actorInput : secretInput;
        input?.focus();
      });
    },
  );

  function submit(event: SubmitEvent): void {
    event.preventDefault();
    if (props.submitting) {
      return;
    }
    // 规范账号不含首尾空白，服务端按原文精确比较。
    const submittedActor = rustTrim(actor());
    if (submittedActor === "" || secret() === "") {
      validationError.set("invalid_request");
      return;
    }
    validationError.set(null);
    actor.set(submittedActor);
    const submittedSecret = secret();
    secret.set("");
    props.onSubmit({ host, actor: submittedActor, secret: submittedSecret });
  }

  return (
    <section class="admin-login-card" aria-labelledby="admin-login-title">
      <PageHeader title={t("page-login-title")} headingId="admin-login-title" />
      <form
        class="admin-auth-form"
        novalidate
        aria-busy={props.submitting ? "true" : "false"}
        onSubmit={submit}
      >
        <div class="ui-field">
          <label class="ui-field__label" for="admin-actor">
            {t("admin-login-actor")}
          </label>
          <input
            id="admin-actor"
            class="ui-input"
            name="username"
            type="text"
            autocomplete="username"
            autocapitalize="none"
            autocorrect="off"
            spellcheck="false"
            enterkeyhint="next"
            required
            disabled={props.submitting}
            aria-invalid={errorCode() !== null ? "true" : "false"}
            aria-describedby={errorCode() !== null ? "admin-login-error" : undefined}
            ref={(element) => {
              actorInput = element;
            }}
            value={actor()}
            onInput={(event) => {
              actor.set(event.currentTarget.value);
              validationError.set(null);
              props.onEdit();
            }}
          />
        </div>
        <div class="ui-field">
          <label class="ui-field__label" for="admin-secret">
            {t("admin-login-secret")}
          </label>
          <input
            id="admin-secret"
            class="ui-input"
            name="password"
            type="password"
            autocomplete="current-password"
            enterkeyhint="go"
            required
            disabled={props.submitting}
            aria-invalid={errorCode() !== null ? "true" : "false"}
            aria-describedby={errorCode() !== null ? "admin-login-error" : undefined}
            ref={(element) => {
              secretInput = element;
            }}
            value={secret()}
            onInput={(event) => {
              secret.set(event.currentTarget.value);
              validationError.set(null);
              props.onEdit();
            }}
          />
        </div>
        <button
          class="ui-button ui-button--primary ui-button--block"
          type="submit"
          disabled={props.submitting}
          aria-busy={props.submitting ? "true" : "false"}
        >
          <Show when={props.submitting} fallback={t("admin-login-submit")}>
            {t("admin-login-working")}
          </Show>
        </button>
      </form>
      <Show when={errorCode() !== null}>
        <p id="admin-login-error" class="ui-field-message ui-field-message--error" role="alert">
          {loginErrorMessage(errorCode() ?? "")}
        </p>
      </Show>
    </section>
  );
}

function loginErrorMessage(code: string): string {
  // 登录 POST 没有业务命令 ID，超时反馈不能承诺保留密码或幂等重试。
  if (code === "request_timeout") {
    return t("admin-error-reconciliation-required");
  }
  return adminApiErrorMessage(code);
}

/** 全局 readiness 状态徽标，显示在已登录外壳的顶栏；圆点与降级文字按状态着色。 */
export function AdminReadinessStatus(props: { state: AdminReadinessState }) {
  const presentation = () => readinessPresentation(props.state);
  return (
    <p
      class={["console-status", readinessStatusClass(presentation().kind)]}
      data-state={presentation().kind}
      aria-live="polite"
      role="status"
    >
      <span class="console-status__label">{presentation().label}</span>
    </p>
  );
}

/** 就绪状态到外壳状态点的映射：检查中是中性，就绪为绿，降级为黄（文字始终给出完整状态）。 */
function readinessStatusClass(kind: AdminReadinessState): string {
  switch (kind) {
    case "checking":
      return "console-status--idle";
    case "ready":
      return "console-status--ok";
    case "degraded":
      return "console-status--warn";
    default:
      return unreachable(kind);
  }
}

function readinessPresentation(state: AdminReadinessState): {
  readonly kind: AdminReadinessState;
  readonly label: string;
} {
  switch (state) {
    case "checking":
      return { kind: "checking", label: t("admin-readiness-checking") };
    case "ready":
      return { kind: "ready", label: t("admin-readiness-ready") };
    case "degraded":
      return { kind: "degraded", label: t("admin-readiness-degraded") };
    default:
      return unreachable(state);
  }
}
