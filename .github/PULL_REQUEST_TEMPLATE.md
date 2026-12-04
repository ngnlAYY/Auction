# 变更说明

<!-- 一句话说明改了什么、为什么。 -->

## 契约影响

- [ ] 路由 / 事件 / DTO / 配置字段 / 迁移：无变化，或已同步对应文档（`docs/contracts/routes.md`、`docs/contracts/realtime.md`、`docs/contracts/database.md`、`ops/config/README.md`）
- [ ] 领域不变量（幂等、锁、审计、事件、结算、外部写入）：未放宽，或已在说明中写明
- [ ] 新迁移只追加，并已同步保留政策与数据库契约
- [ ] 文档使用中文；Markdown 链接相对当前文档目录，正文仓库路径以仓库根为起点；移动或重命名文件时已核对引用与锚点

## 验证

- [ ] `mise run verify` 通过（写明实际执行的范围）
- [ ] 未提交凭据、私有 TOML、构建产物或机器专属路径
- [ ] 行为变更已运行受影响范围的测试（如 `mise run test`、`mise run web-test`、`mise run test-db`，写明命令与未覆盖范围）

## 边界

<!-- 写清未验证的部分：未连接真实数据库、未做浏览器验收、未与外部服务联调等。 -->
