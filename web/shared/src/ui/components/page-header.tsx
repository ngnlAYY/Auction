// 页面头：返回链接、标题行（标题、徽标、右侧动作）与可选导语。
// 标题始终是 <h1>；focusable 保持 tabindex=-1，供路由切换后的焦点管理使用。

import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { Link } from "../../router/link";

/** 返回链接：文案与目标地址由调用方给出；站内地址走路由内导航，不整页刷新。 */
export interface PageHeaderBack {
  readonly label: string;
  readonly href: string;
}

/** 页头的标题、可见性、焦点与附属内容。 */
export interface PageHeaderProps {
  readonly title: string;
  readonly headingId?: string | undefined;
  /** 为 true 时标题带 tabindex=-1，路由切换后可被程序化聚焦。 */
  readonly focusable?: boolean | undefined;
  /** 为 true 时整个页头视觉隐藏，只留给辅助技术（Public 数据页）。 */
  readonly hidden?: boolean | undefined;
  readonly back?: PageHeaderBack | undefined;
  readonly lede?: string | undefined;
  readonly actions?: JSX.Element;
  readonly badges?: JSX.Element;
}

/** 渲染页头；返回链接独占一行在标题上方，标题行可换行。 */
export function PageHeader(props: PageHeaderProps): JSX.Element {
  return (
    <header class={["ui-page-header", { "ui-page-header--hidden": props.hidden === true }]}>
      <Show when={props.back}>
        {(back) => (
          <Link class="ui-page-header__back" href={back().href}>
            <span aria-hidden="true">‹</span>
            {back().label}
          </Link>
        )}
      </Show>
      <div class="ui-page-header__row">
        <h1
          id={props.headingId}
          class="ui-page-header__title"
          tabindex={props.focusable === true ? "-1" : undefined}
        >
          {props.title}
        </h1>
        <Show when={props.badges}>
          {(badges) => <div class="ui-page-header__badges">{badges()}</div>}
        </Show>
        <Show when={props.actions}>
          {(actions) => <div class="ui-page-header__actions">{actions()}</div>}
        </Show>
      </div>
      <Show when={props.lede}>{(lede) => <p class="ui-page-header__lede">{lede()}</p>}</Show>
    </header>
  );
}
