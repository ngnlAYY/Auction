// 运行配置写入命令的冻结执行体；成功结果同时投影出下一份安全表单。

import { err, ok, type Result } from "@auction/web-shared/result";
import { type AdminWriteFailure, writeOutcomeUnknown } from "../../api/failure";
import {
  type AdminRuntimeConfig,
  type AdminRuntimeConfigCommandPreparation,
  updateAdminRuntimeConfig,
} from "../../api/runtime-config";
import type { AdminSessionHost } from "../../api/session";
import { type RuntimeConfigForm, runtimeConfigFormFromResponse } from "./model";

export interface ConfigUpdateOutcome {
  readonly result: AdminRuntimeConfig;
  readonly nextForm: RuntimeConfigForm;
}

/** 每次重试复用同一个准备好的命令正文，校验失败视为写入结果未知。 */
export async function updateRuntimeConfigCommand(
  host: AdminSessionHost,
  commandId: string,
  prepared: AdminRuntimeConfigCommandPreparation,
  signal: AbortSignal,
): Promise<Result<ConfigUpdateOutcome, AdminWriteFailure>> {
  const result = await updateAdminRuntimeConfig(host, commandId, prepared, signal);
  if (!result.ok) {
    return result;
  }
  // `AdminRuntimeConfig` 与普通读取响应结构一致；直接投影，避免手写白名单漏掉新增字段。
  const nextForm = runtimeConfigFormFromResponse(result.value);
  if (!nextForm.ok) {
    return err(writeOutcomeUnknown("invalid_response"));
  }
  return ok({ result: result.value, nextForm: nextForm.value });
}
