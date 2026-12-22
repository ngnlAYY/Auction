// 实时 WebSocket 控制帧：建连首帧的服务端构建号。
// 与业务事件共用严格 JSON 边界，但形状独立：只接受 `{"type":"hello","build":"<构建号>"}`，
// 另允许且只允许一个可选字符串字段 `independent_build`（独立入口 Solid 的构建号）；
// 任何其他多余、缺失或非法值都返回 null，由事件解码路径按未知帧处理。

import { parseJson } from "@auction/web-shared/net/wire";
import { buildIdIsValid } from "@auction/web-shared/ui/bootstrap";
import { buildReportedToSolid } from "@auction/web-shared/ui/build-notice";

import { anyValue, matchesShape, object, string } from "./index";

function isBuildId(value: unknown): boolean {
  return typeof value === "string" && buildIdIsValid(value);
}

/**
 * 解析构建号首帧，返回 Solid 页面应比较的构建号：有 `independent_build` 时取它，
 * 否则取 `build`（与原行为一致）。返回非 null 时调用方只更新过期提示，不进入事件序列。
 */
export function decodeBuildHello(message: string): string | null {
  // 本函数对每个文本帧都会被调用，但 hello 只在建连首帧出现：先用最便宜的子串检查排除业务帧，
  // 避免为整条实时事件再付一次严格 JSON 解析。服务端由 serde 序列化，类型值原样是 `"hello"`。
  if (!message.includes('"hello"')) {
    return null;
  }
  const parsed = parseJson(message);
  if (!parsed.ok) {
    return null;
  }
  const decoded = object(parsed.value);
  if (decoded === null) {
    return null;
  }
  if (
    !matchesShape(
      decoded,
      { type: anyValue, build: isBuildId },
      { independent_build: isBuildId },
    ) ||
    string(decoded.type) !== "hello"
  ) {
    return null;
  }
  const build = string(decoded.build);
  if (build === null) {
    return null;
  }
  const independent = string(decoded.independent_build);
  return independent === null ? build : buildReportedToSolid(build, independent);
}
