// 泛型两阶段确认草稿。
//
// 表单命令先冻结负载与 `command_id` 进入确认态，二次确认后交给宿主发送；同一输入签名
// 复用 `command_id` 以支撑服务端幂等。发送、结果未知与原样重试归宿主所有，本模块不发请求。
//
// hook 不硬编码文案与业务字段。

import { createUuidV4 } from "../../platform/uuid";
import { type Cell, createCell } from "../../reactive/cell";

/** 两阶段确认草稿的共享状态。`P` 为命令负载，且必须是可结构化克隆的纯数据。 */
export interface ConfirmCommand<P> {
  /** 当前处于确认态的命令；非 `null` 时表单渲染确认视图。 */
  readonly confirmation: Cell<P | null>;
  /**
   * 第一阶段：冻结负载并进入确认态，返回冻结后的负载。
   * 负载必须是可结构化克隆的纯数据；内部状态与返回值各取一份独立快照。
   * 签名一致时复用其 `command_id`。
   */
  begin(signature: string, build: (commandId: string) => P): P;
  /** 从确认态返回编辑态；冻结的 `command_id` 保留，同签名输入仍会复用。 */
  cancelConfirmation(): void;
  /** 彻底清空确认态与冻结的 `command_id`（弹窗关闭路径使用）。 */
  reset(): void;
}

/** 冻结的「输入签名 → command_id」；签名不变时重试复用同一 command_id。 */
interface FrozenCommand {
  readonly signature: string;
  readonly commandId: string;
}

/** 创建一套两阶段确认草稿状态。 */
export function useConfirmCommand<P>(): ConfirmCommand<P> {
  const confirmation = createCell<P | null>(null);
  const frozen = createCell<FrozenCommand | null>(null);

  return {
    confirmation,
    begin(signature, build) {
      const remembered = frozen.peek();
      let commandId: string;
      if (remembered !== null && remembered.signature === signature) {
        commandId = remembered.commandId;
      } else {
        commandId = createUuidV4();
        frozen.set({ signature, commandId });
      }
      const pending = build(commandId);
      confirmation.set(structuredClone(pending));
      return structuredClone(pending);
    },
    cancelConfirmation() {
      confirmation.set(null);
    },
    reset() {
      confirmation.set(null);
      frozen.set(null);
    },
  };
}
