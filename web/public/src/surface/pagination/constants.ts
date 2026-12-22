// Public 列表分页数量契约常量与合法性判定；与 UI 组件解耦，避免仅读取页长偏好时将分页组件拉入首屏。

import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";

/** Public 目录与列表的默认每页条数。 */
export const DEFAULT_PAGE_SIZE = 10;

/** 履约进度接口的每页数量上限；超过时服务端返回 400。页面按上限请求，自定义输入超出时就地提示。 */
export const MAX_FULFILLMENT_PAGE_SIZE = 100;

/** Public 分页器预设的每页条数选项。 */
export const PUBLIC_PAGE_SIZES = [10, 20, 50, 100] as const;

// 预设与默认值都必须是后端接受的页长，否则选择预设就会得到 400。
if (DEFAULT_PAGE_SIZE < 1 || DEFAULT_PAGE_SIZE > MAX_PUBLIC_PAGE_SIZE) {
  throw new Error("Public 默认页长超出契约范围");
}
if (PUBLIC_PAGE_SIZES[3] > MAX_PUBLIC_PAGE_SIZE) {
  throw new Error("Public 分页预设超出契约上限");
}

/** 每页数量只接受 1 到契约上限；超出的页长后端一律拒绝，不能写进 URL、偏好或请求。 */
export function acceptedPublicPageSize(size: number): number | null {
  return Number.isInteger(size) && size >= 1 && size <= MAX_PUBLIC_PAGE_SIZE ? size : null;
}

/** 非法或超过上限的数量回退默认值，不截断成上限。 */
export function normalizePublicPageSize(size: number): number {
  return acceptedPublicPageSize(size) ?? DEFAULT_PAGE_SIZE;
}
