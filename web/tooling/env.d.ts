// 测试运行期可选全局构建常量声明；生产构建改由入口 HTML 的 <meta> 标签注入。

declare global {
  /** 测试环境注入的页面构建号；生产环境从 meta[name="auction-build-id"] 读取。 */
  var __AUCTION_BUILD_ID__: string | undefined;

  /** 测试环境注入的工作区版本；生产环境从 meta[name="auction-package-version"] 读取。 */
  var __AUCTION_PACKAGE_VERSION__: string | undefined;
}

export {};
