// 浏览器 `localStorage` 与 `sessionStorage` 的容错读写。
// 存储不可用、被隐私设置禁用、配额不足或值损坏都只返回缺失/失败，不抛到当前页面；
// 本模块不持有键名，偏好与缓存的键由各 surface 自行声明。

import { parseJson } from "../../net/wire";
import { utf8ByteLength } from "../../text";

/** 单条本地 JSON 值的解析上限：拒绝被其他脚本写入或损坏的超大值，而不是部分解析。 */
const MAX_PARSED_BYTES = 2_000_000;

type StorageScope = "local" | "session";

/** 取得可用存储；访问被安全策略阻止时视为存储不可用。 */
function availableStorage(scope: StorageScope = "local"): Storage | null {
  if (typeof window === "undefined") {
    return null;
  }
  try {
    return scope === "session" ? window.sessionStorage : window.localStorage;
  } catch {
    return null;
  }
}

function readItem(storage: Storage | null, key: string): string | null {
  if (storage === null) {
    return null;
  }
  try {
    return storage.getItem(key);
  } catch {
    return null;
  }
}

function writeItem(storage: Storage | null, key: string, value: string): boolean {
  if (storage === null) {
    return false;
  }
  try {
    storage.setItem(key, value);
    return true;
  } catch {
    return false;
  }
}

/** 读取本地存储的原始字符串值；缺失或读取失败返回 `null`。 */
export function getItem(key: string): string | null {
  return readItem(availableStorage(), key);
}

/** 写入本地存储；成功返回 `true`，配额不足等失败返回 `false`。 */
export function setItem(key: string, value: string): boolean {
  return writeItem(availableStorage(), key, value);
}

/** 读取当前标签页的会话存储；缺失或读取失败返回 `null`。 */
export function getSessionItem(key: string): string | null {
  return readItem(availableStorage("session"), key);
}

/** 写入当前标签页的会话存储；成功返回 `true`，不可写时返回 `false`。 */
export function setSessionItem(key: string, value: string): boolean {
  return writeItem(availableStorage("session"), key, value);
}

/** 删除单个键；键不存在或存储不可用时静默返回。 */
export function removeItem(key: string): void {
  const storage = availableStorage();
  if (storage === null) {
    return;
  }
  try {
    storage.removeItem(key);
  } catch {
    // 删除失败不影响当前页面；不覆盖或清理其他键。
  }
}

/** 当前存储中的全部键；按浏览器给出的顺序返回，存储不可用时为空。 */
export function keys(): readonly string[] {
  const storage = availableStorage();
  if (storage === null) {
    return [];
  }
  const result: string[] = [];
  let length = 0;
  try {
    length = storage.length;
  } catch {
    return [];
  }
  for (let index = 0; index < length; index += 1) {
    try {
      const key = storage.key(index);
      if (key !== null) {
        result.push(key);
      }
    } catch {
      // 单个键读取失败按缺失处理，继续读取其余键。
    }
  }
  return result;
}

/** 把解析出的 JSON 值收窄为调用方 DTO；形状不符时返回 `null`。 */
export type ParsedValueDecoder<T> = (value: unknown) => T | null;

/** 读取并反序列化 JSON 值；缺失、超过解析上限或格式损坏时返回 `null`。 */
export function getParsed(key: string): unknown | null;
export function getParsed<T>(key: string, decode: ParsedValueDecoder<T>): T | null;
export function getParsed<T>(key: string, decode?: ParsedValueDecoder<T>): T | unknown | null {
  const raw = getItem(key);
  if (raw === null) {
    return null;
  }
  // 每个 UTF-16 码元按 UTF-8 编码至少占 1 字节、至多占 3 字节；先用码元长度快筛上限。
  if (
    raw.length > MAX_PARSED_BYTES ||
    (raw.length * 3 > MAX_PARSED_BYTES && utf8ByteLength(raw) > MAX_PARSED_BYTES)
  ) {
    return null;
  }
  try {
    const parsed = parseJson(raw);
    if (!parsed.ok) {
      return null;
    }
    // 泛型本身不能提供运行期形状信息；调用方传入 decoder 时才把 JSON 当作 DTO 返回。
    return decode === undefined ? parsed.value : decode(parsed.value);
  } catch {
    return null;
  }
}
