// Admin 接口共用的字段词法策略。

/** 命令回执与决定后续操作的读取在解析原文时必须传入：任意一层出现重复键，或数字使用
 * 小数、指数与 `-0` 词法时整份响应失败，与 Rust 对整数字段的直接反序列化一致，避免回执
 * 在 schema 解码前被后一个同名值覆盖。只有部分字段需要收紧的接口另用 `integerPaths` 策略。 */
export const ADMIN_INTEGER_FIELD_POLICY = { uniqueKeys: "all", numbers: "integers" } as const;
