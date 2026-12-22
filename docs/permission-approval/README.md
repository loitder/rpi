# 权限与审批体系技术方案索引

本目录沉淀对齐行业标准（Claude Code / OpenAI Codex CLI / Gemini CLI / OpenCode / Cursor / MCP / ACP）的 Agent Harness 权限、审批与安全隔离完整技术方案（已全量落地）。

## 文档目录

| 文件 | 说明 |
| :--- | :--- |
| [00-industry-research.md](./00-industry-research.md) | 行业调研总览：主流 Harness 横向对比、四层纵深防御架构、MCP/ACP 协议对齐与 8 大核心决策 |
| [01-technical-design.md](./01-technical-design.md) | 完整技术方案：模块边界、领域模型、多层配置与 Workspace Trust、Shell AST 与路径安全规范化、审批并发状态机、Subagent/无头语义、OS 沙箱与红队安全矩阵 |

## 代码与接口真相源

- **架构与权限审批契约**：[docs/architecture.md §5](../architecture.md#5-工具权限与审批契约)
- **控制面 API 与 `config.toml` 规范**：[docs/api.md](../api.md)
- **纯内存策略与沙箱内核**：[crates/rpi-policy/README.md](../../crates/rpi-policy/README.md)
