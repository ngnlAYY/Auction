// Markdown 预览只显示公开正文，文章名称由明确的文档标题提供。

import { expect, test } from "bun:test";
import { loadRenderModule } from "../../solid-render-fixture.test";

import { textParts, withPage } from "../browser-page-fixture.test";
import { createComponent } from "../solid-dom-fixture";

async function loadPreview() {
  const { AdminRulesPreview } = await loadRenderModule<
    Pick<typeof import("./preview"), "AdminRulesPreview">
  >(new URL("./preview.tsx", import.meta.url).pathname, "AdminRulesPreview");
  return AdminRulesPreview;
}

test("document_title_names_the_article_and_only_public_body_is_visible", async () => {
  const AdminRulesPreview = await loadPreview();
  await withPage(
    "/rules",
    () =>
      createComponent(AdminRulesPreview, {
        draft: {
          locale: "en",
          title: "Published document name",
          markdown: "# Removed heading\n\nVisible body",
        },
      }),
    ({ url }) => {
      throw new Error(`预览意外发出了请求 ${url}`);
    },
    ({ document, requests }) => {
      const text = textParts(document.roots);
      expect(text).toContain("Visible body");
      expect(text).not.toContain("Removed heading");
      expect(text).not.toContain("Published document name");
      expect(
        document.querySelectorAll("article").map((article) => article.getAttribute("aria-label")),
      ).toEqual(["Published document name"]);
      expect(requests).toEqual([]);
    },
  );
});

test("indented_quote_continuation_stays_in_one_blockquote", async () => {
  const AdminRulesPreview = await loadPreview();
  await withPage(
    "/rules",
    () =>
      createComponent(AdminRulesPreview, {
        draft: {
          locale: "en",
          title: "Quoted rules",
          markdown: "> First quoted line\n  > Second quoted line\nAfter the quote",
        },
      }),
    ({ url }) => {
      throw new Error(`预览意外发出了请求 ${url}`);
    },
    ({ document }) => {
      // 续行前的空白按 Rust `trim_start` 去掉，两行仍属同一个引用块（软换行显示为空格），非引用行结束引用。
      const quotes = document.querySelectorAll("blockquote");
      expect(quotes.map((quote) => textParts(quote).join(""))).toEqual([
        "First quoted line Second quoted line",
      ]);
      expect(textParts(document.roots)).toContain("After the quote");
    },
  );
});
