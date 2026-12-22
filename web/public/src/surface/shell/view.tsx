// 外壳的展示树：只读取外壳传入的状态与回调，不建立资源或业务副作用。

import { focusElementById } from "@auction/web-shared/platform/a11y";
import { ThemePicker } from "@auction/web-shared/platform/theme";
import type { Cell, MutableState } from "@auction/web-shared/reactive/cell";
import { Link, type RouteMatch, RouteOutlet } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Banner } from "@auction/web-shared/ui/components/banner";
import { LanguagePicker, t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { PublicRealtimeOwner, type PublicRealtimeTarget } from "../board/realtime";
import { CompetitionNotices } from "../commands/notice";
import { ConsoleCountdown, ConsoleSidebar } from "../presentation/console";
import { Navigation } from "../presentation/mobile";
import type { LiveConnectionState } from "../query";
import { PUBLIC_LOCALE_CATALOG } from "../router/locale-catalog";
import { NotFoundPage, PUBLIC_PAGES } from "../router/route";
import { logoutErrorMessage, SessionMenu } from "../session";

/** 外壳向展示树提供的状态及交互入口。 */
export interface PublicShellViewProps {
  readonly navigationOpen: Cell<boolean>;
  readonly sidebarCollapsed: Cell<boolean>;
  readonly manualRefreshBusy: Cell<boolean>;
  readonly manualRefreshError: Cell<boolean>;
  readonly logoutError: Cell<string | null>;
  readonly sessionUnavailable: () => boolean;
  readonly sessionEndedElsewhere: Cell<boolean>;
  readonly contentLoading: Cell<ReadonlySet<number>>;
  readonly refreshGeneration: Cell<number>;
  readonly auctionAfter: MutableState<readonly [string, number] | null>;
  readonly realtimeState: Cell<LiveConnectionState>;
  readonly currentRoute: () => RouteMatch;
  readonly auctionHomeHref: () => string;
  readonly scopedHref: (path: string) => string;
  readonly auctionHomeNeedsQueryReset: () => boolean;
  readonly connectionClass: () => string;
  readonly connectionStateName: () => string;
  readonly connectionMessage: () => string;
  readonly tickerTitle: () => string;
  readonly tickerStatus: () => string;
  readonly tickerWorld: () => string;
  readonly tickerCountdown: () => {
    readonly label: string;
    readonly targetAt: string;
    readonly expiredLabel: string;
  } | null;
  readonly realtimeUserId: () => string | null;
  readonly realtimeTarget: () => PublicRealtimeTarget;
  readonly pageLoadFailure: () => RouteMatch | null;
  readonly onRouteLoadFailure: () => void;
  readonly onReloadFailedPage: (route: RouteMatch) => void;
  readonly onToggleNavigation: () => void;
  readonly onCloseNavigation: () => void;
  readonly onHome: () => void;
  readonly onManualRefresh: () => void;
  readonly onToggleSidebar: () => void;
}

/** 保持导航与竞价提示区常驻，在正文显示当前页面或局部错误。 */
export function PublicShellView(props: PublicShellViewProps): JSX.Element {
  return (
    <div
      class={
        props.sidebarCollapsed()
          ? "public-shell public-console is-sidebar-collapsed"
          : "public-shell public-console"
      }
    >
      <PublicRealtimeOwner
        userId={props.realtimeUserId()}
        target={props.realtimeTarget()}
        refreshGeneration={props.refreshGeneration}
        auctionAfter={props.auctionAfter}
        realtimeState={props.realtimeState}
      />
      <a class="console-skip" href="#public-content">
        {t("skip")}
      </a>
      <header class="console-ticker">
        <div class="console-ticker__left">
          <Navigation
            auctionHomeHref={props.auctionHomeHref()}
            currentRoute={props.currentRoute()}
            scopedHref={props.scopedHref}
            resetHomeQuery={props.auctionHomeNeedsQueryReset()}
            open={props.navigationOpen()}
            onToggle={props.onToggleNavigation}
            onClose={props.onCloseNavigation}
            onHome={props.onHome}
          />
          <span class="console-ticker__brand">{t("app-title")}</span>
          <span class="console-ticker__sep" aria-hidden="true" />
          <div class="console-ticker__context">
            <Show
              when={props.contentLoading().size > 0}
              fallback={
                <>
                  <Show when={props.tickerStatus() !== ""}>
                    <span class="console-ticker__live">{props.tickerStatus()}</span>
                    <span class="console-ticker__sep" aria-hidden="true" />
                  </Show>
                  <span class="console-ticker__auction">{props.tickerTitle()}</span>
                  {/* 整段写成一个文本节点：拆成“ / ”与世界名两个节点后，字形排布会差约 0.016px。 */}
                  <span class="console-ticker__world">{` / ${props.tickerWorld()}`}</span>
                  <Show when={props.tickerCountdown()}>
                    {(countdown) => (
                      <>
                        <span class="console-ticker__sep" aria-hidden="true" />
                        <span class="console-ticker__label">{countdown().label}</span>
                        <ConsoleCountdown
                          targetAt={countdown().targetAt}
                          expiredLabel={countdown().expiredLabel}
                        />
                      </>
                    )}
                  </Show>
                </>
              }
            >
              <span
                class="console-ticker__loading"
                role="status"
                aria-busy="true"
                aria-label={t("data-loading")}
              >
                <span class="console-ticker__spinner" aria-hidden="true">
                  ↻
                </span>
                {t("common-loading")}
              </span>
            </Show>
          </div>
        </div>
        <div class="console-ticker__right">
          <div class="public-shell__connection">
            <span
              class={["console-status", props.connectionClass()]}
              data-state={props.connectionStateName()}
              role="status"
              title={props.connectionMessage()}
            >
              <span class="console-status__label">{props.connectionMessage()}</span>
            </span>
            <button
              class="console-ticker__action public-connection-refresh"
              type="button"
              disabled={props.manualRefreshBusy()}
              aria-busy={props.manualRefreshBusy() ? "true" : "false"}
              title={t("realtime-refresh")}
              aria-label={t("realtime-refresh")}
              onClick={props.onManualRefresh}
            >
              <span
                class={props.manualRefreshBusy() ? "public-connection-refresh__spinner" : ""}
                aria-hidden="true"
              >
                ↻
              </span>
            </button>
            <Show when={props.manualRefreshError()}>
              <span class="ui-field-message ui-field-message--error" role="alert">
                {t("data-error")}
              </span>
            </Show>
          </div>
          <span class="console-ticker__sep" aria-hidden="true" />
          <div class="public-shell__preferences">
            <LanguagePicker label={t("language-label")} catalog={PUBLIC_LOCALE_CATALOG} />
            <ThemePicker
              label={t("theme-label")}
              darkLabel={t("theme-dark")}
              lightLabel={t("theme-light")}
            />
          </div>
          <span class="console-ticker__sep" aria-hidden="true" />
          <div class="console-ticker__session">
            <SessionMenu scopedHref={props.scopedHref} logoutError={props.logoutError} />
          </div>
        </div>
      </header>
      {/* 被顶下线是需要用户处理的警告：页面级横幅，关闭键触控 44px；关闭时焦点交还正文。 */}
      <Show when={props.sessionEndedElsewhere()}>
        <Banner
          tone="warning"
          dismissLabel={t("catalog-close")}
          onDismiss={() => {
            if (document.activeElement?.closest(".ui-banner") != null) {
              focusElementById("public-content");
            }
            props.sessionEndedElsewhere.set(false);
          }}
          actions={
            <Link
              class="ui-button ui-button--sm public-shell__session-ended-login"
              href={props.scopedHref("/login")}
            >
              {t("session-ended-relogin")}
            </Link>
          }
        >
          {t("session-ended-elsewhere")}
        </Banner>
      </Show>
      {/* 退出失败的说明较长，放在顶栏内会挤掉场次信息并被截断；会话身份变化时由账号菜单清空。 */}
      <Show when={props.logoutError()}>
        {(error) => (
          <Banner
            tone="danger"
            dismissLabel={t("catalog-close")}
            onDismiss={() => {
              if (document.activeElement?.closest(".ui-banner") != null) {
                focusElementById("public-content");
              }
              props.logoutError.set(null);
            }}
          >
            {logoutErrorMessage(error())}
          </Banner>
        )}
      </Show>
      {/* 断网或 5xx 时退出失败后的复核通常也会失败；说明同样放在顶栏之外，重试入口留在顶栏会话区。 */}
      <Show when={props.sessionUnavailable()}>
        <Banner tone="danger">{t("session-error")}</Banner>
      </Show>
      <div class="console-body">
        <ConsoleSidebar
          currentRoute={props.currentRoute()}
          scopedHref={props.scopedHref}
          collapsed={props.sidebarCollapsed()}
          onToggle={props.onToggleSidebar}
          onNavigate={props.onCloseNavigation}
        />
        <main id="public-content" class="console-main" tabindex="-1">
          <CompetitionNotices />
          <Show when={props.pageLoadFailure()} keyed>
            {(route) => (
              <AsyncState
                kind="error"
                title={t("page-load-failed")}
                retry={{
                  label: t("stale-build-refresh"),
                  onRetry: () => props.onReloadFailedPage(route),
                }}
              />
            )}
          </Show>
          <RouteOutlet
            pages={PUBLIC_PAGES}
            notFound={<NotFoundPage />}
            onLoadError={props.onRouteLoadFailure}
          />
        </main>
      </div>
    </div>
  );
}
