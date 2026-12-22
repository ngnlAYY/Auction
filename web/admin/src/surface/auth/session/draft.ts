// 会话归约期间的可变草稿与提交边界。
// 状态机只在副本上迁移，返回给调用方的旧快照不被就地修改。

import type { Cookie, Effect, State } from "./index";

/** 单次事件携带的观测值与顺序执行的副作用队列。 */
export interface Actions {
  readonly cookie: Cookie;
  readonly now: number;
  readonly effects: Effect[];
}

/** 归约期间可直接改写的状态副本，字段与 `State` 相同；提交时整体替换。 */
export type Draft = State;

/** 复制状态的可变字段；嵌套的活动与在途续期对象也单独复制，避免写入影响旧快照。 */
export function stateDraft(state: State): Draft {
  return {
    ...state,
    renewal: state.renewal === null ? null : { ...state.renewal },
    notices: { ...state.notices },
    activity: { ...state.activity },
  };
}

/** 用草稿覆盖归约涉及的字段；未识别的字段原样保留。 */
export function commitDraft(state: State, draft: Draft): State {
  return { ...state, ...draft };
}
