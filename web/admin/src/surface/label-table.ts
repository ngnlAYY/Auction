// 闭集取值到标签的查表；只认表自有键，避免 constructor 等原型键命中。

/** 取表中的自有键对应值；键不存在时返回 undefined。 */
export function tableValue<T>(table: Readonly<Record<string, T>>, key: string): T | undefined {
  return Object.hasOwn(table, key) ? table[key] : undefined;
}
