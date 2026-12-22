// 本人订单列表：按角色、世界与订单态筛选，只展示本人作为买家或卖家的订单。

import type { OrderV2 } from "@auction/contracts/dto/public/consignment/order-v2";
import {
  OrderRoleV2Schema,
  OrderStateV2Schema,
} from "@auction/contracts/dto/public/consignment/order-v2";
import { ListingWorldSchema } from "@auction/contracts/dto/public/consignment/states";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";

import { fetchOwnedOrders, type OwnedOrderQuery } from "../../api/consignment-orders";
import { useClearFiltersWithFocus } from "../filter-focus";
import { commitScopedPublicPageSize } from "../pagination/preferences";
import { AccountFilterBar, FilterSelect } from "./filter-controls";
import { consignmentWorldLabel } from "./filters";
import {
  orderHref,
  orderKindKey,
  orderRoleKey,
  orderStateBadgeClass,
  orderStateKey,
} from "./order-labels";
import { useOwnedOrderQuery } from "./order-query";
import { ConsignmentPager } from "./pager";
import { PrivateConsignmentPage, PrivateReadError } from "./private-page";
import { ConsignmentListEmpty } from "./read-view";
import { useConsignmentRefresh } from "./refresh";
import { createResultResource } from "./result-resource";

/** 路由 `/consignment/orders`：认证的本人订单列表；寄售开关不参与历史读取。 */
export function MyOrders(): JSX.Element {
  return (
    <PrivateConsignmentPage title={t("consignment-orders")} account>
      {(userId, canUse) => <OwnedOrders userId={userId} canUse={canUse} />}
    </PrivateConsignmentPage>
  );
}

function OwnedOrders(props: {
  readonly userId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const location = useOwnedOrderQuery();
  const query = location.state;
  const clearFilters = useClearFiltersWithFocus([FIRST_FILTER_ID], () => {
    const current = query();
    if (current !== null) location.push(clearedOrderQuery(current));
  });
  const request = createValueMemo(() => (props.canUse() ? query() : null));
  const read = createResultResource(
    request,
    async (requested, signal) =>
      requested === null ? null : fetchOwnedOrders(props.userId, requested, signal),
    (requested) => props.canUse() && requested === request(),
  );
  // 订单阶段事件没有公开订阅，页面可见与恢复焦点时按固定间隔重读权威接口。
  useConsignmentRefresh(props.canUse, () => {
    if (props.canUse()) read.restart();
  });

  return (
    <Switch>
      <Match when={query() === null}>
        <AsyncState
          kind="error"
          title={t("history-filter-settings")}
          detail=""
          retry={{ label: t("filter-clear"), onRetry: location.clear }}
        />
      </Match>
      <Match when={query()}>
        {(filter) => (
          <>
            <OrderFilter query={filter()} onChange={location.push} onClear={clearFilters} />
            <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
              <Match when={read.error()}>
                {(error) => <PrivateReadError error={error()} retry={read.restart} />}
              </Match>
              <Match when={read.value()}>
                {(page) => (
                  <>
                    <Show
                      when={page().items.length > 0}
                      fallback={
                        <ConsignmentListEmpty
                          noneTitle={t("consignment-order-empty-unfiltered")}
                          filteredTitle={t("consignment-order-empty")}
                          onClearFilters={hasOrderFilters(filter()) ? clearFilters : null}
                        />
                      }
                    >
                      {/* 共享样式对行列表用 list-style: none 去掉标记，Safari 会因此丢掉列表语义，
                          必须显式补 role="list"（Biome 的 redundant-role 规则不覆盖该场景）。 */}
                      {/* biome-ignore lint/a11y/noRedundantRoles: list-style:none 使 Safari 丢失列表语义，显式 role 是必要的 */}
                      <ul class="public-consignment-account__rows" role="list">
                        <For each={page().items} keyed={(item) => item.contract_id}>
                          {(order) => <OrderRow order={order()} />}
                        </For>
                      </ul>
                    </Show>
                    <ConsignmentPager
                      label={t("consignment-orders")}
                      page={filter().page}
                      pageSize={filter().pageSize}
                      total={page().total}
                      onPage={(page) => location.push({ ...filter(), page })}
                      onClamp={(page) => location.replace({ ...filter(), page })}
                      onSize={(pageSize) =>
                        commitScopedPublicPageSize(
                          pageSize,
                          filter().pageSize,
                          "order_page_size",
                          "consignment-orders",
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

/** 角色、世界、状态任一已选即视为有生效筛选。 */
function hasOrderFilters(query: OwnedOrderQuery): boolean {
  return query.role !== null || query.world !== null || query.state !== null;
}

/** 清除筛选并回到第一页；筛选条的“清除”按钮与空态的“清除筛选”共用这一条路径。 */
function clearedOrderQuery(query: OwnedOrderQuery): OwnedOrderQuery {
  return { ...query, role: null, world: null, state: null, page: 1 };
}

/** 筛选条第一个控件（角色）的元素 ID；清除筛选后焦点交给它。 */
const FIRST_FILTER_ID = "public-consignment-orders-filter";

function OrderFilter(props: {
  readonly query: OwnedOrderQuery;
  readonly onChange: (query: OwnedOrderQuery) => void;
  readonly onClear: () => void;
}): JSX.Element {
  return (
    <AccountFilterBar active={hasOrderFilters(props.query)} onClear={props.onClear}>
      <FilterSelect
        id={FIRST_FILTER_ID}
        label={t("consignment-order-role")}
        name="role"
        value={props.query.role}
        options={OrderRoleV2Schema.options}
        optionLabel={(role) => t(orderRoleKey(role))}
        onSelect={(role) => props.onChange({ ...props.query, role, page: 1 })}
      />
      <FilterSelect
        label={t("consignment-world")}
        name="world"
        value={props.query.world}
        options={ListingWorldSchema.options}
        optionLabel={consignmentWorldLabel}
        onSelect={(world) => props.onChange({ ...props.query, world, page: 1 })}
      />
      <FilterSelect
        label={t("consignment-order-state-filter")}
        name="state"
        value={props.query.state}
        options={OrderStateV2Schema.options}
        optionLabel={(state) => t(orderStateKey(state))}
        onSelect={(state) => props.onChange({ ...props.query, state, page: 1 })}
      />
    </AccountFilterBar>
  );
}

function OrderRow(props: { readonly order: OrderV2 }): JSX.Element {
  return (
    <li class="ui-panel public-consignment-account__row">
      <div class="public-consignment-account__row-main">
        <div class="public-consignment-account__row-head">
          <Link
            class="public-consignment-account__row-title"
            href={orderHref(props.order.contract_id)}
          >
            {t(orderKindKey(props.order.kind))}
          </Link>
          <span class={orderStateBadgeClass(props.order.order_state)}>
            {t(orderStateKey(props.order.order_state))}
          </span>
        </div>
        <div class="public-consignment-account__row-meta">
          <span>{t(orderRoleKey(props.order.role))}</span>
          <span aria-hidden="true">·</span>
          <span>{consignmentWorldLabel(props.order.world)}</span>
          <Show when={props.order.deadline_at}>
            {(deadline) => (
              <>
                <span aria-hidden="true">·</span>
                <Time value={deadline()} />
              </>
            )}
          </Show>
        </div>
      </div>
      <Show when={props.order.price}>
        {(price) => (
          <div class="public-consignment-account__row-side">
            <span class="public-consignment-account__row-price">{formatCreditAmount(price())}</span>
          </div>
        )}
      </Show>
    </li>
  );
}
