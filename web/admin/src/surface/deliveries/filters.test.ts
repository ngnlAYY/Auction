// 用实际表单提交检查非法时间与未编辑的精确筛选边界。

import { expect, test } from "bun:test";
import { createComponent } from "solid-js";
import { DELIVERY_RENDER, settle, withDeliveryDom, withTestTimezone } from "./delivery-dom-fixture";
import type { DeliveryFiltersDraft } from "./filters";

test("invalid_delivery_time_blocks_submit_and_unedited_prefill_keeps_precision", async () => {
  const { DeliveryFilters } = await DELIVERY_RENDER.filters();
  await withTestTimezone("UTC", () =>
    withDeliveryDom("https://auction.test/deliveries", async (dom, mount) => {
      const applied: DeliveryFiltersDraft[] = [];
      const from = "2026-11-18T09:05:37.500123456+08:00";
      const to = "2026-11-19T01:05:00Z";
      mount(() =>
        createComponent(DeliveryFilters, {
          status: "",
          recipient: "",
          reference: "",
          template: "",
          category: "",
          world: "",
          createdFrom: from,
          createdTo: to,
          onStatusChange: () => {},
          onFiltersChange: (filters) => applied.push(filters),
        }),
      );
      await settle();
      const form = dom.need((node) => node.tag === "form");
      const toInput = dom.byId("delivery-created-to");
      expect(toInput.value).toBe("2026-11-19T01:05");
      toInput.input("2026-11-31T01:05");
      form.submit();
      expect(applied).toEqual([]);
      expect(toInput.getAttribute("aria-invalid")).toBe("true");
      expect(toInput.getAttribute("aria-describedby")).toBe("delivery-created-to-error");
      expect(dom.byId("delivery-created-to-error").getAttribute("role")).toBe("alert");
      const clear = dom.button("清除条件");
      expect(clear.disabled).toBe(false);
      clear.click();
      await settle();
      expect(toInput.value).toBe("");
      expect(dom.byId("delivery-created-from").value).toBe("");
      expect(applied).toHaveLength(1);
      expect(applied[0]).toEqual({
        recipient: "",
        reference: "",
        template: "",
        category: "",
        world: "",
        createdFrom: "",
        createdTo: "",
      });
      toInput.input("2026-11-20T01:05");
      form.submit();
      expect(applied).toHaveLength(2);
      expect(applied[1]).toMatchObject({ createdFrom: "", createdTo: "2026-11-20T01:05:00Z" });
    }),
  );
});

test("clearing_the_last_advanced_field_keeps_the_panel_open", async () => {
  const { DeliveryFilters } = await DELIVERY_RENDER.filters();
  await withDeliveryDom("https://auction.test/deliveries", async (dom, mount) => {
    mount(() =>
      createComponent(DeliveryFilters, {
        status: "",
        recipient: "",
        reference: "",
        template: "",
        category: "",
        world: "",
        createdFrom: "",
        createdTo: "",
        onStatusChange: () => {},
        onFiltersChange: () => {},
      }),
    );
    await settle();
    const details = dom.need((node) => node.tag === "details");
    const template = dom.byId("delivery-template");
    template.input("won");
    await settle();
    expect(details.hasAttribute("open")).toBe(true);
    template.input("");
    await settle();
    expect(details.hasAttribute("open")).toBe(true);
  });
});

test("category_and_world_selects_use_their_own_all_option_labels", async () => {
  const { DeliveryFilters } = await DELIVERY_RENDER.filters();
  await withDeliveryDom("https://auction.test/deliveries", async (dom, mount) => {
    mount(() =>
      createComponent(DeliveryFilters, {
        status: "",
        recipient: "",
        reference: "",
        template: "",
        category: "",
        world: "",
        createdFrom: "",
        createdTo: "",
        onStatusChange: () => {},
        onFiltersChange: () => {},
      }),
    );
    await settle();
    // 类别与世界下拉的默认项不得复用“全部状态”。
    expect(dom.hasExactText("全部类别")).toBe(true);
    expect(dom.hasExactText("全部世界")).toBe(true);
    expect(dom.hasExactText("全部状态")).toBe(true);
  });
});
