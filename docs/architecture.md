# rpi 整体架构与统一概念

本文是 `rpi` 工作区的**架构与领域词汇单一真相源**，描述当前代码的 7-crate 分层组件分工、四层执行模型、核心不变量与数据归属。具体使用方式见各 crate 的 README，HTTP/SSE 线协议细节见 [rpi-server 设计与 API 规范](rpi-server-design.md)。

## 1. 四层领域模型与统一词汇

全仓代码、日志、OpenAPI 与 SDK 严格共享以下模型与带前缀字符串 ID（禁止引入二义性的 `Turn`、对外裸 `u64` ID 或已清退的旧概念）：

```text
ServerHost (唯一宿主生命周期：ServerCore + MCP Connections + IdleUnloader)
 └─ ServerCore (传输无关控制面：ModelRegistry / PolicyCeiling / EventHub / ApprovalIndex / IdempotencyStore)
     └─ Session (ses_*) ─── 长期对话容器（cwd、JSONL Schema v3、绑定 ModelProfile、权限策略、累计用量）
         ├─ Resources ───── AGENTS.md（层级规范）+ Skill（按需加载/服务端展开）+ Tools（Builtin / Extension / MCP）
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
| **Session** | `ses_*` | 长期会话容器与单一真相源日志。严格区分 **Persisted**（仅存磁盘、`loaded: false`）、**Loaded**（内存 Owner 活跃、持有独占写锁、`loaded: true`）与 **Subscribed**（活跃事件订阅）。 |
| **Run** | `run_*` | 一次由用户输入触发的异步任务，含 1..N 个 `Step`，具备独立生命周期与 `maxSteps` 上限，可等待、协作取消或因审批挂起进入 `requires_action`。 |
| **Step** | `stepIndex`（1-based） | `Run` 内部的一次「模型推理 + 该次触发的工具批次」迭代。承载单步精确 `usage` 与瞬态重试（`step.retrying`，重试不消耗 `maxSteps`）。 |
| **Item** | `itm_*` | 会话历史与实时事件流共用的最小展示单元：`user_message` / `assistant_message` / `reasoning` / `tool_call` / `compaction` / `custom`。 |
| **ContentPart** | — | 多模态内容片段：`text` / `file` / `image` / `custom`。用户输入 `Input` 同时支持纯字符串与 `ContentPart[]`。 |
| **Approval** | `apr_*` | 需外部确认的工具调用审批单，决策统一为 `allow_once` / `allow_session` / `deny` / `cancel_run`。 |
| **Skill** | `name` + `SKILL.md` | 唯一的可发现工作流/知识扩展单元（`.agents/skills/<name>/SKILL.md`、`.rpi/skills/<name>/SKILL.md`），支持按需读取与服务端权威展开（`POST /v1/sessions/{sessionId}/skills/{name}/expand`）。 |
| **ServerEvent** | `eventId` + `type` | 唯一实时事件信封（顶层平铺 `type`, `eventId`, `timestamp`, `sessionId`, `eventSeq`, `recordSeq`），同时作为 SSE 线格式、`LocalClient` 内存流与 `rpi run --json` 的 NDJSON 输出格式。 |
| **Usage** | — | 统一 token 用量（`input` / `output` / `cache_read` / `cache_write` / `reasoning` / `total`），按 `Step → Run → Session` 逐级汇总。 |

## 2. 分层架构与 Crate 分工

所有前端（包括 `apps/rpi-cli`）均只消费 `rpi-client` + `rpi-protocol`，不直连底层引擎 crate；本地嵌入式与远程服务共享同一 `ServerCore` 控制面：

```mermaid
flowchart TB
    subgraph Frontends["前端层（零直连 harness）"]
        CLI["apps/rpi-cli<br/>(TUI / run / attach / serve / session)"]
        Web["Web / Desktop / IDE / 多语言 SDK"]
    end

    subgraph ClientLib["crates/rpi-client（官方 Rust SDK + 传输抽象）"]
        Trait["RpiClient / Client"]
        Local["LocalClient (feature = embedded)<br/>进程内直调 Arc&lt;ServerCore&gt;"]
        Remote["HttpClient<br/>TCP http(s):// + Unix Socket + SSE 自动重连"]
    end

    subgraph Server["crates/rpi-server（唯一控制面宿主）"]
        Bootstrap["bootstrap<br/>rpi.json 加载 + ServerHost(MCP)"]
        HTTP["http (axum REST + SSE + OpenAPI 3.1)"]
        RPC["未来扩展: JSON-RPC / ACP"]
        Core["ServerCore（传输无关）<br/>ModelRegistry / EventHub / ApprovalIndex / Idempotency"]
    end

    subgraph Engine["执行引擎层"]
        Harness["crates/rpi-harness<br/>Runtime / Session / SessionStore / Skills / MCP"]
        Agent["crates/rpi-agent<br/>内存 Run → Step 循环"]
        AI["crates/rpi-ai<br/>OpenAI Chat / Anthropic"]
    end

    Proto["crates/rpi-protocol<br/>零运行时依赖 + OpenAPI 3.1"]

    CLI --> Trait
    CLI -.本地宿主 / serve.-> Bootstrap
    Trait --> Local
    Trait --> Remote
    Local --> Core
    Remote -->|HTTP REST + SSE| HTTP
    Web -->|HTTP REST + SSE| HTTP
    HTTP --> Core
    RPC -.直接复用 Core.-> Core
    Bootstrap --> Core
    Core --> Harness --> Agent --> AI
    Trait -.共享契约.-> Proto
    Core -.共享契约.-> Proto
    Harness -.共享契约.-> Proto
```

| Crate | 核心职责 | 文档 |
| --- | --- | --- |
| `rpi-ai` | 单次模型请求（OpenAI Chat / Anthropic Messages）、SSE 解析、Thinking 与 Usage 归一化、跨模型消息转换 | [rpi-ai 设计](rpi-ai-design.md) |
| `rpi-protocol` | 全仓共享的领域模型与线协议契约（`Session` / `Run` / `StepSummary` / `Item` / `ApprovalRequest` / `ServerEvent` / `ListPage` / `ApiError`）；零运行时/HTTP 依赖，可选 `openapi` feature | [rpi-server 规范](rpi-server-design.md) |
| `rpi-agent` | 内存态 `Run → Step` 四阶段循环、工具 Schema 校验与调度、Hooks、steering/follow-up 队列、可靠提交屏障 | [rpi-agent 设计](rpi-agent-design.md) |
| `rpi-harness` | `Runtime` 多会话宿主、`Session` 生命周期、JSONL Schema v3 持久化与恢复、对话树（`checkout`/`compact`）、无锁只读 `SessionStore`（含 `fork`）、权限审批屏障、`AGENTS.md` + `Skill`、内置与 MCP 工具 | [权限审批设计](tool-approval-design.md) |
| `rpi-server` | 传输无关 `ServerCore`（多会话调度、`ModelRegistry` 凭证隔离、`EventHub` 回放缓冲、`ApprovalIndex`、`IdempotencyStore`、空闲卸载）+ `bootstrap`（唯一 `rpi.json` 加载器与 `ServerHost`）+ `http`（REST / SSE / Unix Socket / OpenAPI 3.1） | [rpi-server 规范](rpi-server-design.md) |
| `rpi-client` | 官方 Rust SDK 与双传输客户端：`RpiClient` trait、`Client` 句柄、`HttpClient`（TCP / Unix Socket / Bearer / `Idempotency-Key` / SSE `Last-Event-ID` 自动重连）与 `LocalClient`（`embedded` feature 零网络直调 `ServerCore`） | [SDK 使用说明](../crates/rpi-client/README.md) |
| `rpi-cli` | 极简纯客户端命令行入口：`rpi`（默认全屏 TUI）、`rpi run`、`rpi attach`、`rpi serve`（含 `openapi`）、`rpi session`；仅依赖 `rpi-protocol`、`rpi-client` 与 `rpi-server` | [CLI 使用说明](../apps/rpi-cli/README.md) |

## 3. 核心系统不变量

1. **日志即单一真相源**：完整消息、步骤统计、审批请求/裁决、工具起止与 Run 结算必须先经 Session Owner 同步落盘确认（`sync_data`），再推进依赖该事实的副作用；流式 `item.delta` 与广播事件永不作为持久化依据。
2. **只读查询与活跃加载解耦**：`SessionStore` 对未加载会话执行列举、详情、分页历史、对话树读取与 `fork` 时绝不抢占 `.jsonl` 写锁、不触发尾部修复、不启动 Session Owner。
3. **双游标隔离（`recordSeq ≠ eventSeq`）**：`recordSeq` 为持久化日志提交序号（跨重启单调递增），`eventSeq` 为单次加载周期内的实时展示序号（内存递增）。客户端用 `eventSeq` 检测丢帧，用 `recordSeq` 判断快照收敛。
4. **严格任务边界**：同一 Session 同一时刻最多执行一个 Run；忙时新的 `submit` / `POST /runs` 严格拒绝（`409 session_busy`），绝不隐式转为 `steer`。中途注入必须显式指定活跃 `runId`。
5. **审批 fail-closed 与沙箱正交**：无审批通道或超时一律拒绝执行；审批不可篡改参数或扩大 `sessionScope`；`auto_approve` 不越过显式 `deny` / 强制 `ask` 或服务端 `PolicyCeiling`；非交互 `rpi run` 默认传入 `permissions.mode = "never"`；本地工具以宿主权限运行，不提供 OS 沙箱。
6. **慢消费者不阻塞执行**：SSE 与展示广播均使用有界队列，慢连接收到 `stream.resync_required` 后主动全量重同步，绝不拖慢模型执行或磁盘提交。
7. **前向兼容降级**：协议枚举普遍标记 `#[non_exhaustive]`，客户端遇到未知 `Item`、`ContentPart` 或新事件类型时安全忽略或降级渲染。
8. **双 Transport 语义等价**：同一客户端调用经 `LocalClient`、TCP `HttpClient` 与 Unix Socket `HttpClient` 必须产生完全一致的领域状态、错误码（`ApiErrorBody`）与事件序列，不允许出现“仅本地可用”或“仅远程可用”的业务差异。

## 4. 执行链路、数据归属与恢复

```text
RpiClient (LocalClient / HttpClient) 提交 StartRunRequest
  → ServerCore 校验幂等键与会话状态 → 委托 Session Owner
  → 从当前活动分支构造 ContextProjection
  → 创建本次临时 Agent，绑定 ExecutionSink / EventSink / Hooks / CancellationToken
  → PreparingStep → Generating → [ExecutingTools] → FinishingStep
          ↑                                               │
          └──────── Next(PreparingStep(...)) ─────────────┤
                                                          └─ Terminal(RunResult)
  → Session 提交 RunSettled → wait 返回最终 Run，EventHub 广播 ServerEvent
```

| 数据与职责 | 所有者 |
| --- | --- |
| 完整历史、不可变对话树、活动游标（`checkout`）、压缩摘要、JSONL 写锁与恢复 | `rpi-harness` Session Owner |
| 未加载会话只读扫描、分页投影与 `fork` | `rpi-harness` `SessionStore` |
| 单次 Run 的工作上下文、四阶段循环、步数计数与步内重试 | `rpi-agent` `Agent`（Run 结束后释放） |
| 多模型凭证隔离、跨会话审批索引、幂等表、SSE 回放、空闲卸载与 `rpi.json` 加载 | `rpi-server` `ServerCore` / `ServerHost` |
| 统一客户端抽象、TCP/Unix Socket 传输与 SSE `Last-Event-ID` 断线重连 | `rpi-client` `Client` |

- **Schema v3 持久化与恢复**：JSONL 仅读写 `SCHEMA_VERSION = 3`（拒绝旧版本日志）。损坏尾行先备份再截断，中部损坏拒绝可写打开；恢复时未结算 Run 标记为 `incomplete (interrupted)`，未决审批标记为 `expired`，未配对工具补中断错误，绝不自动重放工具或 hooks。
- **结构操作**：`checkout`（原地切分支游标）、`compact`（追加摘要节点）与 `PATCH { modelId }`（空闲原子切换模型）仅在 `idle` 时允许，均保留完整原始日志、不回滚文件系统副作用。

## 5. 核心源码入口

| 路径 | 职责 |
| --- | --- |
| [`crates/rpi-ai/src/client.rs`](../crates/rpi-ai/src/client.rs) | 模型注册、请求校验、消息转换与流入口 |
| [`crates/rpi-protocol/src/lib.rs`](../crates/rpi-protocol/src/lib.rs) | 统一领域模型、线协议 DTO 与 OpenAPI 派生 |
| [`crates/rpi-agent/src/loop.rs`](../crates/rpi-agent/src/loop.rs) | `AgentLoopRequest`、四阶段状态机与工具收尾 |
| [`crates/rpi-harness/src/session/owner.rs`](../crates/rpi-harness/src/session/owner.rs) | Session Owner 事件循环、事实提交与运行控制 |
| [`crates/rpi-harness/src/store.rs`](../crates/rpi-harness/src/store.rs) | 无锁只读 `SessionStore` 与 `fork_session` |
| [`crates/rpi-server/src/core/mod.rs`](../crates/rpi-server/src/core/mod.rs) | 传输无关 `ServerCore` 业务编排 |
| [`crates/rpi-server/src/bootstrap.rs`](../crates/rpi-server/src/bootstrap.rs) | 唯一 `rpi.json` 加载器、`${ENV_VAR}` 展开与 `ServerHost` 生命周期 |
| [`crates/rpi-server/src/http/mod.rs`](../crates/rpi-server/src/http/mod.rs) | `axum` HTTP / SSE / Unix Socket 与 OpenAPI 3.1 |
| [`crates/rpi-client/src/lib.rs`](../crates/rpi-client/src/lib.rs) | `RpiClient` trait、`Client` 句柄、`LocalClient` 与 `HttpClient` |
| [`apps/rpi-cli/src/main.rs`](../apps/rpi-cli/src/main.rs) | `rpi` 五大正交命令行入口（TUI / `run` / `attach` / `serve` / `session`） |
