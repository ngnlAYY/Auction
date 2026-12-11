// 监听器模式与地址配置控件。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { RuntimeSection, SelectField, TextField, useRuntimeConfigFieldReaders } from "./fields";

/** 监听器分组；TCP 只编辑地址，Unix 套接字编辑分组、路径与运行目录。 */
export function ListenerSection(): JSX.Element {
  const readers = useRuntimeConfigFieldReaders();
  const listenerMode = createValueMemo(() => readers.readInput("listener.mode"));
  return (
    <RuntimeSection title={t("admin-runtime-section-listener")} open={false}>
      <p class="admin-runtime-section-warning">{t("admin-runtime-listener-warning")}</p>
      <div class="admin-runtime-field-grid">
        <SelectField
          path="listener.mode"
          label={t("admin-runtime-listener-mode")}
          options={[
            ["tcp", t("admin-runtime-listener-tcp")],
            ["unix", t("admin-runtime-listener-unix")],
          ]}
        />
        <Show
          when={listenerMode() === "tcp"}
          fallback={
            <>
              <TextField path="listener.group" label={t("admin-runtime-listener-group")} />
              <TextField path="listener.socket_path" label={t("admin-runtime-listener-socket")} />
              <TextField
                path="listener.runtime_directory"
                label={t("admin-runtime-listener-directory")}
              />
            </>
          }
        >
          <TextField path="listener.address" label={t("admin-runtime-listener-address")} />
        </Show>
      </div>
    </RuntimeSection>
  );
}
