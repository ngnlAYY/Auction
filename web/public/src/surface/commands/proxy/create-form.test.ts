// 代理新建表单经实际外壳与竞价弹窗提交前的金额校验与确认态退回。

import { expect, test } from "bun:test";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import {
  dispatch,
  hasClass,
  LOT_ID,
  mountCompetition,
  openBid,
  renderedText,
  waitFor,
} from "../competition-fixture.test";

test("代理上限非法或低于最低价时就地提示；确认态的返回与关闭只退回编辑，不发请求", async () => {
  // 不变量：代理上限在冻结前按金额格式与最低价失败关闭；确认态只能经二次确认发送。
  const page = await mountCompetition();
  try {
    await openBid(page);
    dispatch(
      page.need(
        (element) => element.tag === "button" && renderedText(element) === t("bid-tab-proxy"),
      ),
      "Click",
    );
    const maximumId = `public-proxy-maximum-${LOT_ID}`;
    const maximum = () => page.find((element) => element.attributes.id === maximumId);
    await waitFor(() => maximum() !== null);
    const form = page.need(
      (element) => element.tag === "form",
      page.need(
        (element) => element.tag === "section" && hasClass(element, "public-auction-bid-form"),
      ),
    );
    const alert = () => page.find((element) => element.attributes.id === "public-proxy-error");
    const enter = (value: string) => {
      const input = page.need((element) => element.attributes.id === maximumId);
      Object.assign(input, { value });
      dispatch(input, "Input");
      return input;
    };
    for (const [value, message] of [
      ["abc", t("proxy-invalid-amount")],
      ["1", t("proxy-below-minimum", { price: formatCreditAmount(2000) })],
    ] as const) {
      const input = enter(value);
      dispatch(form, "Submit");
      expect(renderedText(alert())).toBe(message);
      expect(input.attributes["aria-invalid"]).toBe("true");
    }
    enter("2");
    expect(alert()).toBeNull();

    const button = (key: string) =>
      page.need((element) => element.tag === "button" && renderedText(element) === t(key));
    dispatch(form, "Submit");
    expect(maximum()).toBeNull();
    dispatch(button("proxy-confirm-back"), "Click");
    expect(maximum()).not.toBeNull();
    dispatch(form, "Submit");
    dispatch(
      page.need((element) => hasClass(element, "ui-dialog__close")),
      "Click",
    );
    expect(maximum()).not.toBeNull();
    expect(page.commands).toHaveLength(0);
  } finally {
    page.dispose();
  }
});
