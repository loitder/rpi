# rpi 整体架构与统一概念

本文是 `rpi` 工作区的**架构与领域词汇单一真相源**，描述当前代码的 6 层组件分工、四层执行模型、核心不变量与数据归属。具体使用方式见各 crate 的 README，HTTP/SSE 线协议细节见 [rpi-server 设计与 API 规范](rpi-server-design.md)。

## 1. 四层领域模型与统一词汇

全仓代码、日志、OpenAPI 与 SDK 严格共享以下模型与带前缀字符串 ID（禁止引入二义性的 `Turn` 或对外裸 `u64` ID）：

```text
Session (ses_*) ─── 长期对话容器（cwd、JSONL Schema v3、模型配置、权限策略、累计用量）
 └─ Run (run_*) ─── 一次用户提交的完整任务（状态机、maxSteps、wait/cancel、审批挂起、总用量）
     ├─ Step 1 ──── Run 内部第 1 次「模型推理（含步内瞬态重试）→ 工具批次」迭代（1-based stepIndex）
     │   ├─ Item (itm_*): reasoning（思考过程，可选）
     │   ├─ Item (itm_*): assistant_message (phase: commentary)
     │   └─ Item (itm_*): tool_call (builtin / extension / mcp / dynamic)
     └─ Step N ──── 无新工具调用，产出最终答复 → Run 结算
         └─ Item (itm_*): assistant_message (phase: final)
```

| 术语 | 标识符 | 权威定义 |
| --- | --- | --- |
| **Session** | `ses_*` | 长期会话容器与单一真相源日志。严格区分 **Persisted**（仅存磁盘、`loaded: false`）、**Loaded**（内存 Owner 活跃、持有独占写锁、`loaded: true`）与 **Subscribed**（SSE 订阅）。 |
| **Run** | `run_*` | 一次由用户输入触发的异步任务，含 1..N 个 `Step`，具备独立生命周期与 `maxSteps` 上限，可等待、协作取消或因审批挂起进入 `requires_action`。 |
| **Step** | `stepIndex`（1-based） | `Run` 内部的一次「模型推理 + 该次触发的工具批次」迭代。承载单步精确 `usage` 与瞬态重试（`step.retrying`，重试不消耗 `maxSteps`）。 |
| **Item** | `itm_*` | 会话历史与实时事件流共用的最小展示单元：`user_message` / `assistant_message` / `reasoning` / `tool_call` / `compaction` / `custom`。 |
| **ContentPart** | — | 多模态内容片段：`text` / `file` / `image` / `custom`。用户输入 `Input` 同时支持纯字符串与 `ContentPart[]`。 |
| **Approval** | `apr_*` | 需外部确认的工具调用审批单，决策统一为 `allow_once` / `allow_session` / `deny` / `cancel_run`。 |
| **Usage** | — | 统一 token 用量（`input` / `output` / `cache_read` / `cache_write` / `reasoning` / `total`），按 `Step → Run → Session` 逐级汇总。 |

## 2. 分层架构与 Crate 分工

```mermaid
flowchart LR
    CLI[rpi CLI / TUI / REPL] --> Harness[rpi-harness<br/>Runtime / Session / SessionStore]
    Clients[Web / SDK / curl] -->|HTTP REST + SSE<br/>TCP / Unix Socket| HTTP[rpi-server::http<br/>axum + OpenAPI 3.1]
    HTTP --> Core[rpi-server::core<br/>传输无关 ServerCore]
    Route2[未来扩展: JSON-RPC / ACP] -.直接复用 Core.-> Core
    Core --> Harness
    Harness --> Agent[rpi-agent<br/>内存 Run → Step 循环]
    Agent --> AI[rpi-ai<br/>OpenAI Chat / Anthropic]
    Harness -.共享契约.-> Proto[rpi-protocol<br/>零运行时依赖 + OpenAPI]
    Core -.共享契约.-> Proto
```

| Crate | 核心职责 | 设计文档 |
| --- | --- | --- |
| `rpi-ai` | 单次模型请求（OpenAI Chat / Anthropic Messages）、SSE 解析、Thinking 与 Usage 归一化、跨模型消息转换 | [rpi-ai 设计](rpi-ai-design.md) |
| `rpi-protocol` | 全仓共享的领域模型与线协议契约（`Session` / `Run` / `StepSummary` / `Item` / `ApprovalRequest` / `ServerEvent` / `ListPage` / `ApiError`）；零运行时/HTTP 依赖，可选 `openapi` feature | [rpi-server 规范](rpi-server-design.md) |
| `rpi-agent` | 内存态 `Run → Step` 四阶段循环、工具 Schema 校验与调度、Hooks、steering/follow-up 队列、可靠提交屏障 | [rpi-agent 设计](rpi-agent-design.md) |
| `rpi-harness` | `Runtime` 多会话宿主、`Session` 生命周期、JSONL Schema v3 持久化与恢复、对话树（`checkout`/`compact`）、无锁只读 `SessionStore`（含 `fork`）、权限审批屏障、内置与 MCP 工具 | [权限审批设计](tool-approval-design.md) |
| `rpi-server` | 传输无关 `ServerCore`（多会话调度、`ModelRegistry` 凭证隔离、`EventHub` 回放缓冲、`ApprovalIndex`、`IdempotencyStore`、空闲卸载）+ `http`（REST / SSE / Unix Socket / OpenAPI 3.1） | [rpi-server 规范](rpi-server-design.md) |
| `rpi-cli` | 统一命令行入口：`rpi serve`、`rpi serve openapi`、print / REPL / NDJSON / Ratatui TUI | [CLI 使用说明](../apps/rpi-cli/README.md) |

## 3. 核心系统不变量

1. **日志即单一真相源**：完整消息、步骤统计、审批请求/裁决、工具起止与 Run 结算必须先经 Session Owner 同步落盘确认（`sync_data`），再推进依赖该事实的副作用；流式 `item.delta` 与广播事件永不作为持久化依据。
2. **只读查询与活跃加载解耦**：`SessionStore` 对未加载会话执行列举、详情、分页历史、对话树读取与 `fork` 时绝不抢占 `.jsonl` 写锁、不触发尾部修复、不启动 Session Owner。
3. **双游标隔离（`recordSeq ≠ eventSeq`）**：`recordSeq` 为持久化日志提交序号（跨重启单调递增），`eventSeq` 为单次加载周期内的实时展示序号（内存递增）。客户端用 `eventSeq` 检测丢帧，用 `recordSeq` 判断快照收敛。
4. **严格任务边界**：同一 Session 同一时刻最多执行一个 Run；忙时新的 `submit` / `POST /runs` 严格拒绝（`409 session_busy`），绝不隐式转为 `steer`。中途注入必须显式指定活跃 `runId`。
5. **审批 fail-closed 与沙箱正交**：无审批通道或超时一律拒绝执行；审批不可篡改参数或扩大 `sessionScope`；`auto_approve` 不越过显式 `deny` / 强制 `ask` 或服务端 `PolicyCeiling`；本地工具以宿主权限运行，不提供 OS 沙箱。
6. **慢消费者不阻塞执行**：SSE 与展示广播均使用有界队列，慢连接收到 `stream.resync_required` 或滞后提示，绝不拖慢模型执行或磁盘提交。
7. **前向兼容降级**：协议枚举普遍标记 `#[non_exhaustive]`，客户端遇到未知 `Item`、`ContentPart` 或新事件类型时安全忽略或降级渲染。

## 4. 执行链路、数据归属与恢复

```text
Session 接受 Input 并返回 Run
  → 从当前活动分支构造 ContextProjection
  → 创建本次临时 Agent，绑定 ExecutionSink / EventSink / Hooks / CancellationToken
  → PreparingStep → Generating → [ExecutingTools] → FinishingStep
          ↑                                               │
          └──────── Next(PreparingStep(...)) ─────────────┤
                                                          └─ Terminal(RunResult)
  → Session 提交 RunSettled → wait 返回最终 Run
```

| 数据与职责 | 所有者 |
| --- | --- |
| 完整历史、不可变对话树、活动游标（`checkout`）、压缩摘要、JSONL 写锁与恢复 | `rpi-harness` Session Owner |
| 未加载会话只读扫描、分页投影与 `fork` | `rpi-harness` `SessionStore` |
| 单次 Run 的工作上下文、四阶段循环、步数计数与步内重试 | `rpi-agent` `Agent`（Run 结束后释放） |
| 多模型凭证隔离、跨会话审批索引、幂等表、SSE 回放与空闲卸载 | `rpi-server` `ServerCore` |

- **Schema v3 持久化与恢复**：JSONL 仅读写 `SCHEMA_VERSION = 3`（拒绝旧版本日志）。损坏尾行先备份再截断，中部损坏拒绝可写打开；恢复时未结算 Run 标记为 `incomplete (interrupted)`，未决审批标记为 `expired`，未配对工具补中断错误，绝不自动重放工具或 hooks。
- **结构操作**：`checkout`（原地切分支游标）与 `compact`（追加摘要节点）仅在 `idle` 时允许，均保留完整原始日志、不回滚文件系统副作用。

## 5. 核心源码入口

| 路径 | 职责 |
| --- | --- |
| [`crates/rpi-ai/src/client.rs`](../crates/rpi-ai/src/client.rs) | 模型注册、请求校验、消息转换与流入口 |
| [`crates/rpi-protocol/src/lib.rs`](../crates/rpi-protocol/src/lib.rs) | 统一领域模型、线协议 DTO 与 OpenAPI 派生 |
| [`crates/rpi-agent/src/loop.rs`](../crates/rpi-agent/src/loop.rs) | `AgentLoopRequest`、四阶段状态机与工具收尾 |
| [`crates/rpi-harness/src/session/owner.rs`](../crates/rpi-harness/src/session/owner.rs) | Session Owner 事件循环、事实提交与运行控制 |
| [`crates/rpi-harness/src/store.rs`](../crates/rpi-harness/src/store.rs) | 无锁只读 `SessionStore` 与 `fork_session` |
| [`crates/rpi-server/src/core/mod.rs`](../crates/rpi-server/src/core/mod.rs) | 传输无关 `ServerCore` 业务编排 |
| [`crates/rpi-server/src/http/mod.rs`](../crates/rpi-server/src/http/mod.rs) | `axum` HTTP / SSE / Unix Socket 与 OpenAPI 3.1 |
| [`apps/rpi-cli/src/main.rs`](../apps/rpi-cli/src/main.rs) | `rpi` 命令行入口（`serve` / print / REPL / TUI） |
