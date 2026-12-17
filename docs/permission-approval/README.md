# 权限与审批体系：技术方案与分期执行计划索引

本目录沉淀对齐行业标准（Claude Code / OpenAI Codex CLI / Gemini CLI / OpenCode / Cursor / MCP / ACP）的 Agent Harness 权限、审批与安全隔离完整技术方案及分期可执行 Plan。

## 文档目录

### 方案文档
| 文件 | 说明 |
| :--- | :--- |
| [00-industry-research.md](./00-industry-research.md) | 行业调研总览：主流 Harness 横向对比、四层纵深防御架构、MCP/ACP 协议对齐与 8 大核心决策 |
| [01-technical-design.md](./01-technical-design.md) | 完整技术方案：7 大模块边界、领域模型、5 级配置与 Workspace Trust、Shell AST 与路径安全规范化、审批并发状态机、Subagent/无头语义、OS 沙箱与红队安全矩阵 |

### 分期执行计划（Executable Plans）
| Phase | 执行计划文件 | 核心目标 | 前置依赖 | 可并行 | 预估周期 | 状态 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Phase 1** | [plan-01-policy-engine.md](./plans/plan-01-policy-engine.md) | 策略内核、多级配置、Shell AST 与路径安全解析、离线 `policy check` CLI | 无 | — | 1–2 周 | `[x]` 已完成 |
| **Phase 2** | [plan-02-approval-broker.md](./plans/plan-02-approval-broker.md) | 权限模式、并发审批队列与重求值、规则沉淀、TUI/ACP 解耦、Subagent/无头语义 | Phase 1 | — | 1–2 周 | `[x]` 已完成 |
| **Phase 3** | [plan-03-os-sandbox.md](./plans/plan-03-os-sandbox.md) | macOS Seatbelt / Linux bwrap+Landlock 硬沙箱、沙箱内低打扰与 Sandbox Expansion 动态提权 | Phase 2 | 可与 Phase 4 并行 | 2 周 | `[x]` 已完成 |
| **Phase 4** | [plan-04-hooks-mcp-sdk.md](./plans/plan-04-hooks-mcp-sdk.md) | `PreToolUse` / `PermissionRequest` Hook、Managed 锁控、MCP 信任与 Annotations 治理、SDK 回调 | Phase 2 | 可与 Phase 3 并行 | 1–1.5 周 | `[x]` 已完成 |
| **Phase 5** | [plan-05-guardian-audit.md](./plans/plan-05-guardian-audit.md) | `Auto` 模式 AI 安全分类器（Guardian）、结构化审计日志、`/permissions` 运行时诊断面板 | Phase 3, 4 | — | 1.5–2 周 | `[x]` 已完成 |
| **Phase 6** | [plan-06-tui-ux.md](./plans/plan-06-tui-ux.md) | TUI 权限与审批交互重构：常驻模式栏与 `Shift+Tab`、规则透明化审批卡、Unified Diff/全屏审阅、防误触、交互式 `/permissions` 面板与失焦通知 | Phase 5 | — | 0.5 周 | `[x]` 已完成 |

## 依赖与推进路线

```mermaid
flowchart LR
    P1["Phase 1\n策略内核与安全解析"] --> P2["Phase 2\n审批流/模式/子代理"]
    P2 --> P3["Phase 3\nOS 沙箱与动态扩权"]
    P2 --> P4["Phase 4\nHook / MCP / SDK"]
    P3 --> P5["Phase 5\nAI 分类器与审计观测"]
    P4 --> P5
    P5 --> P6["Phase 6\nTUI 权限与审批交互重构"]
```

## 使用建议
1. **评审与对齐**：先阅读 [00-industry-research.md](./00-industry-research.md) 和 [01-technical-design.md](./01-technical-design.md) 确认核心不变量（Fail-Closed、Deny 不可覆盖、Workspace Trust、Shell AST 防绕过）。
2. **按期落地**：每个 `plans/plan-0X-*.md` 均为自包含执行单，包含范围边界、接口契约、任务清单、红队测试项与 Exit Criteria，可直接按期建 Issue/PR 或交由编码 Agent 逐步执行。
