// 本人订单的寄售专属书签与角色、世界、订单态筛选。

import {
  OrderRoleV2Schema,
  OrderStateV2Schema,
} from "@auction/contracts/dto/public/consignment/order-v2";
import { ListingWorldSchema } from "@auction/contracts/dto/public/consignment/states";
import { type QueryPair, useQueryState } from "@auction/web-shared/net/query";

import { type OwnedOrderQuery, validOwnedOrderQuery } from "../../api/consignment-orders";
import { DEFAULT_PAGE_SIZE } from "../pagination";
import { storedPublicPageSize } from "../pagination/preferences";
import { positiveInteger } from "./filter-query";

const KEYS = ["order_role", "order_world", "order_state", "order_page", "order_page_size"];
const DEFAULT_QUERY: OwnedOrderQuery = {
  role: null,
  world: null,
  state: null,
  page: 1,
  pageSize: DEFAULT_PAGE_SIZE,
};

function parse(pairs: readonly QueryPair[]): OwnedOrderQuery | null {
  const relevant = pairs.filter(([key]) => KEYS.includes(key));
  const values = new Map(relevant);
  if (values.size !== relevant.length) return null;
  const role = values.get("order_role");
  const world = values.get("order_world");
  const state = values.get("order_state");
  const query = {
    role: OrderRoleV2Schema.options.find((value) => value === role) ?? null,
    world: ListingWorldSchema.options.find((value) => value === world) ?? null,
    state: OrderStateV2Schema.options.find((value) => value === state) ?? null,
    page: positiveInteger(values.get("order_page") ?? "1", 0),
    pageSize:
      values.get("order_page_size") === undefined
        ? storedPublicPageSize("consignment-orders")
        : positiveInteger(values.get("order_page_size") ?? "", 0),
  };
  if (
    (role !== undefined && query.role === null) ||
    (world !== undefined && query.world === null) ||
    (state !== undefined && query.state === null) ||
    !validOwnedOrderQuery(query)
  ) {
    return null;
  }
  return query;
}

function serialize(query: OwnedOrderQuery | null): readonly QueryPair[] {
  if (query === null) return [];
  const pairs: QueryPair[] = [];
  if (query.role !== null) pairs.push(["order_role", query.role]);
  if (query.world !== null) pairs.push(["order_world", query.world]);
  if (query.state !== null) pairs.push(["order_state", query.state]);
  if (query.page !== 1) pairs.push(["order_page", String(query.page)]);
  if (
    query.pageSize !== DEFAULT_PAGE_SIZE ||
    query.pageSize !== storedPublicPageSize("consignment-orders")
  ) {
    pairs.push(["order_page_size", String(query.pageSize)]);
  }
  return pairs;
}

/** 只替换订单查询键，读写订单列表独立的本地页长偏好。 */
export function useOwnedOrderQuery() {
  const location = useQueryState(KEYS, parse, serialize);
  return {
    ...location,
    clear: () =>
      location.replace({ ...DEFAULT_QUERY, pageSize: storedPublicPageSize("consignment-orders") }),
  };
}
