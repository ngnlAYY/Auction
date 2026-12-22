// 手动整页重载的统一确认入口：各处登记“重载会清除什么”，刷新按钮共用一次确认。
// 登记表是模块级的：构建漂移提示条挂在外壳之外，拿不到外壳持有的命令与回执。

/** 返回确认文案表示重载会丢失内容；没有可丢失的内容时返回 null。 */
export type ReloadRisk = () => string | null;

const risks = new Set<ReloadRisk>();

/** 登记一处重载风险；返回的函数撤销登记，随持有内容的宿主一起调用。 */
export function registerReloadRisk(risk: ReloadRisk): () => void {
  risks.add(risk);
  return () => {
    risks.delete(risk);
  };
}

/** 一次手动重载的结果：已发起、用户取消，或浏览器拒绝确认、拒绝重载。 */
export type ReloadOutcome = "requested" | "declined" | "failed";

/** 由用户点击触发的整页重载。点击时即时读取风险，多处风险合并在一次确认里说明。 */
export function requestPageReload(): ReloadOutcome {
  if (typeof window === "undefined") {
    return "failed";
  }
  try {
    const messages = [...risks].map((risk) => risk()).filter((message) => message !== null);
    if (messages.length > 0 && !window.confirm(messages.join("\n\n"))) {
      return "declined";
    }
    window.location.reload();
    return "requested";
  } catch {
    // 保留当前页面及其内存记录，由调用方决定是否提示。
    return "failed";
  }
}
