// Public 浏览器入口：安装错误钩子、按固定顺序加载样式并挂载根组件。

import "../../shared/style/base.css";
import "../../shared/style/controls.css";
import "../../shared/style/layout.css";
import "../../shared/style/data-display.css";
import "../../shared/style/feedback.css";
import "../assets/public.css";
import "../assets/desktop.css";
import "../assets/mobile.css";
import "../../shared/style/console.css";
// 只为让构建产出站点图标；入口 HTML 的 /favicon.ico 由后端映射到这个带指纹的文件。
import "../../shared/assets/favicon.svg?url";
// 手机样式，排在共用样式之后。
import "./styles/mobile-topbar.css";
import "./styles/round-pages.css";
import "./styles/history-toolbar.css";
import "./styles/mobile-catalog-filters.css";
import "./styles/settings-page.css";
import "./styles/world-tabs.css";

import { installErrorHook } from "@auction/web-shared/ui/bootstrap";
import { render } from "@solidjs/web";

import { App } from "./surface/router";

installErrorHook();

const root = document.getElementById("main");
if (root === null) {
  throw new Error("Public 入口缺少 #main 挂载点");
}
render(() => <App />, root);
