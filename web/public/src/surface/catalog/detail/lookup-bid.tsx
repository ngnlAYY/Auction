// “我的”页查看抽屉的出价接入：没有目录行，因此由这里补上行与操作栏的角色。
// 出价资格仍只由 `LiveCatalogActions` 判定（无头挂载，只写抽屉的出价投影），命令经
// `CatalogCommandScope` 的同一个弹窗提交，抽屉本身不重算资格、不创建 `command_id`。

import type { CurrentAuctionItemResponse } from "@auction/contracts/dto/public/catalog/auction";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import type { JSX } from "@solidjs/web";
import { createComponent, createEffect, Show, untrack, useContext } from "solid-js";

import type { CatalogRow } from "../../../api/model";
import { fetchHistoricalAuction, refetchKnownAuction } from "../../../api/queries/current";
import { PublicSessionResourceContext, PublicSessionView } from "../..";
import { PublicRefreshGenerationContext } from "../../board/refresh";
import { CompetitionCommandsContext } from "../../commands/host";
import { CatalogProxyScope, LiveCatalogActions } from "../actions";
import { CatalogCommandScope } from "../command-scope";
import type { DetailWorld } from ".";
import { CatalogDetailDialogContext } from ".";
import { CatalogDetailDrawer } from "./drawer";
import { useCatalogDetailEntry } from "./entry";
import type { PrefetchedLookupAuction } from "./lookup";

/** 带出价入口的只读查看抽屉。`row` 随详情读取实时更新；进行中的拍品先读取所在场次
 * （世界、是否开放出价、代理默认模式），读取失败时不提供入口（失败关闭）。 */
export function LookupBiddingDrawer(props: {
  readonly userId: string;
  readonly auctionId: string;
  readonly row: CatalogRow;
  readonly world: DetailWorld;
  readonly initialAuction?: PrefetchedLookupAuction | null;
  readonly onClose: () => void;
}): JSX.Element {
  const refreshGeneration = useContext(PublicRefreshGenerationContext);
  const competition = useContext(CompetitionCommandsContext);
  const live = createValueMemo(() => props.row.status === "live");
  const pending = createValueMemo(
    () => (competition?.current()?.command(props.row.lotId) ?? null) !== null,
  );
  // 进行中的拍品需要场次上下文判定出价资格；已结束但仍有未结命令的拍品也需要，恢复入口
  // 的复查与重发要用到所在世界与场次。其余结束后的拍品不发读取，与目录里已结束的行一致。
  const needsAuction = createValueMemo(() => lookupNeedsAuction(live(), pending()));
  // 首次读取后已知所在世界，之后的刷新只读该世界的当前场次，不再重读 lots 与全部世界。
  let known: CurrentAuctionItemResponse | null = null;
  const auctionRead = createTaskResource(
    () => (needsAuction() ? { auctionId: props.auctionId, refresh: refreshGeneration() } : null),
    async (dependencies, context) => {
      if (dependencies === null) return null;
      const prefetched = props.initialAuction;
      if (
        known === null &&
        prefetched != null &&
        prefetched.auctionId === dependencies.auctionId &&
        prefetched.refreshGeneration === dependencies.refresh
      ) {
        if (prefetched.read.ok) known = prefetched.read.value;
        return prefetched.read;
      }
      const read =
        known === null || known.id !== dependencies.auctionId
          ? await fetchHistoricalAuction(dependencies.auctionId, context.signal)
          : await refetchKnownAuction(known, context.signal);
      if (!context.alive()) return null;
      if (read.ok) known = read.value;
      return read;
    },
  );
  const auction = createValueMemo(() => {
    const read = auctionRead();
    return read?.ok === true ? read.value : null;
  });
  // 首次场次读取完成前不展示抽屉，避免出价入口在打开后才出现而整块重排。
  const ready = createValueMemo(() => !needsAuction() || auctionRead() !== undefined);
  return (
    <CatalogCommandScope
      userId={props.userId}
      auction={auction()}
      auctionInvalid={false}
      followsPageQuery={false}
    >
      <CatalogProxyScope auctionId={props.auctionId}>
        <LookupBidProjection row={props.row} auction={auction()} ready={ready()} />
        <LookupDrawer auctionId={props.auctionId} world={props.world} onClose={props.onClose} />
      </CatalogProxyScope>
    </CatalogCommandScope>
  );
}

/** 是否需要读取所在场次：进行中的拍品，或已结束但仍有未结命令（恢复入口要用场次）的拍品。 */
export function lookupNeedsAuction(live: boolean, hasPendingCommand: boolean): boolean {
  return live || hasPendingCommand;
}

/** 写入抽屉快照与出价投影：与目录行相同，行快照由 `useCatalogDetailEntry` 维护，出价资格由
 * 无头的 `LiveCatalogActions` 写入。 */
export function LookupBidProjection(props: {
  readonly row: CatalogRow;
  readonly auction: CurrentAuctionItemResponse | null;
  readonly ready: boolean;
}): JSX.Element {
  const session = useContext(PublicSessionResourceContext);
  const sessionView = createValueMemo(() => PublicSessionView.fromSnapshot(session()));
  const entry = useCatalogDetailEntry(
    () => props.row,
    () => false,
  );
  let opened = false;
  createEffect(
    () => props.ready,
    (ready) => {
      if (ready && !opened) {
        opened = true;
        untrack(() => entry.open());
      }
    },
  );
  // 与目录一致：只有竞价展示期内仍在竞价的拍品才挂出价资格判定。
  const biddable = createValueMemo(() =>
    props.row.status === "live" && props.auction?.presentation_mode === "live"
      ? props.auction
      : null,
  );
  const leading = createValueMemo(() => {
    const viewer = sessionView().viewerPlayerId;
    return viewer !== null && props.row.leaderName !== null && viewer === props.row.leaderName;
  });
  // 以 createComponent 书写而非 JSX：测试运行时把 JSX 求值为 null，出价投影需要在测试里真实挂载。
  // 场次字段在不可出价时都取失败关闭的值；`Show` 保证只有可出价时才挂载。
  return createComponent(Show<boolean>, {
    get when() {
      return biddable() !== null;
    },
    get children() {
      return createComponent(LiveCatalogActions, {
        headless: true,
        get lotId() {
          return props.row.lotId;
        },
        get lotCode() {
          return props.row.code;
        },
        get lotName() {
          return props.row.name;
        },
        get canBid() {
          return biddable()?.bidding_open === true;
        },
        get currentPrice() {
          return props.row.currentPrice;
        },
        get nextBid() {
          return props.row.nextBid;
        },
        get lotStatus() {
          return props.row.status;
        },
        get allowSlow() {
          return biddable()?.status === "live";
        },
        get proxyDefaultMode() {
          return biddable()?.proxy_default_mode ?? null;
        },
        get sessionReady() {
          return sessionView().ready;
        },
        get authenticated() {
          return sessionView().authenticated;
        },
        get leading() {
          return leading();
        },
        detailBid: entry.bid,
      });
    },
  });
}

/** 抽屉只渲染作用域里的展示快照，由 `LookupBidProjection` 打开并持续更新。 */
function LookupDrawer(props: {
  readonly auctionId: string;
  readonly world: DetailWorld;
  readonly onClose: () => void;
}): JSX.Element {
  const detail = useContext(CatalogDetailDialogContext);
  return (
    <Show when={detail()}>
      {(input) => (
        <CatalogDetailDrawer
          auctionId={props.auctionId}
          input={input()}
          world={props.world}
          onClose={props.onClose}
        />
      )}
    </Show>
  );
}
