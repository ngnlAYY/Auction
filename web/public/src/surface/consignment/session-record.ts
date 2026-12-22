// 寄售未决命令与结案结果的会话存储读写；损坏记录原样保留并按存储不可用处理。

import { decode } from "@auction/contracts/wire";
import { parseJson } from "@auction/web-shared/net/wire";
import { getSessionItem, setSessionItem } from "@auction/web-shared/platform/storage";
import { err, ok, type Result } from "@auction/web-shared/result";
import type * as v from "valibot";

import type { CommandError } from "../../api/commands";

/** 会话存储读写失败或已存记录无法核实时的本地错误。 */
export const STORAGE_FAILURE: CommandError = { status: 0, code: "pending_storage_unavailable" };
/** 回执与冻结记录对不上时的本地错误。 */
export const INVALID_RECEIPT: CommandError = { status: 200, code: "invalid_response" };

/** 一个存储键上的单条记录。 */
export interface SessionRecord<T> {
  /** 没有记录时给 null；超长、非法或未通过 `accept` 的记录返回错误。 */
  load(): Result<T | null, CommandError>;
  save(value: T): boolean;
  /** 写入墓碑值表示已结案。 */
  clear(): boolean;
}

/** 按 schema 读写 `key`；`maxLength` 是解析前的长度上限，`accept` 追加归属校验。 */
export function sessionRecord<TSchema extends v.GenericSchema>(
  key: string,
  schema: TSchema,
  maxLength: number,
  accept: (value: v.InferOutput<TSchema>) => boolean = () => true,
): SessionRecord<v.InferOutput<TSchema>> {
  return {
    load() {
      const raw = getSessionItem(key);
      if (raw === null || raw === "null") return ok(null);
      if (raw.length > maxLength) return err(STORAGE_FAILURE);
      const json = parseJson(raw, { uniqueKeys: "all" });
      if (!json.ok) return err(STORAGE_FAILURE);
      const record = decode(schema, json.value);
      // 无法证明损坏记录已结案，保留原值并阻止分配新命令 ID。
      return record.ok && accept(record.value) ? ok(record.value) : err(STORAGE_FAILURE);
    },
    save: (value) => setSessionItem(key, JSON.stringify(value)),
    clear: () => setSessionItem(key, "null"),
  };
}
