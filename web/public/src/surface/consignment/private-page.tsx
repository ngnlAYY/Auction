// 本人寄售页面共用的账户版式、权威身份门与安全错误文案。

import "../../../assets/consignment.css";
import "../../../assets/consignment-account.css";

import type { ListingViewV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { Link, type RoutePageProps } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { PageHeader, type PageHeaderBack } from "@auction/web-shared/ui/components/page-header";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show, useContext } from "solid-js";

import { type ConsignmentPrivateError, validConsignmentUuid } from "../../api/consignment-private";
import { PublicCommandIdentityContext } from "../commands/pending";
import { PublicCommandOwnerContext, PublicSessionResourceContext } from "../index";
import { loginHrefForCurrentLocation } from "../session";
import { currentSessionConfirmation } from "../shell/session-authority";
import { createConfirmedIdentity } from "./confirmed-identity";
import { listingWriteErrorKey } from "./labels";

/** 本人详情的站内地址，只接收由路由或契约解码确认的挂单 ID。 */
export function ownedConsignmentHref(listingId: string): string {
  return `/consignment/me/${listingId}`;
}

/** 提取安全装备投影；没有快照的状态仍可展示。 */
export function ownedEquipment(view: ListingViewV2) {
  return "equipment" in view ? view.equipment : null;
}

/** 业务码仅查显式译文，未知错误使用 Public 通用提示。 */
export function consignmentErrorMessage(error: ConsignmentPrivateError): string {
  if (error.status === 401) return t("command-session-expired");
  const key = listingWriteErrorKey(error.code);
  if (key !== null) return t(key);
  switch (error.code) {
    case "session_changed":
      return t("command-retry-session-pending");
    case "outcome_unknown":
      return t("consignment-pending");
    case "network_error":
      return t("error-network");
    case "request_timeout":
    case "timeout":
      return t("error-request-timeout");
    case "invalid_response":
      return t("error-invalid-response");
    case "command_not_sent":
      return t("command-not-sent");
    default:
      return t("data-error");
  }
}

/** 砍价与问答的拒绝：资格不符指当前账号或交易对方，不是挂单卖家的登记资格。 */
export function interactionErrorMessage(error: ConsignmentPrivateError): string {
  return error.code === "participant_ineligible"
    ? t("consignment-interaction-participant-ineligible")
    : consignmentErrorMessage(error);
}

/** 统一的“不存在”态：说明对象不存在，并给出返回上一级列表的链接，不提供无意义的重试。 */
export function PrivateNotFound(props: {
  readonly title: string;
  readonly href: string;
  readonly label: string;
}): JSX.Element {
  return (
    <AsyncState
      kind="not-found"
      title={props.title}
      action={{ label: props.label, href: props.href }}
    />
  );
}

/** 本人挂单读取 404 时的不存在态去处。 */
export function listingNotFoundTarget() {
  return {
    title: t("consignment-not-found"),
    href: "/consignment/me",
    label: t("consignment-mine"),
  };
}

/** 子页（寄件指引、重新上架）返回所属挂单详情；地址非法时退回本人列表。 */
export function listingSubpageBack(listingId: string | null): PageHeaderBack {
  return listingId === null
    ? listingListBack()
    : { label: t("consignment-detail"), href: ownedConsignmentHref(listingId) };
}

function listingListBack(): PageHeaderBack {
  return { label: t("consignment-mine"), href: "/consignment/me" };
}

/**
 * 按地址中的挂单 ID 装配本人单挂单页：ID 先经规范 UUID 校验，非法值不发起请求；
 * 路由参数变化即重建内容。
 */
export function OwnedListingPage(props: {
  readonly params: RoutePageProps["params"];
  readonly title: string;
  /** 页头返回链接；缺省返回本人列表。 */
  readonly back?: (listingId: string | null) => PageHeaderBack;
  readonly children: (userId: string, listingId: string, canUse: () => boolean) => JSX.Element;
}): JSX.Element {
  const listingId = () => {
    const value = props.params.listing_id ?? "";
    return validConsignmentUuid(value) ? value : null;
  };
  return (
    <PrivateConsignmentPage
      title={props.title}
      heading
      back={props.back?.(listingId()) ?? listingListBack()}
    >
      {(userId, canUse) => (
        <Show when={listingId()} keyed fallback={<PrivateNotFound {...listingNotFoundTarget()} />}>
          {(id) => props.children(userId, id, canUse)}
        </Show>
      )}
    </PrivateConsignmentPage>
  );
}

/** 本人页读取出错，依靠重新读取恢复，是否保留旧快照由调用页决定；404 且给出去处时改为统一的不存在态。 */
export function PrivateReadError(props: {
  readonly error: ConsignmentPrivateError;
  readonly retry: () => void;
  readonly notFound?: { readonly title: string; readonly href: string; readonly label: string };
}): JSX.Element {
  return (
    <Show
      when={props.error.status === 404 ? props.notFound : undefined}
      fallback={<PrivateRetryError error={props.error} retry={props.retry} />}
    >
      {(target) => (
        <PrivateNotFound title={target().title} href={target().href} label={target().label} />
      )}
    </Show>
  );
}

function PrivateRetryError(props: {
  readonly error: ConsignmentPrivateError;
  readonly retry: () => void;
}): JSX.Element {
  return (
    <AsyncState
      kind="error"
      title={consignmentErrorMessage(props.error)}
      detail=""
      retry={{ label: t("data-retry"), onRetry: () => props.retry() }}
    />
  );
}

/** 账号寄售子导航：胶囊标签页，窄屏换行；当前页由 Link 自动标注 aria-current。 */
export function ConsignmentAccountNav(): JSX.Element {
  return (
    <nav class="ui-tabs" aria-label={t("consignment-account-nav")}>
      <Link class="ui-tabs__tab" href="/consignment/me">
        {t("consignment-mine")}
      </Link>
      <Link class="ui-tabs__tab" href="/consignment/offers">
        {t("consignment-offers")}
      </Link>
      <Link class="ui-tabs__tab" href="/consignment/orders">
        {t("consignment-orders")}
      </Link>
      <Link class="ui-tabs__tab" href="/consignment/rights">
        {t("consignment-rights-nav")}
      </Link>
    </nav>
  );
}

/**
 * 账户会话从未确认时不挂载表单、私有数据和命令入口。确认后会话暂时读取失败只让 `canUse` 为假
 * 并在上方提示，子树保持挂载；明确匿名、退出或换号才销毁未决命令与草稿。
 */
export function PrivateConsignmentPage(props: {
  readonly title: string;
  /** 渲染页面 h1；登记页自带 h1，不传。 */
  readonly heading?: boolean;
  /** 账号寄售的一级页面：渲染 h1 与子导航。 */
  readonly account?: boolean;
  /** 页头上方的返回链接；只在渲染 h1 的页面有效。 */
  readonly back?: PageHeaderBack;
  readonly children: (userId: string, canUse: () => boolean) => JSX.Element;
  /** 未登录时替代登录提示的公开内容；缺省时只提示登录。 */
  readonly anonymous?: () => JSX.Element;
}): JSX.Element {
  const session = useContext(PublicSessionResourceContext);
  const owner = useContext(PublicCommandOwnerContext);
  const user = () => {
    const snapshot = session();
    const value = snapshot?.ok === true ? snapshot.value : null;
    return value?.authenticated === true && owner() === value.user_id ? value.user_id : null;
  };
  const identity = createConfirmedIdentity(session, owner);
  const sessionFailed = () => session()?.ok === false;
  const canUse = (userId: string) =>
    user() === userId && currentSessionConfirmation(session) !== null;

  return (
    <section class="ui-page public-consignment-account" aria-label={props.title}>
      <Show when={props.heading === true || props.account === true}>
        <Show when={props.back} fallback={<PageHeader title={props.title} />}>
          {(back) => <PageHeader title={props.title} back={back()} />}
        </Show>
      </Show>
      <Show when={props.account === true}>
        <ConsignmentAccountNav />
      </Show>
      <Show when={sessionFailed()}>
        <PrivateReadError error={{ status: 0, code: "unknown_error" }} retry={session.restart} />
      </Show>
      <Show when={identity() === undefined && !sessionFailed()}>
        <AsyncState kind="loading" title={t("data-loading")} detail="" />
      </Show>
      {/* 没有公开内容时，读取失败不能断言访客未登录，只显示错误。 */}
      <Show when={identity() === null && (!sessionFailed() || props.anonymous !== undefined)}>
        {props.anonymous?.() ?? <LoginPrompt message={t("command-login-required")} />}
      </Show>
      <Show when={identity()} keyed>
        {(userId) => (
          <PublicCommandIdentityContext value={{ userId }}>
            {props.children(userId, () => canUse(userId))}
          </PublicCommandIdentityContext>
        )}
      </Show>
    </section>
  );
}

/** 需要账户会话时的登录引导，登录后回到当前页面。 */
export function LoginPrompt(props: { readonly message: string }): JSX.Element {
  return (
    <AsyncState
      kind="idle"
      title={props.message}
      action={{ label: t("common-login"), href: loginHrefForCurrentLocation() }}
    />
  );
}

/** 预计手续费与到手共用单位和标签；详情传入服务端的估计值。 */
export function FeeQuote(props: { readonly fee: number; readonly net: number }): JSX.Element {
  return (
    <dl class="ui-kv ui-kv--aligned">
      <KvRow term={t("consignment-fee")}>{formatCreditAmount(props.fee)}</KvRow>
      <KvRow term={t("consignment-net")}>{formatCreditAmount(props.net)}</KvRow>
    </dl>
  );
}
