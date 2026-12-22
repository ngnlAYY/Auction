// 本人寄售分页列表的读取视图：非法地址的清除入口、筛选条、空态、行列表与分页条，
// 挂单与订单两页共用。读取资源、恢复逻辑与筛选条内容归各页面。

import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";

import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { commitScopedPublicPageSize, type PublicPageSizeScope } from "../pagination/preferences";
import { ConsignmentPager } from "./pager";
import { PrivateReadError } from "./private-page";
import { ConsignmentListEmpty } from "./read-view";
import type { ResultResource } from "./result-resource";

/** 页码与页长由地址栏承载的列表查询。 */
interface PagedQuery {
  readonly page: number;
  readonly pageSize: number;
}

/** `useQueryState` 加各页的清除入口。 */
interface ListLocation<Query> {
  readonly state: () => Query | null;
  readonly push: (query: Query) => void;
  readonly replace: (query: Query) => void;
  readonly clear: () => void;
}

export function AccountList<Query extends PagedQuery, Item>(props: {
  readonly location: ListLocation<Query>;
  readonly read: ResultResource<
    { readonly items: readonly Item[]; readonly total: number },
    ConsignmentPrivateError
  >;
  readonly label: string;
  /** 页长写入地址栏的键与本地偏好的作用域。 */
  readonly pageSizeKey: string;
  readonly pageSizeScope: PublicPageSizeScope;
  readonly noneTitle: string;
  readonly filteredTitle: string;
  readonly filtered: (query: Query) => boolean;
  readonly onClearFilters: () => void;
  readonly filterBar: (query: () => Query) => JSX.Element;
  readonly itemKey: (item: Item) => string;
  readonly row: (item: () => Item) => JSX.Element;
}): JSX.Element {
  const location = props.location;
  return (
    <Switch>
      <Match when={location.state() === null}>
        <AsyncState
          kind="error"
          title={t("history-filter-settings")}
          detail=""
          retry={{ label: t("filter-clear"), onRetry: location.clear }}
        />
      </Match>
      <Match when={location.state()}>
        {(filter) => (
          <>
            {props.filterBar(filter)}
            <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
              <Match when={props.read.error()}>
                {(error) => <PrivateReadError error={error()} retry={props.read.restart} />}
              </Match>
              <Match when={props.read.value()}>
                {(page) => (
                  <>
                    <Show
                      when={page().items.length > 0}
                      fallback={
                        <ConsignmentListEmpty
                          noneTitle={props.noneTitle}
                          filteredTitle={props.filteredTitle}
                          onClearFilters={props.filtered(filter()) ? props.onClearFilters : null}
                        />
                      }
                    >
                      {/* 共享样式对行列表用 list-style: none 去掉标记，Safari 会因此丢掉列表语义，
                          必须显式补 role="list"（Biome 的 redundant-role 规则不覆盖该场景）。 */}
                      {/* biome-ignore lint/a11y/noRedundantRoles: list-style:none 使 Safari 丢失列表语义，显式 role 是必要的 */}
                      <ul class="public-consignment-account__rows" role="list">
                        <For each={page().items} keyed={props.itemKey}>
                          {(item) => props.row(item)}
                        </For>
                      </ul>
                    </Show>
                    <ConsignmentPager
                      label={props.label}
                      page={filter().page}
                      pageSize={filter().pageSize}
                      total={page().total}
                      onPage={(page) => location.push({ ...filter(), page })}
                      onClamp={(page) => location.replace({ ...filter(), page })}
                      onSize={(pageSize) =>
                        commitScopedPublicPageSize(
                          pageSize,
                          filter().pageSize,
                          props.pageSizeKey,
                          props.pageSizeScope,
                          (size) => location.push({ ...filter(), page: 1, pageSize: size }),
                        )
                      }
                    />
                  </>
                )}
              </Match>
            </Switch>
          </>
        )}
      </Match>
    </Switch>
  );
}
