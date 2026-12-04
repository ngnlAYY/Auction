// 浏览器 wire 格式的共享原语：与 serde_json 对齐的严格解析、安全整数边界与键集合谓词。
// 两端 decoder 都以这些谓词拒绝缺字段、未知字段和已丢失精度的整数，业务规则仍留在各自模块。

import { err, ok, type Result } from "../../result";

/** JSON（IEEE-754 double）能无损表达的最大整数；金额、计数与版本都不得超过它。 */
export const JSON_MAX_SAFE_INTEGER = 9_007_199_254_740_991;

/** 键值对形式的 JSON 对象。 */
export type JsonObject = Record<string, unknown>;

/** 在原文仍可用时校验 DTO 的字段。路径中的 null 表示数组下标。 */
export interface JsonFieldPolicy {
  readonly uniqueRootKeys?: readonly string[];
  readonly integerPaths?: readonly (readonly (string | null)[])[];
  /** `"all"`：任何一层对象里出现重复的键都拒绝。用于决定命令结果、写许可或登出的回执。 */
  readonly uniqueKeys?: "all";
  /** `"integers"`：整份文档里的数字都必须是整数词法（没有小数与指数，也不是 `-0`）。 */
  readonly numbers?: "integers";
}

/** 与 serde_json 的 128 层递归预算一致，最深允许 127 层容器。 */
const JSON_CONTAINER_LIMIT = 127;

/** 判断一个 `unknown` 是否为普通、非数组的 JSON 对象。 */
function jsonObject(value: unknown): JsonObject | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  let prototype: unknown;
  try {
    prototype = Object.getPrototypeOf(value);
  } catch {
    return null;
  }
  if (prototype !== Object.prototype && prototype !== null) {
    return null;
  }
  // JSON 对象与显式无原型对象之外的类型均不接受；后续只按字符串键读取。
  return value as JsonObject;
}

/** 字符串中是否存在无法配对的 UTF-16 代理项。 */
function hasLoneSurrogate(text: string): boolean {
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdbff) {
      index += 1;
      if (index >= text.length) {
        return true;
      }
      const low = text.charCodeAt(index);
      if (low < 0xdc00 || low > 0xdfff) {
        return true;
      }
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      return true;
    }
  }
  return false;
}

/**
 * 线性扫一遍已通过 JSON.parse 的原文：若不含 `\u` 转义、孤立代理项、数字指数 `e/E`
 * 与超长整数（>= 300 位），则所有解码数必有限、所有键和字符串必合法，可跳过整树遍历。
 */
function textNeedsStrictJsonTreeCheck(text: string): boolean {
  let inString = false;
  let digitRun = 0;
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    if (inString) {
      if (code === 0x5c) {
        index += 1;
        if (index < text.length && text.charCodeAt(index) === 0x75) {
          return true;
        }
        continue;
      }
      if (code === 0x22) {
        inString = false;
        continue;
      }
      if (code >= 0xd800 && code <= 0xdbff) {
        index += 1;
        if (index >= text.length) {
          return true;
        }
        const low = text.charCodeAt(index);
        if (low < 0xdc00 || low > 0xdfff) {
          return true;
        }
      } else if (code >= 0xdc00 && code <= 0xdfff) {
        return true;
      }
      continue;
    }
    if (code === 0x22) {
      inString = true;
      digitRun = 0;
      continue;
    }
    if (code >= 0x30 && code <= 0x39) {
      digitRun += 1;
      if (digitRun >= 300) {
        return true;
      }
      continue;
    }
    digitRun = 0;
    if (code === 0x65 || code === 0x45) {
      return true;
    }
  }
  return false;
}

/** 结果中的每个数字有限，且每个字符串与对象键都是合法 Unicode。 */
function validStrictJsonValue(root: unknown): boolean {
  const pending: unknown[] = [root];
  while (pending.length > 0) {
    const value = pending.pop();
    if (typeof value === "number") {
      if (!Number.isFinite(value)) {
        return false;
      }
      continue;
    }
    if (typeof value === "string") {
      if (hasLoneSurrogate(value)) {
        return false;
      }
      continue;
    }
    if (Array.isArray(value)) {
      for (const item of value) {
        pending.push(item);
      }
      continue;
    }
    if (typeof value === "object" && value !== null) {
      const object = value as JsonObject;
      for (const key in object) {
        if (!Object.hasOwn(object, key)) {
          continue;
        }
        if (hasLoneSurrogate(key)) {
          return false;
        }
        pending.push(object[key]);
      }
    }
  }
  return true;
}

const JSON_FIELD_TOKENS_SOURCE =
  '("(?:[^"\\\\]|\\\\.)*")([ \\t\\r\\n]*:)?|(-?[0-9]+(?:\\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)|[{}\\[\\]]';

/** 对已通过语法解析的原文检查字段词法；每个值都要检查，即使对象后来覆盖了同名键。 */
function validJsonFields(text: string, policy: JsonFieldPolicy): boolean {
  if (hasLoneSurrogate(text)) {
    return false;
  }
  const rootKeys =
    policy.uniqueRootKeys !== undefined && policy.uniqueRootKeys.length > 0
      ? new Set<string>()
      : null;
  const path: (string | null)[] = [];
  // 仅当策略要求全树键唯一时才按层维护键集合，避免大列表响应为数百个对象分配临时 Set。
  const seenKeys: (Set<string> | null)[] | null = policy.uniqueKeys === "all" ? [] : null;
  const tokenRegex = new RegExp(JSON_FIELD_TOKENS_SOURCE, "gu");
  for (;;) {
    const match = tokenRegex.exec(text);
    if (match === null) {
      break;
    }
    const token = match[0];
    const quoted = match[1];
    const colon = match[2];
    const number = match[3];
    if (quoted !== undefined) {
      const hasEscape = quoted.includes("\\");
      if (colon === undefined && !quoted.includes("\\u")) {
        // 非键名且不含 \u 转义的字符串值：原文已排除孤立代理项，无需二次 JSON.parse。
        continue;
      }
      const value: unknown = hasEscape ? JSON.parse(quoted) : quoted.slice(1, -1);
      if (typeof value !== "string" || (hasEscape && hasLoneSurrogate(value))) return false;
      if (colon !== undefined) {
        if (rootKeys !== null && path.length === 1 && policy.uniqueRootKeys?.includes(value)) {
          if (rootKeys.has(value)) return false;
          rootKeys.add(value);
        }
        if (seenKeys !== null) {
          const seen = seenKeys[seenKeys.length - 1];
          if (seen?.has(value) === true) return false;
          seen?.add(value);
        }
        path[path.length - 1] = value;
      }
    } else if (number !== undefined) {
      const hasFloatOrExp = number.includes(".") || number.includes("e") || number.includes("E");
      if ((hasFloatOrExp || number.length >= 300) && !Number.isFinite(Number(number))) return false;
      // serde 把带小数、指数的数字与 `-0` 都交给浮点 visitor，整数字段会拒绝它们。
      const integerLexeme = !hasFloatOrExp && number !== "-0";
      if (
        !integerLexeme &&
        (policy.numbers === "integers" ||
          policy.integerPaths?.some(
            (field) =>
              field.length === path.length && field.every((key, index) => key === path[index]),
          ))
      )
        return false;
    } else if (token === "{" || token === "[") {
      if (path.length === JSON_CONTAINER_LIMIT) return false;
      path.push(null);
      seenKeys?.push(token === "{" ? new Set() : null);
    } else {
      path.pop();
      seenKeys?.pop();
    }
  }
  return true;
}

/** 以 serde_json 的拒绝边界解析 JSON；按调用方指定的契约保留字段词法校验。 */
export function parseJson(text: string, policy?: JsonFieldPolicy): Result<unknown, "invalid_json"> {
  try {
    const value: unknown = JSON.parse(text);
    const valid =
      policy === undefined
        ? !textNeedsStrictJsonTreeCheck(text) || validStrictJsonValue(value)
        : validJsonFields(text, policy);
    return valid ? ok(value) : err("invalid_json");
  } catch {
    return err("invalid_json");
  }
}

/** 对象的键必须与 `keys` 完全一致：不接受缺失键，也不接受多余键。 */
function jsonExactKeys(object: JsonObject, keys: readonly string[]): boolean {
  const objectKeys = Object.keys(object);
  return objectKeys.length === keys.length && keys.every((key) => Object.hasOwn(object, key));
}

/** 值必须是键集合与 `keys` 完全一致（不缺键、无多余键）的对象；否则为 `null`。 */
export function jsonExactObject(value: unknown, keys: readonly string[]): JsonObject | null {
  const object = jsonObject(value);
  return object !== null && jsonExactKeys(object, keys) ? object : null;
}

/** 值是否为键集合与 `keys` 完全一致的对象；布尔形式便于直接作为 decoder 谓词。 */
export function jsonHasExactKeys(value: unknown, keys: readonly string[]): boolean {
  const object = jsonObject(value);
  return object !== null && jsonExactKeys(object, keys);
}

/** 键集合闭包：`required` 必须全部出现，只允许 `required ∪ optional`，`optional` 可以缺省。 */
export function jsonKeysOnly(
  object: JsonObject,
  required: readonly string[],
  optional: readonly string[],
): boolean {
  return (
    required.every((key) => Object.hasOwn(object, key)) &&
    Object.keys(object).every((key) => required.includes(key) || optional.includes(key))
  );
}
