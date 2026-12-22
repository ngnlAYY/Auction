// 凭据页面的安全录入表单。

import type { AdminCredentialMutationResponse } from "@auction/contracts/dto/admin/credentials";
import { type Cell, createCell } from "@auction/web-shared/reactive/cell";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { createAdminCredential, prepareAdminCredentialCreateOnce } from "../../api/credentials";
import { FieldLiveRegion, useFieldAnnouncer } from "../field-announcement";
import { type CommandDelivery, commandDeliveryReported, requirePendingCommands } from "../pending";
import { advanceCommandReload } from "../pending/sources";
import { adminWorldLabel } from "../presentation";
import {
  CREDENTIAL_FIELD_ALL,
  type CredentialField,
  CredentialFieldError,
  type CredentialFieldErrors,
  type CredentialFieldFeedback,
  credentialFieldErrorsFirstInvalid,
  credentialFieldErrorsFromServer,
  credentialFieldId,
  credentialFieldIssue,
  credentialFieldIssueMessage,
  useCredentialFields,
} from "./field-validation";
import { type CredentialFeedback, credentialFeedbackMessage, credentialKindLabel } from "./labels";
import { createCredentialSecretDraft } from "./secret-draft";

// 新凭据尚无服务端 ID，导入入口在本会话内共用一个串行实体。
const IMPORT_ENTITY = "credential:import";

/** 只选择当前导入来源；获取成功仍仅写入所选 kind/world 的一条凭据。 */
type CredentialSource = "cookie" | "forum_login";

/** 创建表单在写入成功后推进父页的读取世代。 */
export interface CredentialCreateFormProps {
  readonly reloadGeneration: Cell<number>;
}

/** 一个文本控件连同字段错误；阻断期间忽略输入与离焦。 */
function CredentialInput(props: {
  readonly field: CredentialField;
  readonly label: string;
  readonly name: string;
  readonly type: "text" | "password";
  readonly autocomplete: "off" | "username" | "current-password";
  /** 账号与密钥类原文输入：关闭首字母大写、自动更正与拼写检查。 */
  readonly literal?: boolean;
  readonly required?: boolean;
  readonly maxlength?: number;
  /** 常驻说明段的 id；错误出现时与错误段一起描述控件。 */
  readonly helpId?: string;
  /** 排在控件与错误之间的说明段。 */
  readonly help?: JSX.Element;
  readonly value: Cell<string>;
  readonly fields: CredentialFieldFeedback;
  readonly blocked: boolean;
}): JSX.Element {
  const errorId = (): string => `import-${props.field.replace("_", "-")}-error`;
  const describedBy = (): string | undefined => {
    if (props.fields.error(props.field) === null) {
      return props.helpId;
    }
    return props.helpId === undefined ? errorId() : `${props.helpId} ${errorId()}`;
  };
  return (
    <>
      <label class="ui-field" for={credentialFieldId(props.field)}>
        <span class="ui-field__label">{props.label}</span>
        <input
          class="ui-input"
          id={credentialFieldId(props.field)}
          name={props.name}
          type={props.type}
          autocomplete={props.autocomplete}
          autocapitalize={props.literal === true ? "none" : undefined}
          autocorrect={props.literal === true ? "off" : undefined}
          spellcheck={props.literal === true ? "false" : undefined}
          disabled={props.blocked}
          required={props.required === true}
          maxlength={props.maxlength}
          aria-invalid={props.fields.error(props.field) !== null ? "true" : "false"}
          aria-describedby={describedBy()}
          value={props.value()}
          onInput={(event) => {
            if (props.blocked) {
              return;
            }
            const value = event.currentTarget.value;
            props.fields.edited(props.field, value);
            props.value.set(value);
          }}
          onBlur={() => {
            if (!props.blocked) {
              props.fields.blurred(props.field, props.value.peek());
            }
          }}
        />
      </label>
      {props.help}
      <CredentialFieldError id={errorId()} issue={props.fields.error(props.field)} />
    </>
  );
}

/** 录入凭据。已提交的导入由会话持有，离页后仍可用同一命令原样重试。 */
export function CredentialCreateForm(props: CredentialCreateFormProps): JSX.Element {
  const pending = requirePendingCommands();
  const host = pending.host.sessionHost;
  const kind = createCell("mail_cookie");
  const world = createCell("main");
  const label = createCell("");
  const playerName = createCell("");
  const source = createCell<CredentialSource>("cookie");
  const { secret, username, password, clear, isAlive } = createCredentialSecretDraft();
  const busy = () => pending.isBusy(IMPORT_ENTITY);
  const blocked = () => pending.contains(IMPORT_ENTITY);
  const unknown = () => blocked() && !busy();
  const feedback = createCell<CredentialFeedback | null>(null);
  const announcer = useFieldAnnouncer();
  const fields = useCredentialFields(announcer);

  const onSuccess = (
    result: AdminCredentialMutationResponse,
    sourceAlive: boolean,
  ): CommandDelivery => {
    const delivered = sourceAlive && isAlive();
    if (delivered) {
      const saved: CredentialFeedback = {
        kind: "success",
        restartRequired: result.restart_required,
      };
      announcer.announce(credentialFeedbackMessage(saved));
      feedback.set(saved);
      kind.set("mail_cookie");
      world.set("main");
      label.set("");
      playerName.set("");
      clear();
      source.set("cookie");
      fields.reset(CREDENTIAL_FIELD_ALL);
      advanceCommandReload(props.reloadGeneration);
    }
    return commandDeliveryReported(delivered, () =>
      result.restart_required
        ? { kind: "text", text: t("admin-credentials-action-restart") }
        : null,
    );
  };

  const onFailure = (code: string, submittedSource: CredentialSource): void => {
    if (!isAlive()) {
      return;
    }
    // 未决命令仍占用实体时，禁用的字段通过常驻播报区反馈。
    const serverErrors = credentialFieldErrorsFromServer(code, submittedSource === "cookie");
    const invalid = credentialFieldErrorsFirstInvalid(serverErrors);
    if (invalid !== null) {
      fields.show(serverErrors);
      announcer.invalidSubmit(invalid[0], credentialFieldIssueMessage(invalid[1]), !blocked());
    } else {
      const failure: CredentialFeedback = { kind: "error", code };
      announcer.announce(credentialFeedbackMessage(failure));
      feedback.set(failure);
    }
  };

  const onSubmit = (event: SubmitEvent): void => {
    event.preventDefault();
    if (blocked()) {
      return;
    }
    announcer.clear();
    feedback.set(null);
    const submittedKind = kind();
    const submittedSource = source();
    const submittedWorld = world();
    const submittedLabel = label();
    const expectedPlayerName = playerName();
    const submittedPlayerName =
      submittedKind === "mail_cookie" && expectedPlayerName !== "" ? expectedPlayerName : null;
    const rawSecret = submittedSource === "cookie" ? secret() : "";
    const login =
      submittedSource === "forum_login" ? { username: username(), password: password() } : null;
    // 已聚焦的错误字段经常驻播报区反馈，其他情况移焦后读出字段错误。
    const errors: CredentialFieldErrors = {
      label: credentialFieldIssue("label", submittedLabel),
      ...(submittedPlayerName === null
        ? {}
        : { player_name: credentialFieldIssue("player_name", submittedPlayerName) }),
      ...(login === null
        ? { secret: credentialFieldIssue("secret", rawSecret) }
        : {
            username: credentialFieldIssue("username", login.username),
            password: credentialFieldIssue("password", login.password),
          }),
    };
    fields.show(errors);
    const firstInvalid = credentialFieldErrorsFirstInvalid(errors);
    if (firstInvalid !== null) {
      announcer.invalidSubmit(firstInvalid[0], credentialFieldIssueMessage(firstInvalid[1]), true);
      return;
    }
    // 只把冻结输入交给命令工厂。宿主用同一 ID 运行和重试，不再读取表单。
    const prepare = prepareAdminCredentialCreateOnce({
      kind: submittedKind,
      world: submittedWorld,
      label: submittedLabel,
      ...(submittedPlayerName === null ? {} : { player_name: submittedPlayerName }),
      ...(rawSecret === "" ? {} : { secret: rawSecret }),
      ...(login === null ? {} : { login }),
    });
    pending.submitWithReceipt(
      IMPORT_ENTITY,
      t("admin-credentials-import-action", {
        kind: credentialKindLabel(submittedKind),
        label: submittedLabel,
      }),
      (commandId, signal) => createAdminCredential(host, prepare(commandId), signal),
      onSuccess,
      (code) => onFailure(code, submittedSource),
    );
  };

  return (
    <>
      <form
        class="ui-panel admin-credentials-import"
        aria-busy={busy() ? "true" : "false"}
        method="post"
        novalidate
        aria-describedby={unknown() ? "import-unknown-help" : undefined}
        onSubmit={onSubmit}
      >
        <h2 class="ui-panel__title">{t("admin-credentials-create-title")}</h2>
        <label class="ui-field" for="import-kind">
          <span class="ui-field__label">{t("admin-credentials-kind")}</span>
          <select
            class="ui-input ui-input--select"
            id="import-kind"
            name="kind"
            autocomplete="off"
            disabled={blocked()}
            value={kind()}
            onChange={(event) => {
              if (blocked()) {
                return;
              }
              kind.set(event.currentTarget.value);
            }}
          >
            <option value="mail_cookie">{t("admin-credentials-kind-mail")}</option>
            <option value="forum_cookie">{t("admin-credentials-kind-forum")}</option>
          </select>
        </label>
        <CredentialInput
          field="label"
          label={t("admin-credentials-label")}
          name="label"
          type="text"
          autocomplete="off"
          required={true}
          value={label}
          fields={fields}
          blocked={blocked()}
        />
        <label class="ui-field" for="import-world">
          <span class="ui-field__label">{t("admin-credentials-world")}</span>
          <select
            class="ui-input ui-input--select"
            id="import-world"
            name="world"
            autocomplete="off"
            disabled={blocked()}
            value={world()}
            onChange={(event) => {
              if (blocked()) {
                return;
              }
              world.set(event.currentTarget.value);
            }}
          >
            <option value="main">{adminWorldLabel("main")}</option>
            <option value="isekai">{adminWorldLabel("isekai")}</option>
            <option value="shared">{t("admin-credentials-world-shared")}</option>
          </select>
        </label>
        <Show when={kind() === "mail_cookie"}>
          <CredentialInput
            field="player_name"
            label={t("admin-credentials-player-name")}
            name="player_name"
            type="text"
            autocomplete="off"
            literal={true}
            helpId="import-player-name-help"
            help={
              <p id="import-player-name-help" class="ui-field__hint">
                {t("admin-credentials-player-name-help")}
              </p>
            }
            value={playerName}
            fields={fields}
            blocked={blocked()}
          />
        </Show>
        <label class="ui-field" for="import-source">
          <span class="ui-field__label">{t("admin-credentials-source")}</span>
          <select
            class="ui-input ui-input--select"
            id="import-source"
            name="source"
            autocomplete="off"
            disabled={blocked()}
            aria-describedby="import-source-help"
            value={source()}
            onChange={(event) => {
              if (blocked()) {
                return;
              }
              source.set(event.currentTarget.value === "forum_login" ? "forum_login" : "cookie");
              // 已知未写入时切换来源，清除离开分支的敏感值，避免隐藏表单继续持有。
              clear();
              fields.reset(["secret", "username", "password"]);
              feedback.set(null);
              announcer.clear();
            }}
          >
            <option value="cookie">{t("admin-credentials-source-cookie")}</option>
            <option value="forum_login">{t("admin-credentials-source-login")}</option>
          </select>
        </label>
        <p id="import-source-help" class="ui-field__hint">
          {t("admin-credentials-source-help")}
        </p>
        <Show
          when={source() === "cookie"}
          fallback={
            <>
              <CredentialInput
                field="username"
                label={t("admin-credentials-login-username")}
                name="username"
                type="text"
                autocomplete="username"
                literal={true}
                required={true}
                maxlength={256}
                helpId="import-login-help"
                value={username}
                fields={fields}
                blocked={blocked()}
              />
              <CredentialInput
                field="password"
                label={t("admin-credentials-login-password")}
                name="password"
                type="password"
                autocomplete="current-password"
                literal={true}
                required={true}
                maxlength={4096}
                helpId="import-login-help"
                value={password}
                fields={fields}
                blocked={blocked()}
              />
              <p id="import-login-help" class="ui-field__hint">
                {t("admin-credentials-login-help")}
              </p>
            </>
          }
        >
          <CredentialInput
            field="secret"
            label={t("admin-credentials-secret")}
            name="cookie"
            type="password"
            autocomplete="off"
            literal={true}
            required={true}
            helpId="import-secret-help"
            value={secret}
            fields={fields}
            blocked={blocked()}
          />
          <p id="import-secret-help" class="ui-field__hint">
            {t("admin-credentials-secret-help")}
          </p>
        </Show>
        <Show when={unknown()}>
          <p id="import-unknown-help" role="status">
            {t("admin-credentials-import-unknown")}
          </p>
        </Show>
        <Show when={feedback()}>
          {(current) => (
            <p
              class={
                current().kind === "success"
                  ? "ui-field-message ui-field-message--success"
                  : "ui-field-message ui-field-message--error"
              }
            >
              {credentialFeedbackMessage(current())}
            </p>
          )}
        </Show>
        <button type="submit" class="ui-button ui-button--primary" disabled={blocked()}>
          {busy()
            ? t("admin-action-working")
            : source() === "forum_login"
              ? t("admin-credentials-login-submit")
              : t("admin-credentials-create-submit")}
        </button>
      </form>
      <FieldLiveRegion announcer={announcer} />
    </>
  );
}
