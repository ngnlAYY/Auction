// Public 各列表页大小偏好的本地存储与独立作用域提交辅助。

import { readQueryPairs, writeQueryPairs } from "@auction/web-shared/net/query";
import { getItem, setItem } from "@auction/web-shared/platform/storage";

import { currentBrowserSearch } from "../query/location";
import { acceptedPublicPageSize, DEFAULT_PAGE_SIZE } from "./constants";

/** Public 页面级与独立子列表的页长本地偏好作用域。 */
export type PublicPageSizeScope =
  | "default"
  | "movement"
  | "consignment-catalog"
  | "consignment-owned"
  | "consignment-orders";

const PAGE_SIZE_KEYS: Record<PublicPageSizeScope, string> = {
  default: "hv.public.page-size",
  movement: "hv.public.movement-page-size",
  "consignment-catalog": "hv.public.consignment-page-size",
  "consignment-owned": "hv.public.consignment-owned-page-size",
  "consignment-orders": "hv.public.consignment-orders-page-size",
};

/** URL 与本地存储共用的严格页大小解析；不接受符号、空白、小数或越界值。 */
export function parsePublicPageSize(value: string): number | null {
  if (value.length === 0 || !/^[0-9]+$/u.test(value)) {
    return null;
  }
  const parsed = Number(value);
  return Number.isSafeInteger(parsed) ? acceptedPublicPageSize(parsed) : null;
}

/** 读取已接受的页大小；缺失、损坏或越界时回退默认值（10）。 */
export function storedPublicPageSize(scope: PublicPageSizeScope): number {
  const stored = getItem(PAGE_SIZE_KEYS[scope]);
  return (stored === null ? null : parsePublicPageSize(stored)) ?? DEFAULT_PAGE_SIZE;
}

/** 只保存合法页大小；存储失败不改变当前页面。 */
export function savePublicPageSize(size: number, scope: PublicPageSizeScope): void {
  if (acceptedPublicPageSize(size) === null) {
    return;
  }
  setItem(PAGE_SIZE_KEYS[scope], String(size));
}

/** 独立分页域切换每页数量：先冻结离开历史项的旧数量，成功写入地址栏后再持久化本地偏好。 */
export function commitScopedPublicPageSize(
  size: number,
  previousSize: number,
  sizeKey: string,
  scope: PublicPageSizeScope,
  write: (size: number) => void,
): boolean {
  if (acceptedPublicPageSize(size) === null) {
    return false;
  }
  // 自定义输入可以提交当前数量：只记偏好，不能因此回到首页或追加历史条目。
  if (size === previousSize) {
    savePublicPageSize(size, scope);
    return true;
  }
  // 先冻结离开条目的数量（含默认 10），避免修改本地偏好后浏览器后退读到新偏好。
  if (
    !readQueryPairs().some(([name]) => name === sizeKey) &&
    !writeQueryPairs([sizeKey], [[sizeKey, String(previousSize)]], "replace")
  ) {
    return false;
  }
  const before = currentBrowserSearch();
  write(size);
  if (before === currentBrowserSearch()) {
    return false;
  }
  savePublicPageSize(size, scope);
  return true;
}
