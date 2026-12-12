// 徽标的语气与类名映射：业务模块把自己的状态映射到语气，样式只认语气，CSS 里不出现业务名。

/** 徽标语气；样式 `ui-badge--ok|info|warn|danger`，`neutral` 使用基础外观。 */
export type BadgeTone = "ok" | "info" | "warn" | "danger" | "neutral";

/** 徽标的可选修饰：`md` 大一档字号，`count` 数量徽标（居中等宽数字），`wrap` 允许长文案换行。 */
export interface BadgeOptions {
  readonly size?: "md";
  readonly count?: boolean;
  readonly wrap?: boolean;
}

/** 返回 `ui-badge` 加语气与修饰的类名串；语气是封闭集合，未知值由类型拒绝。 */
export function badgeClass(tone: BadgeTone, options: BadgeOptions = {}): string {
  const classes = ["ui-badge"];
  if (tone !== "neutral") {
    classes.push(`ui-badge--${tone}`);
  }
  if (options.size === "md") {
    classes.push("ui-badge--md");
  }
  if (options.count === true) {
    classes.push("ui-badge--count");
  }
  if (options.wrap === true) {
    classes.push("ui-badge--wrap");
  }
  return classes.join(" ");
}
