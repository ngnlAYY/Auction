// 寄售列表的独立分页条：复用底层控件与 Public 文案，不写拍卖 URL 与页长偏好。

import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";
import { Pager } from "@auction/web-shared/ui/components/pager";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { PUBLIC_PAGE_SIZES } from "../pagination";
import { publicOffsetLastPage } from "../pagination/parameters";

/** 目录、本人挂单与本人订单共用；翻页、超界钳位与页长提交由调用方决定。 */
export function ConsignmentPager(props: {
  readonly label: string;
  readonly page: number;
  readonly pageSize: number;
  readonly total: number;
  readonly onPage: (page: number) => void;
  readonly onClamp: (page: number) => unknown;
  readonly onSize: (size: number) => boolean;
}): JSX.Element {
  // PublicPager 的页长回调写入拍卖 URL 和偏好；直接复用同一底层控件，保持寄售查询独立。
  return (
    <Pager
      pageLevel
      page={props.page}
      pageSize={props.pageSize}
      total={props.total}
      maxPage={publicOffsetLastPage(props.pageSize)}
      label={props.label}
      previousLabel={t("catalog-previous")}
      status={(value) => t("catalog-page", { page: value[0], pages: value[1] })}
      nextLabel={t("catalog-next")}
      jumpLabel={t("pagination-jump")}
      jumpButtonLabel={t("catalog-page-go")}
      rangeSummary={(value) =>
        t("pagination-range", {
          start: String(value[0]),
          end: String(value[1]),
          total: String(value[2]),
        })
      }
      pageSizeOptions={PUBLIC_PAGE_SIZES}
      pageSizeLabel={t("pagination-size")}
      pageSizeOptionLabel={(count) => t("pagination-size-option", { count: String(count) })}
      maxPageSize={MAX_PUBLIC_PAGE_SIZE}
      allowCustomPageSize
      pageSizeCustomLabel={t("pagination-custom")}
      pageSizeApplyLabel={t("pagination-apply")}
      pageSizeInvalidLabel={t("pagination-size-limit", { maximum: String(MAX_PUBLIC_PAGE_SIZE) })}
      onPageChange={props.onPage}
      onPageClamp={props.onClamp}
      onPageSizeChange={props.onSize}
    />
  );
}
