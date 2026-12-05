// 排期用例在 UTC 下固定本地时间语义。

/** 在一个用例内固定 Bun 的本地时区，结束时恢复开始前的环境。 */
export async function withUtc<T>(run: () => T | Promise<T>): Promise<T> {
  const previous = process.env.TZ;
  try {
    process.env.TZ = "UTC";
    return await run();
  } finally {
    if (previous === undefined) {
      delete process.env.TZ;
    } else {
      process.env.TZ = previous;
    }
  }
}
