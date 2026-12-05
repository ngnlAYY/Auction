// 测试夹具共用的 Solid 渲染虚拟模块：把点名的源码按生产 Solid 规则编译成 universal 渲染，
// 渲染运行期函数取自夹具指定的模块。每个夹具使用独立命名空间，模块级状态不在夹具间串用；
// 名单外的依赖仍按普通模块加载，与被测代码共享同一模块实例。只在 bun test 里使用。

import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { transform } from "@solidjs/compiler";

/** 一个夹具的渲染虚拟模块设置。 */
export interface SolidRendererOptions {
  /** 虚拟模块命名空间，各夹具互不相同。 */
  readonly namespace: string;
  /** 解析 `sources` 与加载路径的目录，一般是夹具的 `import.meta.dir`。 */
  readonly root: string;
  /** 在命名空间里编译的源码；加载名单外的路径直接失败。 */
  readonly sources: readonly string[];
  /** 提供 universal 渲染运行期函数（createElement、insert 等）的模块绝对路径。 */
  readonly runtime: string;
  /** 改写指向绝对路径 `dependency` 的动态导入，`target` 是已改写的说明符字面量。 */
  readonly dynamicImport?: (dependency: string, target: string) => string;
  /** 加在每个编译产物开头的语句。 */
  readonly prelude?: string;
}

const stripTypes = new Bun.Transpiler({ loader: "ts" });

/** 返回按命名空间加载点名源码的函数；首次加载时才注册插件。 */
export function solidRenderer(options: SolidRendererOptions) {
  const sources = new Set(options.sources.map((path) => resolve(options.root, path)));
  let registered = false;
  return (path: string) => {
    if (!registered) {
      registerPlugin(options, sources);
      registered = true;
    }
    return import(`${options.namespace}:${resolve(options.root, path)}`);
  };
}

function registerPlugin(options: SolidRendererOptions, sources: ReadonlySet<string>): void {
  const { namespace, runtime, dynamicImport, prelude = "" } = options;
  Bun.plugin({
    name: namespace,
    setup(build) {
      build.onResolve({ filter: /.*/u, namespace }, ({ path }) => ({ path, namespace }));
      build.onLoad({ filter: /.*/u, namespace }, ({ path }) => {
        if (!sources.has(path)) throw new Error(`${namespace} 测试未登记源码 ${path}`);
        // 测试不加载样式。
        const source = readFileSync(path, "utf8").replace(/^import "[^"\n]+\.css";$/gmu, "");
        const code = path.endsWith(".tsx")
          ? transform(source, { filename: path, generate: "universal", moduleName: runtime }).code
          : source;
        // 命名空间没有真实父目录：说明符按源码位置解析成绝对路径，名单内的改指命名空间。
        const contents = stripTypes
          .transformSync(code)
          .replace(
            /\bfrom "([^"\n]+)"|\bimport\("([^"\n]+)"\)/gu,
            (_match, staticSpecifier, dynamicSpecifier) => {
              const dependency = Bun.resolveSync(
                staticSpecifier ?? dynamicSpecifier,
                dirname(path),
              );
              const target = JSON.stringify(
                sources.has(dependency) ? `${namespace}:${dependency}` : dependency,
              );
              if (staticSpecifier !== undefined) return `from ${target}`;
              return dynamicImport?.(dependency, target) ?? `import(${target})`;
            },
          );
        return { contents: `${prelude}${contents}`, loader: "js" };
      });
    },
  });
}
