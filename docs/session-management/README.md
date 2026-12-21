# Session 管理与 `crates/rpi-session` 独立组件设计方案索引

本目录沉淀 `rpi` **Session 全生命周期管理**、**统一概念体系**、以及将持久化/状态机/离线治理拆分为独立水平组件 **`crates/rpi-session`** 的完整重构设计方案。

本方案与 [上下文管理方案](../context-management/README.md) 共享同一套 **Schema v4 单会话目录** 与 **10-Crate 架构红线**，合并为一条端到端实施主线，确保一次升级到位、全仓词汇统一、执行与观测 100% 同源。

## 文档目录

| 文件 | 说明 |
| :--- | :--- |
| [00-industry-research.md](./00-industry-research.md) | 业界 5 个主流 Coding Agent Harness / 协议（Claude Code / OpenAI Codex / OpenCode / Pi / ACP）的 Session 管理横向调研，以及 `rpi` 现状源码 8 处短板审计 |
| [01-concepts-and-architecture.md](./01-concepts-and-architecture.md) | **全仓统一概念字典与组织架构**：彻底破除黑话与跨层串词，明确“1 份真相源 → 3 种视图”、四态生命周期、磁盘自包含目录、4 类日志事件（`LogEvent`）、4 个运行期角色与 4 组操作动词 |
| [02-crate-boundaries-and-api.md](./02-crate-boundaries-and-api.md) | **10-Crate 重构边界、核心结构体与对外 API 规范**：`crates/rpi-session` 与重构后 `crates/rpi-harness` 的职责切分、现有 37 文件全量去向映射、完整 Rust 结构体与对外 API 契约、`[sessions]` 配置、三方协作时序与多进程并发文件锁机制 |
| [03-formats-and-examples.md](./03-formats-and-examples.md) | **文件格式与端到端内容编排示例**：用同一条真实会话完整演示目录树、`events.jsonl` 逐行编排、三种视图对照、`meta.json`、`artifacts/`、`fork`/`subagent` 对比、API JSON、`config.toml`、CLI 导出与多进程并发推演 |
| [../context-management/03-session-persistence.md](../context-management/03-session-persistence.md) | Schema v4 磁盘物理格式规范：`events.jsonl` 行信封（`Header` + 15 种可追加 `LogEvent`）、4 变体 `HistoryNode`、`meta.json` 派生侧车、`artifacts/` 原子写入与核心磁盘操作语义 |

## 与上下文管理合流的 4 阶段落地路线

```mermaid
flowchart LR
    S1["Step 1 · rpi-ai\n分段 System · 缓存断点\nTransformReport · ContextOverflow"] --> S2["Step 2 · 新建 crates/rpi-session\nSchema v4 目录 · HistoryNode/LogEvent\nSessionLog(Draft) · ArtifactStore\nmeta.json · SessionStore 检索与运维"]
    S2 --> S3["Step 3 · 重构 crates/rpi-harness\nSessionOwner 切至 SessionLog\n修 Runtime::tasks 泄漏\ncontext/(build/budget/govern)\n全工具统一截断外置"]
    S3 --> S4["Step 4 · 控制面与客户端\nrpi-config [context]/[sessions]\nLRU 驱逐 · open 收紧 · 新端点\nTUI /sessions 搜索与交互 /tree\n双 Transport 等价与全量门禁"]
```

| 阶段 | 核心改动范围 | 验收目标 |
| :--- | :--- | :--- |
| **Step 1** | `crates/rpi-ai` | 分段 `System` 与缓存断点、确定性工具 Schema、`TransformReport`、`ContextOverflow` 分类单测全绿 |
| **Step 2** | 新建 `crates/rpi-session`、`crates/rpi-protocol` | 纯同步零 `tokio`/`rpi-ai` 依赖；Schema v4 日志/锁/尾行修复、Draft 延迟物化、`ArtifactStore`、`meta.json` 自愈、多维检索与前缀解析、`fork`/`delete`/`gc`/`export`/`repair` 单测全绿 |
| **Step 3** | `crates/rpi-harness`、`crates/rpi-agent` | `SessionOwner` 瘦身切换 `SessionLog`、迁出旧存储代码、修 `Runtime::tasks` 泄漏、`context::compile`/`inspect_offline` 同源、Prune/Split-Run Compact/Overflow 恢复与全工具统一截断集成测试全绿 |
| **Step 4** | `crates/rpi-config`、`crates/rpi-server`、`crates/rpi-client`、`apps/rpi-cli`、`docs/` | `[context]`/`[sessions]` 配置、`max_loaded_sessions` LRU、收紧 `open_session`、上下文/附件/检索/运维端点与 TUI `/sessions` 模糊搜索 + 交互式 `/tree` 上线，`LocalClient`/`HttpClient` 等价测试、OpenAPI 3.1 与全量门禁全绿 |

## 阅读建议

1. 先读 [01-concepts-and-architecture.md](./01-concepts-and-architecture.md) 建立全仓统一心智模型与词汇约定；
2. 再读 [00-industry-research.md](./00-industry-research.md) 了解业界做法与 `rpi` 现状源码问题；
3. 需要核对 crate 拆分边界、模块迁移与 Rust API 签名时，查阅 [02-crate-boundaries-and-api.md](./02-crate-boundaries-and-api.md)；
4. 需要直观对照文件格式、逐行 JSONL、API 响应与终端编排时，直接看 [03-formats-and-examples.md](./03-formats-and-examples.md)；
5. 需要核对 Schema v4 完整字段规范与磁盘语义时，查阅 [../context-management/03-session-persistence.md](../context-management/03-session-persistence.md)。
