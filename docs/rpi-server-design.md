# rpi-server 整体设计与 API 规范

> **地位**：本文是 `rpi` 统一服务体系的**概念与契约单一真相源（Single Source of Truth）**。  
> 后续所有重构与功能实施计划均位于 [`docs/plans/rpi-server/`](plans/rpi-server/README.md)，任何代码实现都必须严格遵循本文确立的统一词汇、领域模型与系统不变量。

---

## 1. 设计目标与系统定位

构建统一的 **`rpi-server`** 控制面服务，使所有交互客户端（CLI / TUI / Web / Desktop / IDE）与多语言 SDK（TypeScript / Python / Rust / Go）共享同一套领域语义与执行宿主，不再为不同端维护割裂的接口。

### 1.1 协议路线与演进边界

- **主路线（路线 1，首期落地）**：**HTTP REST（控制面）+ SSE（实时事件流）+ OpenAPI 3.1（多语言 SDK 自动生成）**。
  - 兼顾 Web / 浏览器 / `curl` 调试 / 多语言 SDK 自动代码生成，并原生支持本地 TCP 与本机 Unix Domain Socket（免端口冲突）。
- **扩展路线（路线 2，后续按需挂载）**：**JSON-RPC 2.0 / ACP over `stdio://` / `ws://`**。
  - 通过在 `rpi-server` 中拆分传输无关的 `ServerCore` 与传输适配层，路线 2 可直接复用全部核心业务、状态机与 `rpi-protocol` 模型，零重写成本。

### 1.2 系统分层架构

```mermaid
flowchart LR
    CLI[rpi CLI / TUI] -->|HTTP + SSE<br/>TCP / Unix Socket| HTTP[rpi-server::http<br/>axum + SSE + OpenAPI 3.1]
    Web[Web / Desktop / IDE] -->|HTTP + SSE| HTTP
    SDK[TS / Python / Rust / Go SDK<br/>OpenAPI 自动生成] -->|HTTP + SSE| HTTP

    HTTP --> Core[rpi-server::core<br/>传输无关 ServerCore / EventHub / Idempotency]
    Future[后续路线 2: JSON-RPC / ACP<br/>stdio / ws] -.复用同一 Core 与 Protocol.-> Core

    Core --> Store[SessionStore 磁盘索引与只读查询]
    Core --> Models[ModelRegistry 模型 Profile 与凭证隔离]
    Core --> Runtime[rpi-harness Runtime]
    Runtime --> Session[Session Owner]
    Session --> Agent[rpi-agent]
    Agent --> AI[rpi-ai]
    Session --> Journal[JSONL 持久化日志]
```

| Crate | 核心职责 | 依赖方向 |
| --- | --- | --- |
| `rpi-ai` | 单次模型请求协议（OpenAI Chat / Anthropic Messages）、SSE 解析、Thinking/Usage 归一化、跨模型消息转换 | 最底层，不含任何会话或循环概念 |
| `rpi-protocol` | 全仓共享的行业标准领域模型与线协议契约（`Session`/`Run`/`Step`/`Item`/`Approval`/`ServerEvent`/`ListPage`/`ApiError`） | 零运行时/HTTP 依赖；可选 `openapi` feature 派生 Schema |
| `rpi-agent` | 内存态 `Run` → `Step` 执行循环、工具校验与调度、输入队列、Hooks、执行事件 | 依赖 `rpi-ai`（不依赖 `rpi-harness` / HTTP） |
| `rpi-harness` | `Session` 生命周期、JSONL 持久化与恢复、对话树与压缩、无锁只读 `SessionStore`、权限审批屏障、内置与 MCP 工具 | 组合 `rpi-ai`、`rpi-agent`、`rpi-protocol` |
| `rpi-server` | 传输无关 `ServerCore`（多会话调度、模型 Profile 注册、幂等表、事件回放缓冲、空闲卸载）+ `http`（REST/SSE/OpenAPI/鉴权） | 依赖 `rpi-harness`、`rpi-protocol` |
| `rpi-cli` | 命令行入口（`rpi serve`、`rpi serve openapi`、print / REPL / TUI），后续可作为 `rpi-server` 瘦客户端 | 调用 `rpi-server` / `rpi-harness` |

---

## 2. 全局统一词汇表与系统不变量

为了彻底消除原型阶段的概念混用（例如 `Turn` 同时指代用户任务与单次模型调用），全仓代码、文档、日志、OpenAPI 与 SDK **必须严格遵守以下统一词汇**。

### 2.1 四层执行概念模型

```text
Session (ses_*) ─── 长期对话容器（工作目录 cwd、持久化日志、模型配置、权限策略、累计用量）
 └─ Run (run_*) ─── 一次用户提交的完整任务（状态机、maxSteps、等待、取消、审批挂起、总用量）
     ├─ Step 1 ──── Run 内部第 1 次「模型推理 → 工具批次」循环迭代（单步用量、重试、finishReason）
     │   ├─ Item (itm_*): reasoning（思考过程，可选）
     │   ├─ Item (itm_*): assistant_message (phase: commentary)
     │   └─ Item (itm_*): tool_call (builtin / extension / mcp / dynamic)
     ├─ Step 2 ──── 收到工具结果后的第 2 次迭代
     │   └─ ...
     └─ Step N ──── 无新工具调用，产出最终答复 → Run 结算
         └─ Item (itm_*): assistant_message (phase: final)
```

| 统一术语 | 标识符 | 权威定义 |
| --- | --- | --- |
| **Session** | `ses_*` | 长期会话容器与单一真相源日志。严格区分 **Persisted**（仅存磁盘、`loaded: false`）、**Loaded**（内存 Owner 活跃、持有写锁、`loaded: true`）与 **Subscribed**（SSE 连接订阅）。 |
| **Run** | `run_*` | 一次由用户输入触发的完整异步执行作业，包含 1..N 个 `Step`，具备独立生命周期、可等待、可取消、可因审批进入 `requires_action`。 |
| **Step** | `stepIndex`（1-based） | `Run` 内部的一次「模型推理 + 该次触发的工具批次」迭代。承载 `maxSteps` 上限、单步瞬态模型重试（`step.retrying`）与精确单步 token `usage`。 |
| **Item** | `itm_*` | 会话历史与实时事件流共用的最小展示单元（`user_message` / `assistant_message` / `reasoning` / `tool_call` / `compaction` / `custom`）。 |
| **ContentPart** | — | 消息与工具输出内的多模态内容片段（`text` / `file` / `image` / `custom`）。 |
| **Approval** | `apr_*` | 需外部确认的工具调用待决审批单，由 Session Owner 权威持久化并裁决。 |
| **Usage** | — | 统一 token 用量统计（`inputTokens` / `outputTokens` / `cacheReadTokens` / `cacheWriteTokens` / `reasoningTokens` / `totalTokens`），按 `Step` → `Run` → `Session` 逐级汇总。 |

### 2.2 命名禁区与废弃术语对照

执行任何重构或新增接口时，**禁止回流**以下废弃/歧义术语：

| 废弃 / 禁止混用的旧词 | 统一替换为 | 原因 |
| --- | --- | --- |
| `Turn`（`TurnStart` / `TurnOutcome` / `PreparingTurn` / `finish_turn`） | 外层用户任务用 **`Run`**；内层单次模型+工具循环用 **`Step`** | `Turn` 在行业与本仓存在严重二义性，全仓彻底清除 |
| `Thread`（对外主模型） | **`Session`** | Coding Agent 绑定 `cwd` / 权限 / 工具生命周期，`Session` 为行业主流 |
| 裸 `u64` 对外 ID（`RunId(u64)` / `EntryId(u64)`） | 带前缀字符串 ID（`ses_*` / `run_*` / `itm_*` / `apr_*`） | 防止 JS/JSON 64 位整数丢精度，杜绝跨实体误传 |
| `PromptInput { text }` | **`Input`（`string \| ContentPart[]`）** | 原生支持多模态与文件附件扩展 |
| `max_model_requests` | **`max_steps`**（配合 `model_retries`） | 明确业务步数上限与单步网络重试的边界 |
| `ApprovalDecision::{Once, Session}` | **`allow_once` / `allow_session` / `deny` / `cancel_run`** | 语义自解释，避免裸词歧义 |
| `SessionHandle::navigate` / `branch` | 原地切指针用 **`checkout`**；派生新会话用 **`fork`** | 区分原地游标切换与创建独立副本 |

### 2.3 核心系统不变量（所有实现必须守住）

1. **日志即单一真相源（Single Source of Truth）**：所有完整消息、步骤统计、审批请求/裁决、工具起止与 Run 结算必须先通过 Session Owner 同步落盘确认，再推进依赖该事实的副作用；流式 delta 与广播事件永远不是持久化依据。
2. **只读查询与活跃加载解耦**：列举会话（`GET /v1/sessions`）、读取详情（`GET /v1/sessions/{id}`）与分页读历史（`GET /v1/sessions/{id}/items`）对未加载会话绝不抢占 `.jsonl` 写锁、不启动 Session Owner。
3. **双游标隔离（`recordSeq` ≠ `eventSeq`）**：`recordSeq` 为持久化日志提交序号（跨重启单调递增），`eventSeq` 为单次加载周期内的实时展示事件序号（内存递增）。两者绝不混用，客户端用 `eventSeq` 检测丢帧、用 `recordSeq` 判断快照收敛。
4. **严格任务边界**：`POST /runs` 仅在 `idle` 时受理，忙时严格拒绝（`409 session_busy`），绝不隐式转为 `steer`；中途注入必须显式针对指定活跃 `runId` 调用 `/inputs`。
5. **审批 fail-closed 与沙箱正交**：无审批通道或超时一律拒绝执行；审批决策不可篡改工具参数或扩大 `sessionScope`；`auto-approve` 仅改变审批交互，不越过显式 `deny` / 强制 `ask` 规则，也不等同于 OS 沙箱。
6. **慢消费者不阻塞执行**：SSE 广播采用有界队列，慢连接收到 `stream.resync_required` 或被主动断开，绝不拖慢模型执行或磁盘提交。
7. **前向兼容降级**：客户端遇到未知 `Item.type`、`ContentPart.type` 或新事件类型必须安全忽略或降级渲染，不得中断整个会话。

---

## 3. 核心领域模型契约（`rpi-protocol`）

所有 JSON 字段统一 `camelCase`，枚举值统一 `snake_case`，时间戳统一 ISO-8601 UTC 字符串，序号统一字符串化。

### 3.1 基础类型与统一分页信封

```ts
type SessionId  = `ses_${string}`;
type RunId      = `run_${string}`;
type ItemId     = `itm_${string}`;
type ApprovalId = `apr_${string}`;

interface Usage {
  inputTokens?: number | null;
  outputTokens?: number | null;
  cacheReadTokens?: number | null;
  cacheWriteTokens?: number | null;
  reasoningTokens?: number | null;
  totalTokens?: number | null;
}

type ContentPart =
  | { type: "text"; text: string }
  | { type: "file"; path?: string; uri?: string; mediaType?: string; name?: string }
  | { type: "image"; uri?: string; data?: string; mediaType: string }
  | { type: "custom"; kind: string; data: unknown };

interface ListPage<T> {
  data: T[];
  hasMore: boolean;
  nextCursor?: string | null;
  meta?: {
    recordSeq?: string;
  };
}
```

### 3.2 `Session`

```ts
type SessionStatus =
  | "idle"
  | "busy"
  | "requires_action"
  | "cancelling"
  | "faulted"
  | "closed";

interface Session {
  id: SessionId;
  title?: string | null;
  cwd: string;
  loaded: boolean;
  status: SessionStatus;
  model: {
    id: string;
    provider?: string;
  };
  parentSessionId?: SessionId | null;
  activeRunId?: RunId | null;
  recordSeq: string;
  eventSeq?: string | null;
  usage: Usage;
  metadata: Record<string, string>;
  lastError?: ApiErrorBody | null;
  createdAt: string;
  updatedAt: string;
  archivedAt?: string | null;
}
```

### 3.3 `Run` 与 `StepSummary`

```ts
type RunStatus =
  | "queued"
  | "in_progress"
  | "requires_action"
  | "cancelling"
  | "completed"
  | "cancelled"
  | "failed"
  | "incomplete";

type IncompleteReason = "max_steps" | "max_tokens" | "interrupted";

interface RequiredAction {
  type: "approvals";
  approvals: ApprovalRequest[];
}

interface Run {
  id: RunId;
  sessionId: SessionId;
  status: RunStatus;
  maxSteps: number;
  stepCount: number;
  currentStepIndex?: number | null;
  requiredAction?: RequiredAction | null;
  outputText?: string | null;
  incompleteDetails?: { reason: IncompleteReason } | null;
  error?: ApiErrorBody | null;
  usage: Usage;
  createdAt: string;
  startedAt?: string | null;
  completedAt?: string | null;
}

type StepStatus = "in_progress" | "completed" | "failed" | "cancelled";
type StepFinishReason = "tool_calls" | "stop" | "max_tokens" | "cancelled" | "error";

interface StepSummary {
  stepIndex: number;
  runId: RunId;
  sessionId: SessionId;
  status: StepStatus;
  modelId: string;
  usage: Usage;
  finishReason?: StepFinishReason | null;
  itemIds: ItemId[];
  retryCount: number;
  startedAt: string;
  completedAt?: string | null;
}
```

### 3.4 `Item` 与 `ItemDelta`

```ts
type ItemStatus =
  | "in_progress"
  | "awaiting_approval"
  | "completed"
  | "denied"
  | "failed"
  | "cancelled";

type ToolOrigin =
  | { kind: "builtin" }
  | { kind: "extension"; name: string }
  | { kind: "mcp"; server: string; tool: string; connection: string }
  | { kind: "dynamic" };

type Item =
  | {
      id: ItemId;
      type: "user_message";
      sessionId: SessionId;
      runId?: RunId | null;
      stepIndex?: number | null;
      status: "completed";
      delivery: "prompt" | "steer" | "follow_up";
      content: ContentPart[];
      createdAt: string;
    }
  | {
      id: ItemId;
      type: "assistant_message";
      sessionId: SessionId;
      runId?: RunId | null;
      stepIndex?: number | null;
      status: "in_progress" | "completed" | "failed" | "cancelled";
      phase: "commentary" | "final";
      content: ContentPart[];
      createdAt: string;
    }
  | {
      id: ItemId;
      type: "reasoning";
      sessionId: SessionId;
      runId?: RunId | null;
      stepIndex?: number | null;
      status: "in_progress" | "completed";
      summary?: string | null;
      text?: string | null;
      redacted?: boolean;
      createdAt: string;
    }
  | {
      id: ItemId;
      type: "tool_call";
      sessionId: SessionId;
      runId?: RunId | null;
      stepIndex?: number | null;
      status: ItemStatus;
      callId: string;
      toolName: string;
      origin: ToolOrigin;
      arguments: Record<string, unknown>;
      output?: ContentPart[] | null;
      metadata?: Record<string, unknown> | null;
      isError?: boolean | null;
      approvalId?: ApprovalId | null;
      approvalOutcome?: ApprovalOutcome | null;
      createdAt: string;
    }
  | {
      id: ItemId;
      type: "compaction";
      sessionId: SessionId;
      status: "completed";
      summary: string;
      retainedFromItemId: ItemId;
      createdAt: string;
    }
  | {
      id: ItemId;
      type: "custom";
      sessionId: SessionId;
      runId?: RunId | null;
      stepIndex?: number | null;
      status: "completed";
      kind: string;
      data: unknown;
      createdAt: string;
    };

type ItemDelta =
  | { type: "text_delta"; text: string }
  | { type: "reasoning_delta"; text: string }
  | { type: "tool_arguments_delta"; text: string }
  | { type: "tool_output_delta"; update: unknown };
```

### 3.5 `ApprovalRequest`

```ts
type ApprovalKind =
  | "command_execution"
  | "file_change"
  | "file_read"
  | "mcp_tool"
  | "tool_execution";

type ApprovalDecision = "allow_once" | "allow_session" | "deny" | "cancel_run";
type ApprovalOutcome = "allowed" | "denied" | "cancelled" | "expired";

type ApprovalScope =
  | { kind: "path"; path: string }
  | { kind: "command"; command: string }
  | { kind: "arguments"; arguments: Record<string, unknown> };

interface ApprovalRequest {
  id: ApprovalId;
  sessionId: SessionId;
  runId: RunId;
  stepIndex: number;
  itemId: ItemId;
  callId: string;
  kind: ApprovalKind;
  toolName: string;
  origin: ToolOrigin;
  arguments: Record<string, unknown>;
  cwd: string;
  targetPath?: string | null;
  reason: string;
  ruleId?: string | null;
  sessionScope?: ApprovalScope | null;
  allowedDecisions: ApprovalDecision[];
  status: "pending" | ApprovalOutcome;
  createdAt: string;
  expiresAt?: string | null;
}
```

### 3.6 统一错误模型

```ts
type ErrorType =
  | "invalid_request_error"
  | "authentication_error"
  | "permission_error"
  | "not_found_error"
  | "timeout_error"
  | "conflict_error"
  | "rate_limit_error"
  | "server_error";

interface ApiErrorBody {
  type: ErrorType;
  code: string;
  message: string;
  param?: string | null;
  retryable: boolean;
  requestId?: string | null;
  details?: Record<string, unknown> | null;
}

interface ApiErrorEnvelope {
  error: ApiErrorBody;
}
```

---

## 4. HTTP REST API 规范（路线 1）

### 4.1 监听、鉴权与安全边界

- **监听地址**：`--listen 127.0.0.1:4096`（默认）、`--listen unix:///tmp/rpi.sock`（权限 `0600`）、`--listen 0.0.0.0:4096`。
- **认证**：启用鉴权时要求 `Authorization: Bearer <token>`；非 loopback TCP 监听**强制开启**鉴权，未配置 token 拒绝启动；默认严格校验浏览器 `Origin`。
- **宿主机边界**：支持 `--allowed-roots` 限制会话 `cwd` 范围；服务端配置权限上限，客户端传入的 `permissions` 只能收紧，不得覆盖服务端 `deny` / 强制 `ask` 规则。
- **凭证隔离**：模型 API Key 仅由服务端 `ModelRegistry` 托管，线协议与配置查询接口绝不暴露任何密钥。
- **响应追踪与幂等**：全量响应带 `X-Request-Id`；`POST /v1/sessions/{id}/runs` 支持 `Idempotency-Key` 请求头。

### 4.2 端点总表

#### 系统、配置与模型发现
| 方法与路径 | 说明 | 返回 |
| --- | --- | --- |
| `GET /healthz` | 进程存活探针 | `200` |
| `GET /readyz` | 就绪探针（shutting down 返回 `503`） | `200` / `503` |
| `GET /openapi.json` | 实时 OpenAPI 3.1 规范 | `200` |
| `GET /v1/info` | 服务版本、协议版本、支持特性、加载会话数 | `200` |
| `GET /v1/config` | 脱敏默认配置（默认 `cwd`、白名单、权限上限、内置工具清单） | `200` |
| `GET /v1/models` | 可用模型 Profile 列表与默认模型 ID | `200`: `ListPage<ModelInfo>` |

#### 会话管理（`/v1/sessions`）
| 方法与路径 | 说明 | 关键参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/sessions` | 分页列出会话 | `scope=all\|loaded\|persisted`, `cwd?`, `archived=false\|true\|all`, `cursor?`, `limit?` | `200`: `ListPage<Session>` |
| `POST /v1/sessions` | 创建并加载新会话 | `title?`, `cwd?`, `modelId?`, `persistence?`, `options?`, `permissions?`, `approvalTimeoutMs?`, `builtinTools?`, `maxSteps?`, `contextBudget?`, `autoCompact?`, `metadata?` | `201`: `Session` |
| `GET /v1/sessions/{sessionId}` | 只读获取会话详情（不强制加载） | — | `200`: `Session` |
| `PATCH /v1/sessions/{sessionId}` | 局部更新 `title`、`metadata`、`archived` 或空闲时 `options` | `{ title?, metadata?, archived?, options? }` | `200`: `Session` |
| `POST /v1/sessions/{sessionId}/open` | 加载/恢复已有会话（已加载则幂等） | `{ options?, approvalTimeoutMs? }` | `200`: `{ session, recovered? }` |
| `POST /v1/sessions/{sessionId}/close` | 关闭并卸载会话，释放文件写锁 | `{ force?: boolean }`（默认 `false`） | `200`: `{ id, closed: true }` |
| `POST /v1/sessions/{sessionId}/fork` | 从指定 `itemId`（默认末尾）分叉出新会话 | `{ fromItemId?, title?, metadata? }` | `201`: `Session` |
| `GET /v1/sessions/{sessionId}/resources` | 查询已加载 `AGENTS.md`、Skills、Templates、Tools 声明 | — | `200`: `SessionResources` |

#### 历史 Item、压缩与对话树
| 方法与路径 | 说明 | 关键参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/sessions/{sessionId}/items` | 分页获取当前活动路径 `Item`（未加载也可只读） | `runId?`, `stepIndex?`, `order=asc\|desc`, `cursor?`, `limit?` | `200`: `ListPage<Item>` |
| `POST /v1/sessions/{sessionId}/compact` | 空闲时压缩上下文并保留原始历史 | `{ summary?, retainedFromItemId? }` | `200`: `{ compactionItem, recordSeq }` |
| `GET /v1/sessions/{sessionId}/tree` | *(高级)* 读取完整不可变对话树与当前指针 | `includeItems=false\|true` | `200`: `SessionTreeView` |
| `POST /v1/sessions/{sessionId}/checkout` | *(高级)* 空闲时原地切换分支指针（`null` 为空上下文） | `{ itemId: ItemId \| null }` | `200`: `{ headItemId, recordSeq }` |

#### 任务与多步控制（`/v1/sessions/{sessionId}/runs`）
| 方法与路径 | 说明 | 请求头 / 参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/sessions/{sessionId}/runs` | 分页列出历史与当前 `Run` | `order=desc\|asc`, `cursor?`, `limit?` | `200`: `ListPage<Run>` |
| `POST /v1/sessions/{sessionId}/runs` | 空闲时启动新 `Run`（忙时严格 `409 session_busy`） | Header `Idempotency-Key?`; Body `{ input: string \| ContentPart[], maxSteps?, options? }` | `201`: `Run` |
| `GET /v1/sessions/{sessionId}/runs/{runId}` | 查询 `Run` 状态、用量与 `requiredAction` | — | `200`: `Run` |
| `GET /v1/sessions/{sessionId}/runs/{runId}/wait` | **SDK 快捷等待**：阻塞直到终态（超时不取消） | `timeoutMs?`（默认 30000） | `200`: `Run`；超时 `408` |
| `GET /v1/sessions/{sessionId}/runs/{runId}/steps` | 分页查看每步 `StepSummary` 与单步 `usage` | `cursor?`, `limit?` | `200`: `ListPage<StepSummary>` |
| `POST /v1/sessions/{sessionId}/runs/{runId}/inputs` | 在安全步边界向活跃 `Run` 注入输入 | `{ delivery: "steer" \| "follow_up", input: string \| ContentPart[] }` | `202`: `{ accepted: true, recordSeq }` |
| `DELETE /v1/sessions/{sessionId}/runs/{runId}/inputs` | 清空尚未消费的队列输入 | — | `200`: `{ cleared: true }` |
| `POST /v1/sessions/{sessionId}/runs/{runId}/cancel` | 请求协作取消（终态经 SSE 或 `/wait` 确认） | — | `202`: `Run` |

#### 权限审批（`/v1/approvals`）
| 方法与路径 | 说明 | 参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/approvals` | 分页列出审批单 | `sessionId?`, `status=pending\|all`, `cursor?`, `limit?` | `200`: `ListPage<ApprovalRequest>` |
| `GET /v1/approvals/{approvalId}` | 查询单条审批详情 | — | `200`: `ApprovalRequest` |
| `POST /v1/approvals/{approvalId}/reply` | 提交审批决策（同决策幂等 `200`，冲突 `409`） | `{ decision: ApprovalDecision, reason?: string }` | `200`: `ApprovalRequest` |

### 4.3 HTTP 状态码与错误码映射

| HTTP Status | `error.type` | 常见 `error.code` | `retryable` |
| --- | --- | --- | --- |
| `400` | `invalid_request_error` | `malformed_json`, `invalid_parameter`, `blank_input` | `false` |
| `401` | `authentication_error` | `unauthenticated`, `invalid_token` | `false` |
| `403` | `permission_error` | `forbidden`, `workspace_not_allowed`, `policy_ceiling_exceeded` | `false` |
| `404` | `not_found_error` | `session_not_found`, `run_not_found`, `item_not_found`, `approval_not_found`, `model_not_found` | `false` |
| `408` | `timeout_error` | `wait_timeout` | `true` |
| `409` | `conflict_error` | `session_busy`, `session_already_exists`, `stale_run`, `approval_conflict`, `idempotency_conflict` | `false` |
| `422` | `invalid_request_error` | `invalid_approval_decision`, `invalid_cursor`, `invalid_compaction_boundary` | `false` |
| `423` | `conflict_error` | `session_locked` | `false` |
| `429` | `rate_limit_error` | `server_overloaded`（配合 `Retry-After`） | `true` |
| `500` | `server_error` | `session_faulted`, `session_corrupt`, `internal_error` | `false` |
| `503` | `server_error` | `server_shutting_down` | `true` |

---

## 5. 实时事件流（SSE）与交互时序

### 5.1 SSE 端点与同步机制

- **单会话流**：`GET /v1/sessions/{sessionId}/events`
- **全局多会话流**：`GET /v1/events`（支持 `?sessionId=ses_1&sessionId=ses_2` 过滤）
- **保活**：每 15 秒发送 `: keepalive\n\n`。
- **零竞态建连与 `Last-Event-ID`**：
  - 建连首帧必发 `stream.connected` 锚点（含当前权威 `session`、`pendingApprovals`、`eventSeq`、`recordSeq`）；
  - 携带 `Last-Event-ID` 重连且命中服务端有界缓冲时自动补发；若超出缓冲窗口或消费滞后则发 `stream.resync_required`，客户端据此拉取最新快照与分页 `Item` 无损收敛。

### 5.2 事件目录（`ServerEvent`）

每条 SSE 帧 `event:` 与 `data.type` 同名，自包含 `{ type, eventId, timestamp, sessionId, eventSeq, recordSeq, ... }`：

| 层级 | `type` | 语义与关键载荷 |
| --- | --- | --- |
| **Stream** | `stream.connected` | 建连首帧锚点：`session`、`pendingApprovals`、`eventSeq`、`recordSeq` |
| | `stream.resync_required` | 丢帧或游标过期：`reason` (`lagged` \| `cursor_expired`), `currentEventSeq`, `currentRecordSeq` |
| **Session** | `session.updated` | 状态或元数据更新：`session: Session` |
| | `session.closed` | 会话已关闭卸载：`reason` (`client_closed` \| `idle_timeout` \| `server_shutdown` \| `faulted`) |
| **Run** | `run.created` / `run.started` | Run 创建 / 开始执行：`run: Run` |
| | `run.requires_action` | 暂停等待外部审批：`run: Run`（含 `requiredAction`） |
| | `run.completed` | 权威终态结算：`run: Run` |
| **Step** | `step.started` | 新一步开始推理：`runId`, `stepIndex`, `modelId` |
| | `step.retrying` | 本步瞬态失败重试：`runId`, `stepIndex`, `attempt`, `error` |
| | `step.completed` | 本步完成与单步精确用量：`step: StepSummary` |
| **Item** | `item.started` | 展示单元建立：`runId`, `stepIndex`, `item: Item` |
| | `item.delta` | 流式增量：`runId`, `stepIndex`, `itemId`, `delta: ItemDelta` |
| | `item.completed` | 权威完成态（覆盖此前所有 delta）：`runId`, `stepIndex`, `item: Item` |
| **Approval** | `approval.requested` | 待决审批已落盘：`approval: ApprovalRequest` |
| | `approval.resolved` | 审批完成（含人工、策略自动、超时或取消）：`approval: ApprovalRequest` |

### 5.3 端到端多步 + 审批交互时序

```mermaid
sequenceDiagram
    participant C as Client / SDK
    participant S as rpi-server
    participant H as rpi-harness Session

    C->>S: POST /v1/sessions (cwd, modelId, permissions)
    S->>H: Runtime::create_session
    S-->>C: 201 Session (ses_01)

    C->>S: GET /v1/sessions/ses_01/events
    S-->>C: SSE stream.connected { session, pendingApprovals, recordSeq }

    C->>S: POST /v1/sessions/ses_01/runs (Idempotency-Key, input)
    S->>H: handle.submit(input)
    S-->>C: 201 Run (run_1, status: in_progress)

    rect rgb(245, 248, 255)
        Note over S,H: Step 1：模型推理（含可选 reasoning）→ 发起工具调用
        S-->>C: SSE run.started -> step.started(1) -> item.started/delta/completed
        H-->>S: ApprovalRequested (已落盘)
        S-->>C: SSE run.requires_action + approval.requested(apr_01)
        C->>S: POST /v1/approvals/apr_01/reply { decision: "allow_once" }
        S->>H: handle.respond_approval(...)
        S-->>C: 200 ApprovalRequest (status: allowed)
        S-->>C: SSE approval.resolved -> item.completed(tool_call) -> step.completed(1, usage)
    end

    rect rgb(245, 255, 248)
        Note over S,H: Step 2：汇总工具结果生成最终答复
        S-->>C: SSE step.started(2) -> item.delta -> item.completed(final) -> step.completed(2, usage)
        S-->>C: SSE run.completed (status: completed, total usage, outputText)
    end
```

**无头自动化 SDK 极简链路（无需开 SSE）**：
`POST /v1/sessions` → `POST /v1/sessions/{id}/runs`（带 `Idempotency-Key`）→ `GET /v1/sessions/{id}/runs/{runId}/wait`。

---

## 6. 多客户端、背压与路线 2 预留

1. **多端并发审批**：同一 Session 的全部订阅端同时收到 `approval.requested`；任一授权端应答后广播 `approval.resolved`，其余端立即关闭弹窗；相同决策幂等 `200`，冲突决策返回 `409 approval_conflict`。
2. **断连与超时**：单个 SSE 断开不取消 Run、不撤销待决审批；由 `approvalTimeoutMs` 兜底防止无人值守永久阻塞。
3. **空闲卸载**：支持 `--idle-unload-seconds`（如 600s），`idle` 且无活跃 SSE 连接超时后卸载 Session Owner 释放写锁，下次访问 `open` 无感恢复。
4. **路线 2（JSON-RPC / ACP）复用**：`rpi-server::core::ServerCore` 直接以 Rust `async fn` 暴露全部会话/任务/审批/订阅能力，不携带任何 `axum` / HTTP 类型；未来新增 `rpi-server::acp` 或 `rpi-server::rpc` 时仅需做编解码与方法路由映射。

---

## 7. 配套执行计划

具体的全仓概念对齐重构与分阶段实施计划见 [`docs/plans/rpi-server/README.md`](plans/rpi-server/README.md)：
- [01-ai-reasoning-and-agent-step.md](plans/rpi-server/01-ai-reasoning-and-agent-step.md)（M1：`rpi-ai` 打通 Reasoning + `rpi-agent` 去 `Turn` 化）
- [02-protocol-redesign.md](plans/rpi-server/02-protocol-redesign.md)（M2：`rpi-protocol` 标准化重写与 OpenAPI Schema）
- [03-harness-alignment-and-store.md](plans/rpi-server/03-harness-alignment-and-store.md)（M3：`rpi-harness` 对齐四层模型、Schema v3、只读 `SessionStore` 与 `rpi-cli` 适配）
- [04-server-http-sse-and-sdk.md](plans/rpi-server/04-server-http-sse-and-sdk.md)（M4 & M5：`rpi-server` HTTP/SSE/OpenAPI 落地、SDK 验证与路线 2 预留）
