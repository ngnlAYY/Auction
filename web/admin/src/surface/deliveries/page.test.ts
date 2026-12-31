// 队列写入后的重读、人工对账的发送条件与较早未决命令的裁定。

import { expect, test } from "bun:test";
import { envelope } from "@auction/web-shared/testing/envelope-fixture";
import { jsonObjectAt, setAt, valueAt } from "../../api/api-request-fixture";
import { adminFixtureText } from "../../api/contract-text-fixture";
import { parseFixture } from "../../api/delivery/delivery-fixture";
import { DELIVERY_RENDER, settle, withDeliveryDom } from "./delivery-dom-fixture";
import {
  bodyOf,
  businessRequests,
  DELIVERY_ID,
  DETAIL_GET,
  detailFixtureWire,
  jsonReply,
  withHttp,
} from "./delivery-http-fixture";
import { firstOf } from "./sent-proof/sent-proof-fixture";

const LIST = "/api/v1/admin/deliveries?page=1&page_size=50&include=settlement_returns";
const RETRY = `/api/v1/admin/deliveries/${DELIVERY_ID}/retry`;
const RECONCILE = `/api/v1/admin/deliveries/${DELIVERY_ID}/reconcile`;

test("queue_rereads_on_stale_or_renamed_and_retains_an_earlier_unknown_retry", async () => {
  const { page } = await DELIVERY_RENDER.queue();
  for (const rejection of ["stale_delivery_state", "delivery_recipient_renamed"]) {
    let attempts = 0;
    const detail = detailFixtureWire();
    setAt(detail, "/data/detail/delivery/status", "failed");
    setAt(detail, "/data/detail/evidence", []);
    setAt(detail, "/data/actions/retry_failed", { state: "eligible" });
    const list = parseFixture(adminFixtureText("deliveries"));
    setAt(list, "/data/deliveries/0/id", DELIVERY_ID);
    await withHttp(
      (request) => {
        if (request.path === LIST) return jsonReply(list);
        if (request.path === DETAIL_GET) return jsonReply(detail);
        if (request.path !== RETRY) throw new Error(`未预期的请求 ${request.path}`);
        if (attempts++ === 0) return Promise.reject(new Error("模拟写入后断开"));
        return jsonReply(
          { code: rejection, message: "队列已变化", data: null, request_id: null },
          409,
        );
      },
      (requests) =>
        withDeliveryDom("https://auction.test/deliveries?page_size=50", async (dom, mount) => {
          mount(page);
          await settle();
          dom.button("查看处置").click();
          await settle();
          expect(dom.button("确认").disabled).toBe(false);
          dom.button("确认").click();
          await settle();
          const beforeRetry = [`GET ${LIST}`, `GET ${DETAIL_GET}`, `POST ${RETRY}`];
          expect(businessRequests(requests)).toEqual(beforeRetry);
          expect(dom.button("原样重试").disabled).toBe(false);
          dom.button("原样重试").click();
          await settle();
          expect(businessRequests(requests)).toEqual([
            ...beforeRetry,
            `POST ${RETRY}`,
            `GET ${LIST}`,
          ]);
          const writes = requests.filter(({ path }) => path === RETRY);
          expect(bodyOf(firstOf(writes))).toEqual({
            command_id: expect.any(String),
            expected_fencing_version: 4,
          });
          expect(writes[1]).toEqual(writes[0]);
          expect(dom.button("原样重试").disabled).toBe(false);
        }),
    );
  }
});

test("id_column_sorts_by_the_displayed_number_instead_of_the_delivery_uuid", async () => {
  const { page } = await DELIVERY_RENDER.queue();
  const list = parseFixture(adminFixtureText("deliveries"));
  // 首行的 UUID 较大而编号较小：按 UUID 或按文本比较都会得到相反顺序。
  setAt(list, "/data/deliveries/0/origin_id", "mail-9");
  setAt(list, "/data/deliveries/1/origin_id", "mail-10");
  const nine = `/deliveries/${valueAt(list, "/data/deliveries/0/id")}`;
  const ten = `/deliveries/${valueAt(list, "/data/deliveries/1/id")}`;
  expect(nine > ten).toBe(true);
  for (const [query, expected] of [
    ["sort=id", [nine, ten]],
    ["sort=id&dir=desc", [ten, nine]],
  ] as const) {
    await withHttp(
      (request) => {
        if (request.path !== LIST) throw new Error(`未预期的请求 ${request.path}`);
        return jsonReply(list);
      },
      () =>
        withDeliveryDom(
          `https://auction.test/deliveries?page_size=50&${query}`,
          async (dom, mount) => {
            mount(page);
            await settle();
            const links = dom.root
              .querySelectorAll("a")
              .map((link) => link.getAttribute("href"))
              .filter((href) => href?.startsWith("/deliveries/") === true);
            expect(links).toEqual([...expected]);
          },
        ),
    );
  }
});

test("manual_reconcile_sends_nothing_until_fields_are_complete_and_replays_the_frozen_body", async () => {
  // 不变量：人工对账只在字段齐全时发出；发出的正文冻结当前 fence 与去空白后的外部引用，
  // 结果未知只能用同一 command_id 原样重放。
  const { page } = await DELIVERY_RENDER.queue();
  const detail = detailFixtureWire();
  setAt(detail, "/data/actions/reconcile_succeeded", { state: "eligible" });
  setAt(detail, "/data/actions/reconcile_failed", { state: "eligible" });
  const list = parseFixture(adminFixtureText("deliveries"));
  setAt(list, "/data/deliveries/0/id", DELIVERY_ID);
  setAt(list, "/data/deliveries/0/status", "manual_reconcile");
  const settled = {
    ...jsonObjectAt(detail, "/data/detail/delivery"),
    status: "succeeded",
    fencing_version: 5,
    external_reference: "MM-42",
    failure_code: null,
  };
  let attempts = 0;
  await withHttp(
    (request) => {
      if (request.path === LIST) return jsonReply(list);
      if (request.path === DETAIL_GET) return jsonReply(detail);
      if (request.path !== RECONCILE) throw new Error(`未预期的请求 ${request.path}`);
      if (attempts++ === 0) return Promise.reject(new Error("模拟写入后断开"));
      return jsonReply(envelope({ delivery: settled }, "ok", "已对账"));
    },
    (requests) =>
      withDeliveryDom("https://auction.test/deliveries?page_size=50", async (dom, mount) => {
        mount(page);
        await settle();
        dom.button("查看处置").click();
        await settle();
        // 服务端阻断的重新排队不进入下拉，只列出阻断原因。
        expect(dom.find((node) => node.tag === "option" && node.value === "retry")).toBeNull();
        const form = dom.need(
          (node) => node.tag === "form" && node.matches(".admin-delivery-reconcile"),
        );
        dom.byId("delivery-reconcile-action").change("failed");
        form.submit();
        dom.byId("delivery-reconcile-action").change("succeeded");
        // 全空白须被浏览器的原生校验拦下并提示，否则点击提交没有任何反应。
        const pattern = dom.byId("delivery-external-reference").getAttribute("pattern");
        const nativePattern = new RegExp(`^(?:${pattern})$`, "v");
        expect(nativePattern.test("   ")).toBe(false);
        expect(nativePattern.test("  MM-42  ")).toBe(true);
        dom.byId("delivery-external-reference").input("   ");
        form.submit();
        await settle();
        expect(businessRequests(requests)).toEqual([`GET ${LIST}`, `GET ${DETAIL_GET}`]);

        dom.byId("delivery-external-reference").input("  MM-42  ");
        form.submit();
        await settle();
        dom.button("原样重试").click();
        await settle();
        const writes = requests.filter(({ path }) => path === RECONCILE);
        expect(writes).toHaveLength(2);
        expect(bodyOf(firstOf(writes))).toEqual({
          command_id: expect.any(String),
          expected_fencing_version: 4,
          action: "succeeded",
          external_reference: "MM-42",
        });
        expect(writes[1]).toEqual(writes[0]);
        expect(dom.hasExactText("人工对账已完成。")).toBe(true);
      }),
  );
});
