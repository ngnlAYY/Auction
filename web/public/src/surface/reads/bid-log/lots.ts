// 竞价日志 lot 筛选的草稿、地址栏写回与字段校验；履约进度沿用同一校验口径。

import { sleep } from "@auction/web-shared/platform/timer";
import { type Cell, createCell, nextGeneration } from "@auction/web-shared/reactive/cell";
import { structuralEquals } from "@auction/web-shared/reactive/equality";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskScope, type TaskHandle } from "@auction/web-shared/reactive/tasks";
import { hasControlCharacter, rustTrim, utf8ByteLength } from "@auction/web-shared/text";
import { escapedSingleLineInput } from "@auction/web-shared/ui/validation";
import { createEffect } from "solid-js";

import { usePublicQuerySearch } from "../../pagination/location";
import { currentBrowserSearch, type PublicBoardQuery } from "../../query";
import {
  publicQueryPage,
  readPublicQueryForState,
  updatePublicQueryPairs,
} from "../../query/location";
import { canonicalUuid, NIL_UUID } from "../../uuid";

type LotFilterScope = Pick<PublicBoardQuery, "world" | "invalidWorld" | "auction">;

function sameLotFilterScope(left: LotFilterScope, right: LotFilterScope): boolean {
  return (
    left.world === right.world &&
    structuralEquals(left.invalidWorld, right.invalidWorld) &&
    structuralEquals(left.auction, right.auction)
  );
}

function readLotValues(search: string): string[] {
  return new URLSearchParams(search).getAll("lot");
}

function validLotDraft(value: string): boolean {
  return !hasControlCharacter(value) && validLotFilter(rustTrim(value));
}

/** 出价记录与履约共用草稿；延时写入只属于输入时已应用的世界、场次与 lot 筛选。 */
export function useLotFilterDraft(
  queryState: Cell<PublicBoardQuery>,
  routeName: "BidLog" | "Fulfillment",
  debounceMillis: number,
) {
  const tasks = createTaskScope();
  const search = usePublicQuerySearch();
  const appliedValues = createValueMemo(() => readLotValues(search()));
  const appliedLot = createValueMemo(() => appliedValues()[0] ?? "");
  const duplicate = createValueMemo(() => appliedValues().length > 1);
  const appliedValid = createValueMemo(
    () =>
      !duplicate() &&
      (appliedValues().length === 0 ||
        (rustTrim(appliedLot()) !== "" && validLotDraft(appliedLot()))),
  );
  let appliedScope: LotFilterScope = queryState.peek();
  const draft = createCell(appliedLot());
  const generation = createCell(0);
  const edited = createCell(false);
  const interacted = createCell(false);
  let pendingDebounce: TaskHandle | null = null;
  const selection = createValueMemo(() => {
    const query = queryState();
    return {
      world: query.world,
      invalidWorld: query.invalidWorld,
      auction: query.auction,
      values: appliedValues(),
    };
  });
  const restore = (value: string) => {
    edited.set(false);
    interacted.set(false);
    resetLotDraft(draft, generation, value);
  };
  let previousValues = appliedValues();
  createEffect(selection, (applied) => {
    const scopeChanged = !sameLotFilterScope(applied, appliedScope);
    appliedScope = applied;
    const changed = !structuralEquals(applied.values, previousValues);
    previousValues = applied.values;
    // 换场或换世界必须作废旧输入，即使两边都没有已应用的 lot 筛选。
    // 同范围写回后的值与草稿去空白后相同时，保留用户正在编辑的原文。
    const value = applied.values[0] ?? "";
    if (
      scopeChanged ||
      (changed && rustTrim(draft.peek()) !== value) ||
      applied.values.length > 1
    ) {
      restore(value);
    }
  });
  const draftError = createValueMemo(() => {
    if (!edited()) {
      return duplicate() ? "duplicate" : appliedValid() ? null : "invalid";
    }
    return interacted() && !validLotDraft(draft()) ? "invalid" : null;
  });
  const errorOriginal = createValueMemo(() => {
    const error = draftError();
    if (error === "duplicate") {
      return appliedValues()
        .map((value) => JSON.stringify(value))
        .join(" / ");
    }
    return error === "invalid" ? escapedSingleLineInput(draft()) : null;
  });
  return {
    draft,
    appliedLot,
    appliedValid,
    draftError,
    errorOriginal,
    interacted,
    blur() {
      if (edited.peek()) interacted.set(true);
    },
    input(value: string) {
      pendingDebounce?.cancel();
      pendingDebounce = null;
      if (queryState.peek().invalidWorld !== null) return;
      const lot = rustTrim(value);
      resetLotDraft(draft, generation, value);
      if (!edited.peek()) {
        edited.set(true);
      }
      if (!validLotDraft(value)) {
        return;
      }
      const requested = queryState.peek();
      const rawValues = readLotValues(currentBrowserSearch());
      const requestedGeneration = generation.peek();
      pendingDebounce = tasks.spawn(async (context) => {
        await sleep(debounceMillis, context.signal);
        if (
          !context.alive() ||
          generation.peek() !== requestedGeneration ||
          publicQueryPage(queryState) !== routeName
        ) {
          return;
        }
        // 地址可能先于查询状态更新；旧草稿不能覆盖另一世界、场次或已应用的 lot。
        const current = readPublicQueryForState(queryState);
        if (
          sameLotFilterScope(requested, current) &&
          current.invalidWorld === null &&
          structuralEquals(rawValues, readLotValues(currentBrowserSearch())) &&
          !applyLotFilter(
            queryState,
            lot,
            rawValues.length > 0 && (rawValues.length > 1 || rawValues[0] !== lot),
          )
        ) {
          restore(rawValues[0] ?? "");
        }
      });
    },
    clear() {
      pendingDebounce?.cancel();
      pendingDebounce = null;
      // 清除与普通输入共用 URL 提交点；失败时恢复未被改写的已应用值。
      const values = readLotValues(currentBrowserSearch());
      const written =
        publicQueryPage(queryState) === routeName &&
        readPublicQueryForState(queryState).invalidWorld === null &&
        applyLotFilter(queryState, "", values.length > 0);
      restore(written ? "" : (values[0] ?? ""));
    },
  };
}

/** 去空白后的 lot 筛选能否被公开竞价日志接口接受：空（不筛选）、不超过 32 个 ASCII 字母数字
 * 的编号，或规范小写连字符形式的非 nil UUID。口径与服务端一致，其余取值只会得到 400；
 * 履约进度接口沿用同一口径。 */
export function validLotFilter(value: string): boolean {
  if (utf8ByteLength(value) <= 32 && /^[A-Za-z0-9]*$/u.test(value)) {
    return true;
  }
  const canonical = canonicalUuid(value);
  return canonical !== null && canonical !== NIL_UUID && canonical === value;
}

/** 把输入草稿换成新值，并作废在途的防抖写入。 */
export function resetLotDraft(draft: Cell<string>, generation: Cell<number>, value: string): void {
  const next = nextGeneration(generation.peek());
  generation.set(next);
  draft.set(value);
}

/** 把合法的 lot 筛选写入地址栏（无历史记录）并回到第一页，写入成功后才提交已应用状态；
 * 失败时保留原状态，之后输入同一值仍会重试。筛选未变时不改动，保留当前页码。 */
export function applyLotFilter(
  queryState: Cell<PublicBoardQuery>,
  lot: string,
  force = false,
): boolean {
  const nextLot = lot !== "" ? lot : null;
  if (!force && queryState.peek().bidLogLot === nextLot) {
    return true;
  }
  const keys =
    publicQueryPage(queryState) === "BidLog" ? ["lot", "page", "bidlog_page"] : ["lot", "page"];
  return updatePublicQueryPairs(
    queryState,
    keys,
    nextLot === null ? [] : [["lot", nextLot]],
    "replace",
  );
}
