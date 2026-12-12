// Admin 浏览器应用入口：安装错误钩子、按固定顺序加载样式并挂载根组件。

import "../../shared/style/base.css";
import "../../shared/style/controls.css";
import "../../shared/style/layout.css";
import "../../shared/style/data-display.css";
import "../../shared/style/feedback.css";
import "../assets/admin.css";
import "../assets/consignment.css";
import "../assets/desktop.css";
import "../assets/mobile.css";
import "../../shared/style/console.css";
// 让构建产出带指纹的站点图标，由后端从 /favicon.ico 映射到该文件。
import "../../shared/assets/favicon.svg?url";

import { installErrorHook } from "@auction/web-shared/ui/bootstrap";

import { run } from "./surface";

// 在挂载应用前安装全局错误兜底：未捕获异常与拒绝后向用户展示静态错误横幅。
installErrorHook();
run();
