# rpi 整体架构与统一领域模型

本文是 `rpi` 工作区的**架构、领域模型与核心接口单一真相源**。HTTP REST / SSE 线协议、错误码与统一配置 `config.toml` 规范见 [控制面 API 与线协议规范](api.md)，各 crate 具体用法见对应 README。

## 1. 四层领域模型与统一词汇

全仓代码、持久化日志、OpenAPI 3.1 与 SDK 严格共享以下领域模型与带前缀字符串 ID（不使用二义性的 `Turn` 或对外裸 `u64` ID）：

```text
ServerHost (唯一宿主生命周期：ServerCore + MCP Connections + IdleUnloader / Draft TTL & LRU Eviction)
 └─ ServerCore (传输无关控制面：ModelRegistry / PolicyCeiling / EventHub / ApprovalIndex / IdempotencyStore)
     └─ Session (ses_*) ─── 长期对话容器（cwd / WorkspaceIdentity、Schema v4 目录存储、Draft 延迟物化、绑定 ModelProfile、权限策略、累计 Usage）
         ├─ Resources ───── AGENTS.md（层级规范）+ Skill（按需加载/服务端展开）+ Tools（Builtin / Extension / MCP）
         └─ Run (run_*) ─── 一次用户提交的完整任务（状态机、maxSteps、wait/cancel、审批挂起、总 Usage）
             ├─ Step 1 ──── Run 内部第 1 次「模型推理（含步内瞬态重试）→ 工具批次」迭代（1-based stepIndex）
             │   ├─ Item (itm_*): reasoning（思考过程，可选）
             │   ├─ Item (itm_*): assistant_message (phase: commentary)
             │   └─ Item (itm_*): tool_call (builtin / extension / mcp / dynamic) → 可触发 Approval (apr_*)
             └─ Step N ──── 无新工具调用，产出最终答复 → Run 结算
                 └─ Item (itm_*): assistant_message (phase: final)

RpiClient (统一客户端契约，纯 rpi-protocol + ClientEventStream)
 ├─ LocalClient (embedded feature：进程内直调 Arc<ServerCore>)
 └─ HttpClient  (TCP http(s):// + Unix Socket unix:// + Bearer + Last-Event-ID 断线重连)
```

| 术语 | 标识 / 载体 | 权威定义 |
| --- | --- | --- |
| **Session** | `SessionId` (`ses_*`) | 长期会话容器与单一真相源日志。严格区分 **Persisted**（仅存磁盘、`loaded: false`）、**Loaded**（内存 Owner 活跃、持有独占写锁、`loaded: true`）与 **Subscribed**（活跃事件订阅）。 |
| **Run** | `RunId` (`run_*`) | 一次由用户输入触发的异步任务，含 1..N 个 `Step`，具备独立生命周期与 `maxSteps` 上限，可等待、协作取消或因审批挂起进入 `requires_action`。 |
| **Step** | `stepIndex`（1-based） | `Run` 内部的一次「模型推理 + 该次触发的工具批次」迭代。承载单步精确 `Usage` 与步内瞬态重试（`step.retrying`，重试不消耗 `maxSteps`）。 |
| **Item** | `ItemId` (`itm_*`) | 会话历史与实时事件流共用的最小展示单元：`user_message` / `assistant_message` / `reasoning` / `tool_call` / `compaction` / `custom`。 |
| **Artifact** | `ArtifactId` (`art_*`) | 同会话 `ses_*/artifacts/` 下内容寻址的外置大工具输出、媒体或子目录规范文件，支持 `read("artifact://art_*")` 按行回读。 |
| **SessionContextView** | `GET .../context` | 与模型实际送模请求 100% 同源的上下文窗口预算、缓存命中率、12 项分类 Token 拆解与活跃分支节点状态视图（在线活体与离线无锁共用）。 |
| **ContentPart** | — | 多模态内容片段：`text` / `file` / `image` / `custom`。用户输入 `Input` 同时支持纯字符串与 `ContentPart[]`。 |
| **Approval** | `ApprovalId` (`apr_*`) | 需外部确认的工具调用审批单，由 Session Owner 权威持久化与裁决，决策统一为 `allow_once` / `allow_session` / `deny` / `cancel_run`。 |
| **Skill** | `name` + `SKILL.md` | 唯一的可发现工作流/知识扩展单元（`.agents/skills/<name>/SKILL.md`、`.rpi/skills/<name>/SKILL.md`），支持模型按需读取与服务端权威展开（`POST /v1/sessions/{sessionId}/skills/{name}/expand`）。 |
| **ServerEvent** | `eventId` + `type` | 唯一实时事件信封（顶层平铺 `type`, `eventId`, `timestamp`, `sessionId`, `eventSeq`, `recordSeq`），同时作为 SSE 线格式、`LocalClient` 内存流与 `rpi run --json` 的 NDJSON 输出格式。 |
| **Usage** | — | 统一 token 用量（`input` / `output` / `cache_read` / `cache_write` / `reasoning` / `total`），按 `Step → Run → Session` 逐级汇总。 |
| **ServerHost** | `rpi_server::ServerHost` | 统一宿主封装，原子管理 `Arc<ServerCore>`、MCP 连接生命周期与后台空闲卸载任务，由本地嵌入式 `rpi` 与常驻 `rpi serve` 共用。 |
| **RpiClient** | `rpi_client::RpiClient` | 所有 Rust 前端访问控制面的唯一抽象接口；参数与返回值 100% 为 `rpi-protocol` 类型。 |

## 2. 分层架构与核心接口

所有前端（包括 `apps/rpi-cli`）均只消费 `rpi-client` + `rpi-protocol`，不直连底层引擎 crate；本地嵌入式与远程服务共享同一 `ServerCore` 控制面：

```mermaid
flowchart TB
    subgraph Frontends["前端层（零直连 harness）"]
        CLI["apps/rpi-cli<br/>(TUI / resume / attach / run / serve / session / doctor)"]
        Web["Web / Desktop / IDE / 多语言 SDK"]
    end

    subgraph ClientLib["crates/rpi-client（官方 Rust SDK + 传输抽象）"]
        Trait["RpiClient / Client"]
        Local["LocalClient (feature = embedded)<br/>进程内直调 Arc&lt;ServerCore&gt;"]
        Remote["HttpClient<br/>TCP http(s):// + Unix Socket + SSE 自动重连"]
    end

    subgraph Server["crates/rpi-server（唯一控制面宿主，纯注入）"]
        Bootstrap["bootstrap<br/>HostConfig → ServerHost(MCP) 薄装配"]
        HTTP["http (axum REST + SSE + OpenAPI 3.1)"]
        Core["ServerCore（传输无关）<br/>ModelRegistry / EventHub / ApprovalIndex / Idempotency"]
    end

    subgraph Engine["执行引擎层（零 TOML / 零自动读盘）"]
        Harness["crates/rpi-harness<br/>Runtime / Session Owner / Skills / MCP"]
        Session["crates/rpi-session<br/>纯同步 Schema v4 存储 / ArtifactStore / SessionStore / Tree"]
        Agent["crates/rpi-agent<br/>内存 Run → Step 循环"]
        AI["crates/rpi-ai<br/>OpenAI Chat / Anthropic"]
    end

    Cfg["crates/rpi-config<br/>唯一 HostConfig / ProjectConfig / RpiHome / workspaces.toml"]
    Pol["crates/rpi-policy<br/>纯内存策略评估与 OS 沙箱"]
    Proto["crates/rpi-protocol<br/>零运行时依赖 + OpenAPI 3.1"]

    CLI --> Trait
    CLI --> Cfg
    CLI -.本地宿主 / serve.-> Bootstrap
    Trait --> Local
    Trait --> Remote
    Local --> Core
    Remote -->|HTTP REST + SSE| HTTP
    Web -->|HTTP REST + SSE| HTTP
    HTTP --> Core
    Bootstrap --> Core
    Core --> Harness --> Agent --> AI
    Core --> Session
    Harness --> Session
    Harness --> Pol
    Cfg --> Pol
    Trait -.共享契约.-> Proto
    Core -.共享契约.-> Proto
    Session -.共享契约.-> Proto
    Harness -.共享契约.-> Proto
```

| Crate | 核心职责 | 核心接口与类型 | 使用文档 |
| --- | --- | --- | --- |
| `rpi-ai` | 单次模型请求（OpenAI Chat / Anthropic Messages）、分段 `SystemBlock` + `CacheHints`、工具 Schema 键序规范化、有界 SSE 解析、Thinking 与 Usage 归一化、幂等跨模型消息转换 | `Client`、`Model`、`ApiKind`、`Context`、`SystemBlock`、`CacheHints`、`TransformedMessages`、`RequestOptions`、`AssistantStream`、`Usage` | [rpi-ai README](../crates/rpi-ai/README.md) |
| `rpi-protocol` | 全仓共享领域模型与线协议契约；零运行时/HTTP 依赖，可选 `openapi` feature | `Session`、`Run`、`StepSummary`、`Item`、`ArtifactId`、`SessionContextView`、`ApprovalRequest`、`SessionPermissionsView`、`ServerEvent`、`ListPage`、`ApiErrorBody` | [rpi-protocol README](../crates/rpi-protocol/README.md) |
| `rpi-policy` | 纯内存权限策略与安全隔离内核（零 UI / 零 TOML）：规则编译、路径/Shell AST/`artifact://` 解析、OS 沙箱与脱敏诊断 | `PolicySnapshot`、`DefaultActionNormalizer`、`is_valid_artifact_uri`、`DefaultPolicyEngine`、`SandboxRuntime`、`inspect_policy_snapshot` | [rpi-policy README](../crates/rpi-policy/README.md) |
| `rpi-config` | 全仓唯一配置与本机状态组件：`RpiHome` 路径布局、宿主/项目双 Schema 解析（含 `[context]`）、`${ENV_VAR}` 展开、脱敏视图与 `workspaces.toml` 原子存储 | `RpiHome`、`HostConfigFile`、`HostConfig`、`ProjectConfigFile`、`ContextSectionConfig`、`ResolvedContextConfig`、`WorkspaceConfig`、`WorkspaceStore`、`RedactedConfigView` | [rpi-config README](../crates/rpi-config/README.md) |
| `rpi-agent` | 内存态 `Run → Step` 四阶段循环、工具 Schema 校验与调度、批次汇合 Hooks、`steer`/`follow_up` 队列、提交屏障 | `Agent`、`AgentOptions`、`AgentLoopRequest`、`Tool`、`DynamicTool`、`AgentHooks`（含 `after_tool_batch`）、`ExecutionSink`、`EventSink`、`AgentHandle` | [rpi-agent README](../crates/rpi-agent/README.md) |
| `rpi-session` | 纯同步会话域与 Schema v4 目录存储（零 `tokio`）：`events.jsonl`、`meta.json` 加速索引、`ArtifactStore`、对话树、工作区身份识别、无锁 `SessionStore`（列举/前缀解析/`fork`/脱敏 `export`/`gc`/`repair`） | `SessionStore`、`SessionLog`、`ArtifactStore`、`SessionState`、`SessionTree`、`HistoryNode`、`LastStepTelemetry`、`detect_workspace_identity` | [rpi-session README](../crates/rpi-session/README.md) · [会话管理方案](session-management/README.md) |
| `rpi-harness` | 纯注入 `Runtime` 多会话宿主、Draft 延迟物化、同源 `build_session_context` 与四层长上下文治理、权限审批屏障、`AGENTS.md` + `Skill`、内置与 MCP 工具 | `Runtime`、`SessionHandle`、`SessionOptions`、`ContextOptions`、`build_session_context`、`inspect_offline`、`WorkspaceOptions`、`ApprovalChannel`、`Extension`、`Skill`、`McpConnection` | [rpi-harness README](../crates/rpi-harness/README.md) · [上下文治理方案](context-management/README.md) |
| `rpi-server` | 纯注入传输无关 `ServerCore` + `bootstrap`（`HostConfig` → `ServerHost` 装配）+ `http`（REST / SSE / Unix Socket / OpenAPI 3.1） | `ServerCore`、`ServerHost`、`assemble_from_host_config`、`BootstrapOverrides`、`HttpServer`、`PolicyCeiling`、`ModelRegistry` | [rpi-server README](../crates/rpi-server/README.md) |
| `rpi-client` | 官方 Rust SDK、双传输客户端（TCP / Unix Socket / SSE 自动重连 / 嵌入式零网络直调）与纯注入本机 Daemon 引擎（`daemon::connect_or_spawn`） | `RpiClient`、`Client`、`HttpClient`、`LocalClient`、`Endpoint`、`DaemonSpec`、`DaemonStatus`、`connect_or_spawn`、`ClientError`、`DaemonError` | [rpi-client README](../crates/rpi-client/README.md) |
| `rpi-cli` | 极简纯客户端命令行入口（默认 Daemon-First，显式 `--embedded`）：`rpi`（全屏 TUI）、`rpi resume`、`rpi attach`、`rpi run`、`rpi serve`、`rpi daemon`、`rpi session`、`rpi doctor` | 依赖 `rpi-protocol`、`rpi-policy`、`rpi-config`、`rpi-client`、`rpi-server` | [apps/rpi-cli README](../apps/rpi-cli/README.md) |

## 3. 核心系统不变量

1. **日志即单一真相源**：完整消息、步骤统计、审批请求/裁决、工具起止与 Run 结算必须先经 Session Owner 同步落盘确认（`sync_data`），再推进依赖该事实的副作用；流式 `item.delta` 与广播事件永不作为持久化依据。
2. **只读查询与活跃加载解耦**：`SessionStore` 对未加载会话执行列举、详情、分页历史、对话树读取与 `fork` 时绝不抢占 `.jsonl` 写锁、不触发尾部修复、不启动 Session Owner。
3. **双游标隔离（`recordSeq ≠ eventSeq`）**：`recordSeq` 为持久化日志提交序号（跨重启单调递增），`eventSeq` 为单次加载周期内的实时展示序号（内存递增）。客户端用 `eventSeq` 检测丢帧，用 `recordSeq` 判断快照收敛。
4. **严格任务边界**：同一 Session 同一时刻最多执行一个 Run；忙时新的 `submit` / `POST /runs` 严格拒绝（`409 session_busy`），绝不隐式转为 `steer`。中途注入必须显式指定活跃 `runId`。
5. **审批 fail-closed 与沙箱联动**：无审批通道或超时一律拒绝执行；审批不可篡改参数或扩大 `sessionScope`；`full_access` 不越过显式 `deny`、强制 `ask` 或服务端 `PolicyCeiling`；非交互 `rpi run` 默认传入 `permissions.mode = "read_only"`；`auto` / `read_only` 联动 OS 沙箱（macOS Seatbelt / Linux `bwrap`）。
6. **慢消费者不阻塞执行**：SSE 与展示广播均使用有界队列，慢连接收到 `stream.resync_required` 后主动全量重同步，绝不拖慢模型执行或磁盘提交。
7. **前向兼容降级**：协议枚举普遍标记 `#[non_exhaustive]`，客户端遇到未知 `Item`、`ContentPart` 或新事件类型时安全忽略或降级渲染。
8. **双 Transport 语义等价**：同一客户端调用经 `LocalClient`、TCP `HttpClient` 与 Unix Socket `HttpClient` 必须产生完全一致的领域状态、错误码（`ApiErrorBody`）与事件序列，不存在“仅本地可用”或“仅远程可用”的业务差异。

## 4. 执行链路、数据归属与持久化

```text
RpiClient (LocalClient / HttpClient) 提交 StartRunRequest
  → ServerCore 校验幂等键与会话状态 → 委托 Session Owner
  → 创建本次临时 Agent，绑定 ExecutionSink / EventSink / Hooks / CancellationToken
  → PreparingStep（build_session_context 同源拼装分段 SystemBlock + 规范化 Tools + CacheHints + 历史消息，
                   按水位执行缓存感知 Prune / Cache-Safe 或慢路径 5 节锚定 Compact，冻结 head_before 与 StepContextSummary）
      → Generating（流式推理；若遇 ContextOverflow 执行步内两级抢救与防震荡熔断）
      → [ExecutingTools（单条 32 KB/400 行截断 + after_tool_batch 单步 96 KB 折叠并外置 ArtifactStore）]
      → FinishingStep（若触发自动 Compact 则优雅 Split-Run 无缝续跑）
          ↑                                               │
          └──────── Next(PreparingStep(...)) ─────────────┤
                                                          └─ Terminal(RunResult)
  → Session 提交 RunSettled → wait 返回最终 Run，EventHub 广播 ServerEvent
```

| 数据与职责 | 所有者 |
| --- | --- |
| 完整历史、不可变对话树、活动游标（`checkout`）、Prune 账本、压缩摘要、JSONL 写锁、Draft 物化与恢复 | `rpi-session` (`SessionLog` / `SessionState`) + `rpi-harness` Session Owner |
| 未加载会话只读扫描（`meta.json` 加速）、分页投影、前缀解析、`fork`、`export`、`gc` 与 `repair` | `rpi-session` `SessionStore` |
| 同源 4 块上下文拼装（`SessionContext` / `SessionContextView`）、离线无锁 `inspect_offline` 与四层长上下文治理 | `rpi-harness::context` |
| 单次 Run 的工作上下文、四阶段循环、步数计数、批次汇合与步内重试 | `rpi-agent` `Agent`（Run 结束后释放） |
| 多模型凭证隔离、跨会话审批索引、幂等表、SSE 回放、空闲卸载与按会话工作区配置解析 | `rpi-server` `ServerCore` / `ServerHost` |
| 统一客户端抽象、TCP/Unix Socket 传输与 SSE `Last-Event-ID` 断线重连 | `rpi-client` `Client` |

- **Schema v4 目录存储与恢复**：每个持久化会话对应 `$RPI_HOME/sessions/<SessionId>/` 目录（含 `events.jsonl` 唯一真相源、`meta.json` 可重建快查侧车、`artifacts/` 大载荷目录、`backups/` 损坏尾行备份；仅读写 `SCHEMA_VERSION = 4`）。默认采用 `draft` 延迟物化（首次 Run 提交前不触盘，空草稿超 `draft_ttl` 自动回收）；`loaded` 超过 `max_loaded_sessions` 时按 LRU 优雅淘汰最久未活跃的无订阅空闲会话（`SessionCloseReason::Evicted`）。损坏尾行先备份再截断，中部损坏拒绝可写打开；恢复时未结算 Run 标记为 `incomplete (interrupted)`，未决审批标记为 `expired`，未配对工具补中断错误，绝不自动重放工具或 hooks。
- **结构操作**：`checkout`（原地切分支游标）、`prune`（批量折叠保护窗口外的旧工具输出并广播 `context.pruned`）、`compact`（追加 5 节锚定摘要节点并保留后续热尾部与受控水合）与 `PATCH { modelId }`（空闲原子切换模型）仅在 `idle` 时允许，均保留完整原始日志、不回滚文件系统副作用。

## 5. 工具权限与审批契约

工具调用由模型提出，执行权完全归属于宿主，权限求值与审批屏障分为四层：`rpi-policy`（统一 TOML 规则与 `PolicySnapshot`、路径/Shell AST 规范化、Workspace Trust 门禁、OS 沙箱与脱敏诊断）、`rpi-harness::permissions`（工具注册来源与 MCP Annotations 治理、统一调用 `DefaultPolicyEngine`）、Session Owner（持久化与审批屏障）、`rpi-server`（`PolicyCeiling`、`/v1/approvals` 与 `/v1/sessions/{id}/permissions`）。

- **统一 3 档权限模式（`permissions.mode`）**：
  - `read_only`：只读探索模式（联动 `read-only` OS 沙箱），仅允许工作区内安全只读工具与只读复合 Shell 命令，拒绝写入与变更。
  - `auto`（默认）：联动 `workspace-write` OS 沙箱，工作区内编辑、安全只读 Shell 与网络隔离沙箱内命令自动放行；外部路径、敏感路径、非沙箱命令与未受信 MCP 调用走审批。
  - `full_access`（CLI `--mode full-access`）：关闭沙箱并跳过审批，**绝不越过**显式 `deny`、强制 `ask` 规则、扩展拦截或服务端 `PolicyCeiling`。无交互通道时所有 `ask` 一律 **fail-closed 拒绝**；无头 `rpi run` 默认使用 `read_only`。
- **求值优先级（与规则书写顺序无关）**：扩展 `before_tool_call` 拦截 → 统一 `DefaultPolicyEngine`（显式 `deny` 最高，再按 `(tier, priority, ask > allow)`）→ 内存会话授权（grant）→ 模式 × 沙箱默认矩阵。
- **审批流程与四种决策**：
  - 待审调用先落盘 `ApprovalRequested`、会话与 Run 进入 `requires_action` 并广播 `approval.requested`；审批期间查询、取消、关闭均保持响应。
  - 决策为 `allow_once`（仅本次不可变调用）、`allow_session`（当前 Session Owner 内存内复用精确 `sessionScope`，命中强制 `ask` 规则时不可选）、`deny`（可附原因回传模型）、`cancel_run`（协作取消所属 Run）。
  - 重复提交相同决策幂等返回 `200`，冲突返回 `409 approval_conflict`，禁用决策返回 `422 invalid_approval_decision`；单条 SSE 断开不取消 Run 或撤销审批，由 `approvalTimeoutMs` 兜底。
- **身份与路径防伪**：通过 `RegisteredTool::same_registration` 比对底层实现身份，MCP 来源取自私有连接元数据；文件路径按 `cwd` 解析符号链接后再求值并在执行前复核。

## 6. 核心源码入口

| 路径 | 职责 |
| --- | --- |
| [`crates/rpi-ai/src/client.rs`](../crates/rpi-ai/src/client.rs) | 模型注册、请求校验、消息转换与流入口 |
| [`crates/rpi-protocol/src/lib.rs`](../crates/rpi-protocol/src/lib.rs) | 统一领域模型、线协议 DTO 与 OpenAPI 派生 |
| [`crates/rpi-agent/src/loop.rs`](../crates/rpi-agent/src/loop.rs) | `AgentLoopRequest`、四阶段状态机与工具收尾 |
| [`crates/rpi-session/src/lib.rs`](../crates/rpi-session/src/lib.rs) | 纯同步 Schema v4 会话存储、`ArtifactStore`、无锁 `SessionStore` 与对话树 |
| [`crates/rpi-harness/src/context/mod.rs`](../crates/rpi-harness/src/context/mod.rs) | 同源 `build_session_context`、`inspect_offline` 与四层长上下文治理引擎 |
| [`crates/rpi-harness/src/session/owner.rs`](../crates/rpi-harness/src/session/owner.rs) | Session Owner 事件循环、事实提交、Draft 物化、审批屏障与运行控制 |
| [`crates/rpi-server/src/core/mod.rs`](../crates/rpi-server/src/core/mod.rs) | 传输无关 `ServerCore` 业务编排 |
| [`crates/rpi-server/src/bootstrap.rs`](../crates/rpi-server/src/bootstrap.rs) | 纯注入 `HostConfig` 装配、`${ENV_VAR}` 展开与 `ServerHost` 生命周期 |
| [`crates/rpi-server/src/http/mod.rs`](../crates/rpi-server/src/http/mod.rs) | `axum` HTTP REST / SSE / Unix Socket 与 OpenAPI 3.1 |
| [`crates/rpi-client/src/lib.rs`](../crates/rpi-client/src/lib.rs) | `RpiClient` trait、`Client` 句柄、`LocalClient` 与 `HttpClient` |
| [`apps/rpi-cli/src/main.rs`](../apps/rpi-cli/src/main.rs) | `rpi` 五大正交命令行入口（TUI / `run` / `attach` / `serve` / `session`） |
