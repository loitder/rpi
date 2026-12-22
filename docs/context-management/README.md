# 上下文管理重构方案索引

本目录沉淀 `rpi` 后端上下文引擎与长会话治理的完整设计方案，严格遵循 `AGENTS.md` 工程红线，坚持**零历史包袱、概念统一、格式确定、执行与观测 100% 同源**。

> **当前状态（已全量落地）**：`crates/rpi-session`（Schema v4 单会话目录、`events.jsonl`、`meta.json`、`ArtifactStore`、4 变体 `HistoryNode`、无锁 `SessionStore` 与控制面 `/artifacts` 端点）以及本目录规划的 **Phase 1–4（`build_session_context` 统一构建管线、四层长上下文治理闭环、控制面同源 `SessionContextView` / `/context` / `/prune` 与 CLI / Desktop 接入）** 均已落地并合入全量门禁。

## 统一领域模型锚点

本方案与 [整体架构](../architecture.md)、[控制面 API](../api.md) 及 [会话管理方案](../session-management/README.md) 严格共用同一套领域词汇（全仓禁用二义性 `Turn`）：

- **核心层级链**：`Session (ses_*)` → `Run (run_*)` → `Step (1-based stepIndex)` → `HistoryNode` / `Item (itm_*)` / `Artifact (art_*)`。
- **“1 份真相源 → 3 种视图”分工**：
  1. **摘要名片 `Session`（`meta.json`）**：由 `rpi-session` 产出，服务列表、搜索与生命周期展示；
  2. **客户端展示流 `Item` / `Run` / `StepSummary`**：由 `rpi-session` 投影，服务 TUI / Desktop / SDK 渲染（单步 `AssistantNode` 按 `item_ids` 展开为 `reasoning` / `assistant_message` / `tool_call` 多张卡片，`ToolResultNode` 合并入对应 `Item::ToolCall`）；
  3. **模型输入与同源观测 `SessionContext` → `SessionContextView`**：由 `rpi-harness::context::build_session_context` 从同一份 `SessionState` + `ArtifactStore` 一次性构建——既产出送模 `rpi_ai::Context` 与步级落盘摘要 `StepContextSummary`，又直接产出 `GET /v1/sessions/{sessionId}/context` 的 `SessionContextView`（在线活体与未加载离线 `inspect_offline` 共用同一函数）。

## 文档目录

| 文件 | 职责定位 |
| :--- | :--- |
| [00-industry-research.md](./00-industry-research.md) | 业界主流 Harness（Claude Code / OpenAI Codex / OpenCode / Pi / Manus / Factory AI）上下文组织与长会话治理调研，以及 `rpi-session` v4 落地后的源码现状 6 处短板审计 |
| [01-context-design.md](./01-context-design.md) | **上下文核心设计与数据契约真相源**：统一概念映射、4 块请求结构与缓存不变式、10-Crate 模块边界与职责、同源可观测性 API / SSE / 错误码契约、6 组端到端数据格式示例，以及**全仓瘦身与零兼容清理清单** |
| [02-long-context-strategy.md](./02-long-context-strategy.md) | **长上下文四层正交治理子方案**：第一性原则、四层正交治理全景、自适应窗口预算公式（按比例 + `clamp` 兜底）与双源 Token 锚定、Layer 1~4 精确策略与输入输出推演、跨操作不变量矩阵 |
| [03-code-design-and-refactoring.md](./03-code-design-and-refactoring.md) | **核心代码设计、零兼容重构与瘦身规范**：跨 10 Crates + 双前端的模块目录树、Rust 核心类型与接口签名、`rpi-agent` 批次汇合时序修正、3 大历史技术债（`"rpi.input"` 信封 / `/tmp` 截断 / 前端双轨估算）拆除细节与 4 阶段验收门禁 |
| [../session-management/README.md](../session-management/README.md) | 配套 **Session 管理与 `crates/rpi-session` 规范**（Schema v4 持久化真相源）：单会话目录布局、全仓概念字典（`LogRecord`/`LogEvent`、`HistoryNode`、`head`）、`ArtifactStore` 与离线运维接口 |

## 自底向上落地路线（全部已完成）

```mermaid
flowchart LR
    Done["前置已完成 · rpi-session v4<br/>单会话目录 · ArtifactStore<br/>SessionStore · /artifacts 端点"] --> P1["Phase 1 · rpi-protocol / rpi-ai / rpi-session<br/>共享枚举上移 · 分段 SystemBlock + CacheHints<br/>Schema 规范化 · TransformedMessages · ContextOverflow<br/>修 Anthropic usage · 补齐 3 处存储状态"]
    P1 --> P2["Phase 2 · rpi-policy / rpi-config / rpi-agent<br/>read artifact:// 安全只读归一化<br/>[context] 配置节(删字节 budget)<br/>AgentContext 透传 & after_tool_batch 钩子"]
    P2 --> P3["Phase 3 · rpi-harness 上下文引擎<br/>context/(build/budget/govern)<br/>两阶段工具输出预算 & read artifact:// 回读<br/>Prune / Split-Run Compact / Overflow 恢复"]
    P3 --> P4["Phase 4 · 控制面、客户端与观测<br/>GET /context · POST /prune · context.pruned<br/>TUI /context & Desktop 同源切换<br/>双 Transport 等价 · OpenAPI · 文档收敛"]
```

| 阶段 | 核心改动范围 | 验收目标 |
| :--- | :--- | :--- |
| **前置（已完成）** | `crates/rpi-session`、控制面 `/artifacts` | Schema v4 持久化、Draft 延迟物化、崩溃逻辑恢复、`meta.json` 自愈、`ArtifactStore` 与 `GET /artifacts/{artifactId}` + `/lines` 已上线 |
| **Phase 1（已完成）** | `crates/rpi-protocol`、`crates/rpi-ai`、`crates/rpi-session` | `rpi-protocol` 单点定义 `BudgetSource`、`PruneReason`（由 `rpi-session` 直接复用，严守前端零 `rpi-session` 依赖红线）与 `ErrorCode::ContextOverflow`；`rpi-ai` **直接替换**裸 `system_prompt` 为 `Vec<SystemBlock>` + `CacheHints`（含 Anthropic 3 处缓存断点与可选服务端 Context Editing 透传、OpenAI `prompt_cache_key`、工具 Schema 键序规范化）、单一幂等 `transform_messages` 返回 `TransformedMessages { messages, report }`、`StreamErrorKind::ContextOverflow` 分类、`Model` 窗口位宽对齐 `Option<u64>`、修复 `anthropic.rs` 缺缓存字段时 `input_tokens` 退化为 `None` 的 Bug；`rpi-session` 补 `DiscoveredInstruction.artifact_id`（纳入 `referenced_artifacts`）、`ModelWindowSnapshot.context_window: Option<u64>`、有效窗口基线 `EnvironmentSnapshot` 追踪（`fork` 完整继承），并用 `LastStepTelemetry` **直接替换** `last_step_usage` |
| **Phase 2（已完成）** | `crates/rpi-policy`、`crates/rpi-config`、`crates/rpi-agent`、`crates/rpi-protocol` | `rpi-policy` 在 `DefaultActionNormalizer` 中仅对内置 `read` 识别合法 `^artifact://art_[A-Za-z0-9_-]+$` 为会话内安全只读（非 `read` 或非法 URI 一律 Fail-Closed，保持零 `rpi-protocol`/`rpi-session` 依赖）；**零兼容直接删除**全仓旧字节预算字段（`DefaultsConfig`/`ResolvedSessionDefaults`/`CreateSessionRequest`/`ServerConfig` 的 `context_budget`、`auto_compact`），`rpi-config` 新增 `[context]`（`ContextSectionConfig` → `ContextConfig`，遵循 `WorkspaceConfig::resolve` 四层合并与引擎硬安全上界）；`rpi-agent` **直接替换**裸 `system_prompt` 为 `Vec<SystemBlock>` + `CacheHints`，并补充默认透传的 `AgentHooks::after_tool_batch` 批次汇合钩子 |
| **Phase 3（已完成）** | `crates/rpi-harness` | 新建 `context/{mod,build,budget,govern}.rs` 并**彻底删除** `prompt.rs`/`projection.rs`/`compaction.rs`/`tools/output.rs`（`tempfile` 迁入 `dev-dependencies`）、`policy.rs::unique_history_ids`、`"rpi.input"` 偷渡信封与 `plain_message` 垫片、`WorkspaceOptions.{max_output_bytes,context_budget,auto_compact}`（收敛为 `WorkspaceOptions.context: ContextOptions`）；落地两阶段工具输出预算（`ToolResultStage::Raw` 落盘前单条截断外置 + `after_tool_batch` 单步并行聚合折叠）、`read("artifact://...")` 分页回读与子目录 `AGENTS.md` 冻结发现；`SessionOwner` 接通 `EnvironmentSnapshot` / `UserNode.env_delta`、步前冻结 `head_before` + `StepContextSummary`；缓存感知双路径 Prune、Cache-Safe + Split-Run 双段 + 锚定 5 节增量 Compact、受控水合与两级溢出恢复 + 防震荡硬熔断集成测试全绿 |
| **Phase 4（已完成）** | `crates/rpi-protocol`、`crates/rpi-server`、`crates/rpi-client`、`apps/rpi-cli`、`apps/rpi-desktop`、`docs/` | 上线 `SessionContextView`、`GET /v1/sessions/{sessionId}/context`（在线/离线无锁同源）、`POST /v1/sessions/{sessionId}/prune`、`ServerEventPayload::ContextPruned`（`context.pruned`）；清理 `apps/rpi-cli/src/command.rs` 死代码并上线 TUI `/context`、`/prune`；**大幅瘦身** `apps/rpi-desktop/ui/src/analytics/contextMetrics.ts`（删除前端正则 Token 估算，直接消费 `SessionContextView`）；收尾清理过时过程稿（如 `docs/permission-approval/plans/`）并同步 `docs/architecture.md` 与 `docs/api.md`；`LocalClient`/`HttpClient` 等价测试、OpenAPI 3.1 导出与全量门禁全绿 |

## 阅读建议

1. 先读 [00-industry-research.md](./00-industry-research.md) 对齐业界标杆做法与当前源码 6 处真实缺口；
2. 再读 [01-context-design.md](./01-context-design.md) 建立统一概念映射、4 块请求结构、10-Crate 边界、控制面契约与线格式规范；
3. 核对长对话四层治理算法、预算公式与边界推演时查阅 [02-long-context-strategy.md](./02-long-context-strategy.md)；
4. 进入代码落地与模块瘦身时直接对照 [03-code-design-and-refactoring.md](./03-code-design-and-refactoring.md)（核对 Schema v4 磁盘持久化与 `crates/rpi-session` 接口契约时配合查阅 [../session-management/README.md](../session-management/README.md)）。
