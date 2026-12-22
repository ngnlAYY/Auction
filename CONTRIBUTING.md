# 参与开发

协作规范的唯一来源是[AGENTS.md](AGENTS.md)：模块职责、领域不变量、配置与迁移规则、文档维护都在那里。本页只给出最短上手路径。

1. 按[docs/development.md](docs/development.md)准备工具链与本地 PostgreSQL。
2. 修改前阅读相关模块的 README 与[docs/architecture.md](docs/architecture.md)，确认改动所属的 owner。
3. 提交前运行：

   ```bash
   mise run web-prepare       # 安装 web/ 依赖（verify 与页面构建前执行）
   mise run verify            # 默认静态验证
   mise run test              # 行为变更：纯逻辑、单元与本地替身
   ```

   其他测试与发布入口见[docs/development.md#常用命令](docs/development.md#常用命令)与[docs/development.md#测试](docs/development.md#测试)。

提交、文档、迁移、发布、凭据与验证范围的约定见[AGENTS.md](AGENTS.md)。另有一条：

- 安全问题不要开公开 issue，请直接联系维护者；修复发布前不公开复现细节。
