// 目录呈现的入口链接与分类键归一化。

import { expect, setSystemTime, test } from "bun:test";
import { readFileSync } from "node:fs";
import { SecondTickerContext, useSecondTicker } from "@auction/web-shared/platform/clock";
import {
  cleanupAfterTest,
  overrideContext,
  stubGlobal,
} from "@auction/web-shared/testing/cleanup-fixture";
import { buildBundle } from "@auction/web-shared/ui/i18n/resource";
import { createLocaleSession, LocaleSessionContext } from "@auction/web-shared/ui/i18n/session";
import { createEffect, createRoot, flush } from "solid-js";

const {
  auctionStatusTone,
  catalogCategoryKey,
  historicalBidLogHref,
  historicalFulfillmentHref,
  lotStatusTone,
  useCountdownDisplay,
} = await import("./presentation");

test("historical_entries_preserve_the_current_world_scope：行内入口继承当前世界范围", () => {
  const auctionId = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f1a2b";
  const cases: readonly (readonly [string | null, string | null])[] = [
    [null, null],
    ["main", "main"],
    ["isekai", "isekai"],
  ];
  const entries = [
    ["/bidlog", historicalBidLogHref],
    ["/fulfillment", historicalFulfillmentHref],
  ] as const;
  for (const [expectedPath, hrefFor] of entries) {
    for (const [world, expectedWorld] of cases) {
      const href = hrefFor(auctionId, world);
      const question = href.indexOf("?");
      expect(question).toBeGreaterThanOrEqual(0);
      expect(href.slice(0, question)).toBe(expectedPath);
      const values = new URLSearchParams(href.slice(question + 1));
      expect(values.get("auction")).toBe(auctionId);
      // 缺省表示全部世界，主世界必须显式携带，不能被场次自己的世界改回缺省。
      expect(values.get("world")).toBe(expectedWorld);
    }
  }
});

test("category_keys_accept_public_keys_canonical_names_and_lowercase_names：分类键接受公开键、规范名与小写名", () => {
  for (const value of ["one", "One-Handed", "one-handed"]) {
    expect(catalogCategoryKey(value)).toBe("one");
  }
  expect(catalogCategoryKey("Heavy")).toBe("hea");
  expect(catalogCategoryKey("heavy")).toBe("hea");
  // 其他大小写变体、`all` 与未知分类不归入任何大类。
  for (const value of ["ONE-HANDED", "One-handed", "all", "Unknown", ""]) {
    expect(catalogCategoryKey(value)).toBe("other");
  }
});

test("拍品与场次状态映射到共享徽章语气：进行中为 ok，未知拍品状态失败关闭为 danger", () => {
  expect(lotStatusTone("pending")).toBe("neutral");
  expect(lotStatusTone("live")).toBe("ok");
  expect(lotStatusTone("sold")).toBe("info");
  expect(lotStatusTone("unsold")).toBe("warn");
  expect(lotStatusTone("unexpected")).toBe("danger");
  expect(auctionStatusTone("live")).toBe("ok");
  expect(auctionStatusTone("final")).toBe("ok");
  expect(auctionStatusTone("settled")).toBe("neutral");
});

test("到点后服务端时钟回退时恢复按秒重算", () => {
  let advance = () => {};
  stubGlobal("window", {
    setInterval: (callback: () => void) => {
      advance = callback;
      return 1;
    },
    clearInterval: () => {},
  });
  cleanupAfterTest(() => {
    setSystemTime();
  });
  setSystemTime(new Date("2026-12-02T00:00:00Z"));
  const bundle = buildBundle(
    "en",
    readFileSync(new URL("../../../i18n/en.ftl", import.meta.url), "utf8"),
    "en",
    null,
  );
  if (!bundle.ok) throw new Error("英文译文包未能构建");
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    overrideContext(SecondTickerContext, useSecondTicker());
    overrideContext(LocaleSessionContext, createLocaleSession(bundle.value, "en"));
    const display = useCountdownDisplay(() => "2026-12-01T00:00:00Z");
    createEffect(display, () => {});
    flush();
    expect(display().expired).toBe(true);
    setSystemTime(new Date("2026-11-30T00:00:00Z"));
    advance();
    flush();
    expect(display().expired).toBe(false);
    setSystemTime(new Date("2026-12-02T00:00:00Z"));
    advance();
    flush();
    expect(display().expired).toBe(true);
  });
});
