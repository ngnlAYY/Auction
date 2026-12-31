// 订单列表加一个模拟其他来源页的订单处置命令，核对命令了结后列表重读。

import { ok } from "@auction/web-shared/result";
import type { JSX } from "@solidjs/web";

import { createCommandReload, usePendingCommands } from "../pending/sources";
import { page as OrdersPage } from "./orders";

export function OrdersWithCommandFixture(): JSX.Element {
  const commands = usePendingCommands(createCommandReload(), () => false);
  return (
    <>
      <button
        type="button"
        onClick={() =>
          commands.submit(
            "order:fixture",
            "处置",
            async () => ok(null),
            () => {},
            () => {},
          )
        }
      >
        了结订单命令
      </button>
      <OrdersPage />
    </>
  );
}
