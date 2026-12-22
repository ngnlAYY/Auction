// 出价记录与履约进度共用的场次下拉框：世界分组与占位项由此渲染，选择与读取留在页面。

import type { AuctionSummaryResponse } from "@auction/contracts/dto/public/catalog/auction";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import { worldLabel } from "../board/world";
import { INVALID_READ_AUCTION_ERROR_ID } from "./invalid-auction";

export interface RoundOptionGroup {
  readonly world: string;
  readonly auctions: readonly AuctionSummaryResponse[];
}

/** 场次下拉框中的一项；原生选中态跟随查询状态，目录刷新后不会按下标错配到另一场。 */
function RoundOption(props: {
  readonly auction: AuctionSummaryResponse;
  readonly selected: boolean;
  readonly label: (sequence: number) => string;
}): JSX.Element {
  return (
    <option value={props.auction.id} selected={props.selected}>
      {/* 选项只显示期数；场次状态由页面在下拉框旁给出。 */}
      {props.label(props.auction.sequence)}
    </option>
  );
}

export function RoundSelect(props: {
  readonly id: string;
  readonly class: string;
  readonly label: string;
  readonly selectedId: string;
  readonly options: readonly AuctionSummaryResponse[];
  readonly groups: readonly RoundOptionGroup[];
  /** 全部世界时按 `groups` 渲染分组，否则平铺 `options`。 */
  readonly grouped: boolean;
  readonly invalid: boolean;
  readonly optionLabel: (sequence: number) => string;
  readonly onLoad: () => void;
  readonly onChoose: (select: HTMLSelectElement) => void;
}): JSX.Element {
  return (
    <select
      id={props.id}
      class={props.class}
      name="auction"
      autocomplete="off"
      aria-label={props.label}
      aria-invalid={props.invalid ? "true" : undefined}
      aria-describedby={props.invalid ? INVALID_READ_AUCTION_ERROR_ID : undefined}
      value={props.selectedId}
      disabled={props.options.length === 0}
      onFocus={() => props.onLoad()}
      onPointerDown={() => props.onLoad()}
      onChange={(event) => props.onChoose(event.currentTarget)}
    >
      <Show when={props.selectedId === "" && props.options.length > 0}>
        <option value="" disabled selected>
          {t("round-select-placeholder")}
        </option>
      </Show>
      <Show
        when={props.grouped}
        fallback={
          <For each={props.options} keyed={(auction) => auction.id}>
            {(auction) => (
              <RoundOption
                auction={auction()}
                selected={props.selectedId === auction().id}
                label={props.optionLabel}
              />
            )}
          </For>
        }
      >
        <For each={props.groups} keyed={(group) => group.world}>
          {(group) => (
            <optgroup label={worldLabel(group().world)}>
              <For each={group().auctions} keyed={(auction) => auction.id}>
                {(auction) => (
                  <RoundOption
                    auction={auction()}
                    selected={props.selectedId === auction().id}
                    label={props.optionLabel}
                  />
                )}
              </For>
            </optgroup>
          )}
        </For>
      </Show>
    </select>
  );
}
