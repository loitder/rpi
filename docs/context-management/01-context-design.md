# `rpi` 上下文核心设计与数据格式规范

本文定义 `rpi` 上下文子系统的统一领域模型映射、4 块请求结构与缓存不变式、10-Crate 职责边界、零漂移可观测性契约、6 组端到端格式规范，以及全仓零兼容瘦身清单。长上下文四层治理算法见 [02-long-context-strategy.md](./02-long-context-strategy.md)，Schema v4 磁盘持久化与 `crates/rpi-session` 接口规范见 [../session-management/README.md](../session-management/README.md)。

---

## 一、核心目标

1. **职责与归属唯一**：每一类信息有唯一槽位，绝不扰动静态与历史前缀（最大化 KV-Cache 命中率）。
2. **治理梯度可逆优先**：两级入口卸载 → 缓存感知批量 Prune → 锚定增量 Compact → 有界溢出恢复与硬熔断，原始对话树永不覆写删除。
3. **执行与观测 100% 同源**：真实送模请求、步级持久化摘要与 `GET /v1/sessions/{sessionId}/context`（含未加载会话离线查询）由同一个 `build_session_context` 单次产出，彻底消灭双轨估算漂移。

---

## 二、统一领域模型与“1 份真相源 → 3 种视图”对齐

为杜绝跨层“串词”，上下文子系统与 [整体架构](../architecture.md)、[控制面 API](../api.md) 及 [Session 核心概念体系](../session-management/01-concepts-and-architecture.md) 严格共享同一套概念与带前缀 ID（**全仓禁用二义性的 `Turn`**）：

- **执行层级链**：`Session (ses_*)` → `Run (run_*)`（一次用户输入触发的异步任务）→ `Step (1-based stepIndex)`（一次模型推理 + 该步触发的并行工具批次）→ `HistoryNode` / `Item (itm_*)` / `Artifact (art_*)`。
- **三层历史与上下文粒度对照（严禁混用）**：

| 层次与载体 | 归属 Crate | 核心类型与判别标签 | 粒度与职责边界 |
| :--- | :--- | :--- | :--- |
| **真相源：不可变对话树节点** | `rpi-session` | **`HistoryNode`**（`NodeKind` / `TreeNodeKind`：`user` \| `assistant` \| `tool_result` \| `compaction`，ID 复用 `ItemId` `itm_*`） | 写入 `events.jsonl` 的持久化事实单元；一次 `Assistant` 推理产出的 `[thinking, text, tool_call*]` 是**不可拆分的单个树节点**，也是 `checkout`、`fork`、`compact` 切分的唯一原子边界。 |
| **视图 2：客户端 UI 展示卡片** | `rpi-protocol` / `rpi-session` | **`Item`**（6 变体 `type`：`user_message` \| `assistant_message` \| `reasoning` \| `tool_call` \| `compaction` \| `custom`） | 面向 TUI / Desktop / SSE 的渲染单元：`AssistantNode` 按 `item_ids` 展开为多张独立卡片，`ToolResultNode` 合并进对应 `Item::ToolCall`；`SessionTree::resolve_node_id` 支撑从任意子卡片反向定位所属 `HistoryNode`。 |
| **视图 3：模型输入与同源观测** | `rpi-harness::context` / `rpi-protocol` | **`SessionContext`**（内部）→ **`rpi_ai::Context`**（送模）+ **`StepContextSummary`**（步级落盘）+ **`SessionContextView`**（对外 API） | 由唯一函数 **`build_session_context`** 从 `SessionState` + `ArtifactStore` 一次性构建：既生成发给 Provider 的 `system + tools + messages`，又同步产出每步落盘的紧凑摘要与 `GET /context` 观测视图。 |

---

## 三、发给模型的请求结构（4 块清晰边界与缓存不变式）

每次发给模型的完整请求严格划分为 **4 块**，静态前缀与只追加历史严格分离：

```text
┌─────────────────────────────────────────────────────────────────────────┐
│ 1. System（纯静态系统段 —— 会话期间恒定不变，末尾挂第 1 个缓存断点）      │
│    拆为有序结构化分段 Vec<SystemBlock>（不再拼成黑盒裸 String）：         │
│    • [Base]          rpi 基础行为规范（不含动态 cwd/时间戳，移除过时文案）│
│    • [AGENTS.md]     全局 + 根到 cwd 祖先链规范（每份独立成段并带源路径） │
│    • [Skills]        可用 Skill 目录索引（仅名称、简介与路径，不塞正文）  │
├─────────────────────────────────────────────────────────────────────────┤
│ 2. Tools（确定性工具声明 —— 按固定规则排序，末尾挂第 2 个缓存断点）       │
│    • 固定顺序：Builtin -> Extension(按名称) -> MCP(按 server/tool)       │
│    • 参数 JSON Schema 对象键递归按字典序规范化，确保序列化字节 100% 稳定  │
├─────────────────────────────────────────────────────────────────────────┤
│ 3. Runtime Context（动态环境与增量规范 —— 进入消息流，绝不回改历史前缀）  │
│    • 有效窗口起点附带一份冻结基线 <environment_context>：                 │
│      - 无 Compaction 时：固定取窗口首个 EnvironmentSnapshot，绝不用后续   │
│        新快照回改历史开头（防止切模型或重新 open 击穿整段 Prompt Cache）  │
│      - 有 Compaction 时：紧跟最新 CompactionNode 注入该压缩节点落盘时刻   │
│        生效的 EnvironmentSnapshot（压缩后再切模型同样不回改压缩后前缀）   │
│      字段含 cwd / os / shell / permission_mode(3 档) / sandbox / git_branch│
│    • 后续 Step 若环境未变：不发任何重复块（0 token）                      │
│    • 中途切换权限模式/沙箱/Git 分支：仅记入对应 UserNode.env_delta 并渲染 │
│      <environment_delta> 附于该条用户消息内                               │
│    • 工具首次读/改含独立 AGENTS.md 的子目录：原文原子写入 ArtifactStore   │
│      并记入 ToolResultNode.discovered_instructions，同压缩周期按路径去重  │
│      随该条工具结果附带一次 <nested_instructions>                         │
├─────────────────────────────────────────────────────────────────────────┤
│ 4. Messages（活动分支对话消息 —— 只追加，历史尾部挂第 3 个缓存断点）      │
│    • 若存在有效 CompactionNode：前置 <compaction_checkpoint>（5 节摘要 +  │
│      自动提取的 WorkingSet）+ 窗口基线环境 + 受控水合的子目录 AGENTS.md   │
│    • 接着按序投影保留边界（retained_from..=head）上的活跃 HistoryNode     │
│    • 命中有效 ContextPruned 的旧 ToolResultNode 渲染为单行可逆占位符      │
│    • 经幂等 rpi_ai::transform_messages 适配目标协议，显式产出处理报告     │
└─────────────────────────────────────────────────────────────────────────┘
```

**核心收益：**
- **KV-Cache 命中率最大化**：`System` 与 `Tools` 零时间戳、零动态路径、零哈希随机键序；Anthropic 3 断点显式缓存与 OpenAI / DeepSeek 自动前缀缓存均可稳定命中。
- **天然同源可观测**：`System` 按段、`Tools` 按来源分组、`Messages` 与 `HistoryNode` 一一溯源，无需二次猜测即可精确拆出每一块的 Token 占用。

---

## 四、10-Crate 模块边界与职责划分（严守分层红线）

严格遵守 `AGENTS.md` 分层红线（前端仅连 `rpi-client` + `rpi-protocol`；仅 `rpi-config` 读写 TOML 与环境变量；`rpi-session` 纯同步零 `tokio` / 零 `rpi-ai`；`rpi-policy` 零 `rpi-protocol` / 零 `rpi-session` / 零 TOML）：

| 模块位置 | 核心职责与增量契约 | 清理的旧包袱 / 修正的缺陷 |
| :--- | :--- | :--- |
| **1. `rpi-protocol`（零运行时共享契约层）** | • 单点定义 **`BudgetSource`**（`provider_anchored \| estimated`）与 **`PruneReason`**（`superseded \| aged \| manual`）供 `rpi-session` 与前端 SDK 共用，消除跨层平行枚举<br/>• 新增 **`ErrorCode::ContextOverflow`**（`"context_overflow"`，`ErrorType::InvalidRequestError`，HTTP `422`，`retryable: false`）<br/>• 定义 `SessionContextView`、`PruneSessionRequest`、`PruneSessionResponse` 与第 17 种实时事件 `ServerEventPayload::ContextPruned`（`"context.pruned"`） | 直接删除 `CreateSessionRequest.{context_budget, auto_compact}` 旧字节字段，守住前端/CLI 零 `rpi-session` 依赖红线 |
| **2. `rpi-ai`（协议适配与缓存层）** | • `Context` 升级为 `system: Vec<SystemBlock>` + `cache: CacheHints`（Anthropic 3 处 `cache_control` 断点、可选服务端 Context Editing `clear_tool_uses` / `clear_thinking` 透传；OpenAI `prompt_cache_key`；工具 JSON Schema 递归键序规范化）<br/>• 单一幂等 `transform_messages` 直接返回 `TransformedMessages { messages, report: TransformReport }`（含全局 `call_id` 合法化重映射与思考块保留/剥离报告）<br/>• 新增 `StreamErrorKind::ContextOverflow` 统一归类各家超窗错误；`Model.{context_window, max_output_tokens}` 位宽对齐 `Option<u64>`<br/>• 修复 `anthropic.rs` 在缺省 `cache_read` / `cache_write` 字段时 `usage.input_tokens` 退化为 `None` 的 Bug（按 `ordinary_input + cache_read.unwrap_or(0) + cache_write.unwrap_or(0)` 计算） | 删除扁平 `system_prompt: Option<String>` 与静默剥离思考块的黑盒行为，不留新旧双 `transform` 函数 |
| **3. `rpi-session`（纯同步 Schema v4 存储补强）** | • 已就绪：单会话目录、`HistoryNode` 4 变体、15 种 `LogEvent`、`SessionLog`（Draft 态缓存 `EnvironmentSnapshot` 零触盘）、`ArtifactStore` 与无锁 `SessionStore`<br/>• 3 处补强：① `DiscoveredInstruction` 增加 `artifact_id: ArtifactId` 并纳入 `HistoryNode::referenced_artifacts()`（确保离线 `GET /context`、压后水合与 `fork` 100% 自包含）；② `ModelWindowSnapshot.context_window` 改为 `Option<u64>`（如实表达未知窗口模型，拒绝 `0` 魔法值）；③ `SessionState` 维护有效窗口基线 `EnvironmentSnapshot`（并在 `resolve_fork_snapshot` 中完整携带基线快照、最新快照及对应 `snapshot_artifact_id`），同时以 `LastStepTelemetry { head_before, model_id, usage, completed_at, context, record_seq }` 直接替换旧 `last_step_usage` | 消除离线回放读外部工作区文件、切模型覆盖窗口基线打碎缓存、以及锚点校验元数据不足三类隐患 |
| **4. `rpi-policy`（纯内存策略归一化）** | • `DefaultActionNormalizer` 仅对内置只读工具 `read` 识别严格匹配的 `^artifact://art_[A-Za-z0-9_-]+$` URI，将其归一化为当前会话内安全只读动作（`in_workspace: true, is_sensitive: false, resolved: true`）<br/>• 非 `read` 工具（如 `write`/`edit`/`grep`/`find`/`ls`）传入 `artifact://` 或任何含路径穿越/非法后缀的 `artifact://` URI 一律标记 `resolved: false, is_sensitive: true` Fail-Closed | 零 `rpi-protocol` / 零 `rpi-session` 依赖即可在 `read_only` / `auto` 模式下零弹窗放行合法会话内 `Artifact` 回读，同时严防 URI 伪造越权 |
| **5. `rpi-config`（唯一配置解析与硬上界）** | • `HostConfigFile` 与 `ProjectConfigFile` 新增 `[context]`（`ContextSectionConfig` → 解析合并为 `ContextConfig`），遵循 `WorkspaceConfig::resolve` 四层优先级（`UserGlobal` → `ProjectShared`（仅 `Trusted` 仓库加载，`Untrusted` 仓库**整份跳过** `.rpi/config.toml`）→ `WorkspaceLocal` → `RuntimeCli`）<br/>• 对字节/行数与比例配置施加编译/加载期校验与硬安全上界（如流式读取硬上限 `16 MiB`），防止异常配置引发 OOM 或无效预算区间 | 零兼容直接删除 `DefaultsConfig`、`SessionDefaultsLayer`、`ResolvedSessionDefaults` 中的 `context_budget` 与 `auto_compact` |
| **6. `rpi-agent`（引擎无关循环与批次钩子）** | • `AgentContext` / `RequestUpdate` 直接透传 `Vec<SystemBlock>` 与 `CacheHints`<br/>• `AgentHooks` 新增默认透传的 `after_tool_batch`（在整批并行工具 `drain_tools` 汇合完成后、`ToolResultStage::Final` 与 `Message::ToolResult` 顺序提交前调用），支撑单步多工具按体积排序做聚合收口<br/>• `ContextOverflow` 直接复用 `AgentHooks::retry_model -> PreparingStep(Retry) -> prepare_request` 步内重试闭环（不消耗 `max_steps`、不重放已执行工具） | 删除裸 `system_prompt: Option<String>`，保持 `rpi-agent` 零持久化/零策略耦合 |
| **7. `rpi-harness`（上下文引擎与两阶段工具出口）** | • `WorkspaceOptions.context: ContextOptions` 统一承接注入配置；新建 `context/{mod,build,budget,govern}.rs`：`build`（唯一 `build_session_context` 与离线无锁 `inspect_offline`）、`budget`（自适应窗口预算与双源 Token 计量）、`govern`（两级输出卸载、双路径 Prune、Cache-Safe + `Split-Run` + 5 节锚定 Compact、受控水合、两级溢出恢复与硬熔断）<br/>• **两阶段工具输出出口**：① 工具适配层在 `ToolResultStage::Raw` 落盘**之前**（并在 Extension `after_tool_call` 后复核）执行单条上限（`32 KB / 400 行`）截断与 `ArtifactStore` 外置，确保 `ToolSettledEvent` 绝不写入数 MB 原始载荷；② 整批并行工具汇合后在 `after_tool_batch` 执行单步聚合上限（`96 KB`）按体积降序折叠，同时提取 `target_path` 与首次发现的子目录 `AGENTS.md`<br/>• 内置 `read` 工具与 `permissions::Resource` 支持 `path = "artifact://art_xxxx"`（绑定**当前会话** `ArtifactStore::read_lines` 按 1-based `offset`/`limit` 分页读取，零宿主路径暴露）<br/>• `SessionOwner` 写入 `EnvironmentSnapshot` / `UserNode.env_delta`、**步前**冻结 `head_before` + `StepContextSummary`，并在独立异步子任务中执行手动 `/compact` 总结以免阻塞 Owner 命令循环 | 彻底删除 `prompt.rs`、`projection.rs`、`compaction.rs`、`tools/output.rs`（`/tmp/rpi-output-*`）、`policy.rs::unique_history_ids` 与 `"rpi.input"` 偷渡包装 |
| **8. `rpi-server` / `rpi-client` / `apps`** | • `ServerCore` 上线 `GET /v1/sessions/{sessionId}/context`（已加载走 `SessionHandle::context_view`，未加载无锁走 `SessionStore::read_state` + `inspect_offline`）与 `POST /v1/sessions/{sessionId}/prune`，广播 `context.pruned`<br/>• `RpiClient`（`LocalClient` / `HttpClient`）对称暴露；CLI TUI 上线 `/context`、`/prune`；Desktop `contextMetrics.ts` 删除前端正则估算，直接消费 `SessionContextView` | 删除 `ServerConfig.{default_context_budget, default_auto_compact}` 与前端双轨 Token 估算逻辑 |

---

## 五、同源可观测性与控制面契约

**铁律：送模请求、步级日志快照 `StepContextSummary` 与控制面 `GET /v1/sessions/{sessionId}/context` 均出自同一次 `build_session_context` 构建结果。**

### 1. 四组核心可观测维度

1. **窗口预算与缓存命中（`budget`）**：
   - 已知模型窗口时暴露 `contextWindow`、`maxOutputTokens`、`safetyReserveTokens`、`usableInputTokens`、`currentInputTokens`、`source`（`BudgetSource`：`provider_anchored | estimated`）、`utilization`、`pruneAtTokens`、`compactAtTokens` 及上一步缓存命中 `lastStepCache`（`cacheReadTokens` / `cacheWriteTokens` / `hitRate`）。
   - **未知窗口语义**：当模型未配置 `context_window`（`None`）时，`contextWindow`、`safetyReserveTokens`、`usableInputTokens`、`utilization`、`pruneAtTokens`、`compactAtTokens` 均为 `None`（JSON 中省略），`currentInputTokens` 与 `source` 照常精确返回。
2. **结构化 Token 拆解（`breakdown`）与步级汇总等式**：
   - `SessionContextView.breakdown` 按送模顺序拆为 12 个细项，与 `StepCompletedEvent.context.breakdown`（`ContextTokenBreakdown { system, tools, history }` 3 大项）满足严格恒等聚合：
     - `system = systemBase + instructions + skillsCatalog`
     - `tools = toolsBuiltin + toolsExtension + toolsMcp`
     - `history = compactionSummary + runtimeContext + userMessages + assistantText + assistantThinking + toolResults`
     - `currentInputTokens = system + tools + history`
3. **活动分支节点处置状态（`nodes`）**：
   - 严格沿当前活跃分支按 `HistoryNode` 粒度（对齐 `SessionTreeNode` 的 `itemId: ItemId` + `nodeKind: TreeNodeKind`）列出每个节点的送模状态：`full` / `truncated`（附 `artifactId`、原始字节/行数）/ `pruned`（附 `pruneReason: PruneReason`、`artifactId?`、回收 token）/ `compacted`（已被后续 `CompactionNode` 摘要折叠，不再送模）；思考块处置单独由 `Assistant` 节点的 `thinkingStatus`（`none | retained | stripped`）表达。非当前分支节点归属 `GET /v1/sessions/{sessionId}/tree`（`onActivePath: false`），不在 `SessionContextView` 中重复混杂。
4. **前缀稳定性与步级审计轨迹**：
   - 每步在送模**之前**冻结 `headBefore` 与 `StepContextSummary`（含静态前缀哈希 `prefixHash`），随 `LogEvent::StepCompleted` 落盘，精确支撑跨步缓存命中归因与分支切换隔离。

### 2. 控制面 REST / SSE / 错误码增量契约

| 类别 | 接口 / 事件 / 错误码 | 关键请求与响应契约 |
| :--- | :--- | :--- |
| **REST** | `GET /v1/sessions/{sessionId}/context` | 返回 `200 SessionContextView`；已加载会话读内存权威状态，未加载持久化会话走无锁 `SessionStore` + `FrozenEnvironment` 附件离线构建（不抢写锁、不启动 `SessionOwner`） |
| **REST** | `POST /v1/sessions/{sessionId}/prune` | 请求 `PruneSessionRequest { protectRecentTokens? }`，仅 `idle` 态允许（忙时返回 `409 session_busy`）；返回 `200 PruneSessionResponse { prunedCount, savedTokens, recordSeq }` |
| **REST** | `POST /v1/sessions/{sessionId}/compact` | 请求 `CompactSessionRequest { summary?, retainedFromItemId?, instructions? }`（忙时 `409 session_busy`，非法切分点 `422 invalid_compaction_boundary`）；返回 `200 CompactSessionResponse` |
| **REST** | `GET /v1/sessions/{sessionId}/artifacts/{artifactId}`<br/>`GET /v1/sessions/{sessionId}/artifacts/{artifactId}/lines` | 已上线：前者返回原始字节流与真实 `Content-Type`；后者按 1-based `offset`/`limit` 返回 `ArtifactLinesPage`（二进制附件返回 `422 non_text_artifact`） |
| **SSE** | `context.pruned`（`ServerEventPayload::ContextPruned`） | 顶层平铺标准 `ServerEvent` 信封 + `{ anchorItemId: ItemId, trigger: ContextTrigger, prunedCount: usize, savedTokens: u64 }`（压缩完成继续复用既有 `item.completed` / `Item::Compaction`，不造重复事件） |
| **Error** | `ErrorCode::ContextOverflow`（`"context_overflow"`） | `type: "invalid_request_error"`, `retryable: false`；异步 `Run` 熔断失败时写入 `Run.error`（`RunStatus::Failed` 并经 `run.completed` 广播），同步 `POST /compact` 超限失败时返回 HTTP `422 ApiErrorEnvelope` |

---

## 六、6 组端到端具体数据格式示例

以下 6 组示例贯穿同一条会话演进链路，所有字段命名（JSON 全量 `camelCase`、枚举变体 `snake_case`、`config.toml` `snake_case`）、带前缀 ID 与 Token 算术关系均严格对齐协议定义。

### 示例 1：真正发给模型的请求格式（Anthropic vs OpenAI / DeepSeek）

> 注：控制面与日志中的模型标识使用 `<provider>/<model>`（如 `"anthropic/claude-sonnet-4-5"`），发往上游 Provider 线协议时解包为远端模型名（如 `"claude-sonnet-4-5"`）。

#### 1A. 发给 Anthropic Messages API 的实际 JSON
```json
{
  "model": "claude-sonnet-4-5",
  "max_tokens": 8192,
  "stream": true,

  "system": [
    {
      "type": "text",
      "text": "You are rpi, a coding assistant. Inspect relevant files, make focused changes..."
    },
    {
      "type": "text",
      "text": "# Project Instructions\n\n## Source: /Users/dev/rpi/AGENTS.md\n<AGENTS.md 内容...>"
    },
    {
      "type": "text",
      "text": "# Available Skills\n- rpi-rust-style: 在 rpi 工作区编写/审查 Rust 代码时使用 (path: /Users/dev/rpi/.agents/skills/rpi-rust-style/SKILL.md)\n- rpi-workflow: 架构设计与多阶段协作工作流 (path: ...)",
      "cache_control": { "type": "ephemeral" }
    }
  ],

  "tools": [
    { "name": "bash", "description": "...", "input_schema": { "...": "..." } },
    { "name": "edit", "description": "...", "input_schema": { "...": "..." } },
    { "name": "read", "description": "...", "input_schema": { "...": "..." } },
    {
      "name": "mcp__github__get_issue",
      "description": "...",
      "input_schema": { "...": "..." },
      "cache_control": { "type": "ephemeral" }
    }
  ],

  "messages": [
    {
      "role": "user",
      "content": [
        {
          "type": "text",
          "text": "<environment_context>\ncwd: /Users/dev/rpi\nos: macOS 15.3 (arm64)\nshell: /bin/zsh\npermission_mode: auto\nsandbox: workspace-write (seatbelt)\ngit_branch: main\n</environment_context>"
        },
        { "type": "text", "text": "帮我排查一下 session owner 的死锁问题" }
      ]
    },
    {
      "role": "assistant",
      "content": [
        { "type": "thinking", "thinking": "先读 owner.rs...", "signature": "EqoB..." },
        { "type": "tool_use", "id": "toolu_01", "name": "read", "input": { "path": "crates/rpi-harness/src/session/owner.rs" } }
      ]
    },
    {
      "role": "user",
      "content": [
        {
          "type": "tool_result",
          "tool_use_id": "toolu_01",
          "content": "[pruned: superseded by newer edit of crates/rpi-harness/src/session/owner.rs; original 380 lines (14.8 KB); use read(path=\"crates/rpi-harness/src/session/owner.rs\") for latest content]"
        },
        {
          "type": "text",
          "text": "<nested_instructions path=\"crates/rpi-harness/AGENTS.md\" artifact=\"artifact://art_0003\">\n修改 session owner 必须保证先 sync_data 再发事件...\n</nested_instructions>"
        }
      ]
    },
    {
      "role": "user",
      "content": [
        {
          "type": "tool_result",
          "tool_use_id": "toolu_14",
          "content": "running 42 tests\ntest session::tests::lock_order ... ok\n...",
          "cache_control": { "type": "ephemeral" }
        }
      ]
    },
    {
      "role": "user",
      "content": [
        {
          "type": "text",
          "text": "<environment_delta>\npermission_mode: auto -> read_only\nsandbox: workspace-write (seatbelt) -> read-only (seatbelt)\n</environment_delta>"
        },
        { "type": "text", "text": "先别改代码，只帮我检查其他调用方有没有类似问题" }
      ]
    }
  ]
}
```

#### 1B. 发给 OpenAI Chat / DeepSeek 兼容端点时的协议差异
- `system` 各 `SystemBlock` 按固定双换行分隔符拼接为首条 `{"role": "system", "content": "..."}`；
- 在兼容端点请求顶层附带 `"prompt_cache_key": "rpi:<session_id>"`；
- `tools` 列表排序与参数 JSON Schema 递归键序规范化完全一致；
- 历史 `assistant` 中的 `thinking` / `redacted_thinking` 块由 `transform_messages` 显式剥离并记入 `TransformReport.thinking_stripped_count`（不计入当步送模输入 Token）。

---

### 示例 2：三类上下文治理产物的标准文本格式

#### 2A. 单条工具输出超限截断（头 40% + 尾 60% + `artifact://` 回读指针）
```text
   Compiling rpi-harness v0.1.0 (/Users/dev/rpi/crates/rpi-harness)
   Compiling rpi-server v0.1.0 (/Users/dev/rpi/crates/rpi-server)
   ... (开头保留前 40%：第 1 ~ 160 行) ...

... [truncated: omitted 1,248 lines (89.2 KB); full output saved as artifact://art_0007] ...
... [hint: use read(path="artifact://art_0007", offset=161, limit=200) to inspect omitted lines] ...

error[E0502]: cannot borrow `self.state` as mutable because it is also borrowed as immutable
   --> crates/rpi-harness/src/session/owner.rs:412:9
   ... (结尾保留后 60%：第 1,409 ~ 1,648 行，完整保留末尾编译/测试报错栈) ...
```

#### 2B. 旧工具输出被 Prune 折叠后的可逆占位符
```text
// 第一梯队 Superseded（工作区文件已在磁盘且已被后续 edit/read 覆盖，不写冗余 Artifact 副本）：
[pruned: superseded by newer edit of crates/rpi-harness/src/session/owner.rs; original 380 lines (14.8 KB); use read(path="crates/rpi-harness/src/session/owner.rs") for latest content]

// 第二梯队 Aged（动态命令/MCP 输出若此前未落盘，Prune 前先原子写入 ArtifactStore）：
[pruned: old bash output (`cargo test --workspace`) cleared to save context; original 612 lines (29.1 KB); inspect via read(path="artifact://art_0004", offset=1, limit=200)]
```

#### 2C. 压缩检查点消息（Factory 5 节锚定增量摘要 + `Split-Run` 双段 + 自动提取 `WorkingSet`）
```text
<compaction_checkpoint summarized_through="itm_0037" retained_from="itm_0038" split_run="true">
## Continuation Summary
### 1. Goal & User Constraints
- 排查并修复 `SessionOwner` 在并发审批与取消时的锁顺序问题；严格保持 `sync_data` 先于事件广播，禁止绕过审批屏障。

### 2. Completed Work & Key Decisions
- 已确认死锁发生在 `owner.rs:408` 等待 `approval` 通道时仍持有状态借用；决定在 `await` 之前释放内部可变借用。

### 3. Files & Symbols
- `crates/rpi-harness/src/session/owner.rs` (`Session::handle_approval`, `Session::accept_fact`)
- `crates/rpi-harness/src/session/approval.rs` (`Approvals::request`)

### 4. Verified Results & Open Errors
- `cargo test -p rpi-harness`：41/42 通过，仅 `approval_cancel_race` 超时失败。

### 5. Current Task & Next Steps
- **Current Active User Request (Split-Run)**: "把 handle_approval 的借用顺序修掉并补一个并发取消回归测试，确认全套测试通过。"
- **Run Prefix Progress**: 已完成 `owner.rs` 初版修改并运行第一轮单测，正定位 `approval_cancel_race` 残留超时。
- **Next**: 调整 `handle_approval` 释放顺序后重跑回归测试。

## Working State (Auto-Tracked)
- Modified files: crates/rpi-harness/src/session/owner.rs
- Read files: crates/rpi-harness/src/session/state.rs, crates/rpi-harness/src/session/approval.rs
- Active skills: rpi-rust-style (/Users/dev/rpi/.agents/skills/rpi-rust-style/SKILL.md)
- Nested instructions: crates/rpi-harness/AGENTS.md (artifact://art_0003)
</compaction_checkpoint>
```

---

### 示例 3：磁盘 `events.jsonl`（Schema v4，全量 `camelCase`）关键记录摘录

完整 15 种 `LogEvent` 结构见 [../session-management/02-crate-boundaries-and-api.md](../session-management/02-crate-boundaries-and-api.md) 与 [../session-management/03-formats-and-examples.md](../session-management/03-formats-and-examples.md)：

```jsonl
{"schemaVersion":4,"recordSeq":"1","timestamp":"2026-12-20T02:00:00Z","type":"header","sessionId":"ses_01J...","cwd":"/Users/dev/rpi","workspace":{"projectId":"git:9a4f2c10e8b1","repoRoot":"/Users/dev/rpi","gitBranch":"main"},"origin":{"type":"user"},"model":{"id":"anthropic/claude-sonnet-4-5","provider":"anthropic"},"createdAt":"2026-12-20T02:00:00Z"}
{"schemaVersion":4,"recordSeq":"2","timestamp":"2026-12-20T02:00:00Z","type":"environment_snapshot","model":{"id":"anthropic/claude-sonnet-4-5","contextWindow":200000,"maxOutputTokens":8192},"runtime":{"os":"macOS 15.3 (arm64)","shell":"/bin/zsh","permissionMode":"auto","sandbox":"workspace-write (seatbelt)","gitBranch":"main"},"snapshotArtifactId":"art_0000","instructionCount":1,"skillCount":2,"toolCount":13}
{"schemaVersion":4,"recordSeq":"4","timestamp":"2026-12-20T02:00:01Z","type":"history_node","node":{"id":"itm_0001","runId":"run_0001","stepIndex":1,"createdAt":"2026-12-20T02:00:01Z","kind":"user","delivery":"prompt","parts":[{"type":"text","text":"帮我排查一下 session owner 的死锁问题"}]}}
{"schemaVersion":4,"recordSeq":"7","timestamp":"2026-12-20T02:00:04Z","type":"history_node","node":{"id":"itm_0003","parentId":"itm_0002","runId":"run_0001","stepIndex":1,"createdAt":"2026-12-20T02:00:04Z","kind":"tool_result","callId":"toolu_01","toolName":"read","origin":"builtin","isError":false,"content":"1: use crate::...","truncated":false,"originalBytes":15155,"originalLines":380,"targetPath":"crates/rpi-harness/src/session/owner.rs","discoveredInstructions":[{"path":"crates/rpi-harness/AGENTS.md","sha256":"e3b0c442...","artifactId":"art_0003"}]}}
{"schemaVersion":4,"recordSeq":"8","timestamp":"2026-12-20T02:00:05Z","type":"step_completed","summary":{"stepIndex":1,"runId":"run_0001","sessionId":"ses_01J...","status":"completed","modelId":"anthropic/claude-sonnet-4-5","finishReason":"tool_calls","itemIds":["itm_0002"],"retryCount":0,"startedAt":"2026-12-20T02:00:01Z","completedAt":"2026-12-20T02:00:05Z","usage":{"inputTokens":6420,"outputTokens":310,"cacheReadTokens":0,"cacheWriteTokens":6180,"totalTokens":6730}},"headBefore":"itm_0001","context":{"prefixHash":"sha256:4c8e...","budgetSource":"estimated","inputTokens":6380,"breakdown":{"system":2230,"tools":3950,"history":200},"prunedCount":0,"thinkingStrippedCount":0}}
{"schemaVersion":4,"recordSeq":"28","timestamp":"2026-12-20T02:03:12Z","type":"context_pruned","anchorNodeId":"itm_0021","trigger":"auto","targets":[{"nodeId":"itm_0003","callId":"toolu_01","reason":"superseded","savedTokens":4200}]}
{"schemaVersion":4,"recordSeq":"60","timestamp":"2026-12-20T02:08:40Z","type":"history_node","node":{"id":"itm_0044","parentId":"itm_0043","runId":"run_0008","stepIndex":12,"createdAt":"2026-12-20T02:08:40Z","kind":"compaction","trigger":"auto","isSplitRun":true,"summarizedThrough":"itm_0037","retainedFrom":"itm_0038","summary":"### 1. Goal & User Constraints\n...","workingSet":{"modifiedFiles":["crates/rpi-harness/src/session/owner.rs"],"readFiles":["crates/rpi-harness/src/session/state.rs","crates/rpi-harness/src/session/approval.rs"],"activeSkills":["rpi-rust-style"],"nestedInstructions":["crates/rpi-harness/AGENTS.md"]},"tokensBefore":92400,"tokensAfter":19850}}
```
> **树拓扑校验不变量**：如第 7 行 `itm_0044`（`CompactionNode`）所示，压缩节点追加在压缩前分支头 `itm_0043` 之后（`parentId: "itm_0043"`），`retainedFrom`（`"itm_0038"`）必须是压缩前有效路径上已存在的节点，且 `summarizedThrough`（`"itm_0037"`）紧邻在其前一位、切分点前无未闭合 `ToolCall`。

---

### 示例 4：会话自包含目录与 `artifacts/` 附件编排

```text
$RPI_HOME/sessions/ses_01J.../
├── events.jsonl              # Schema v4 主日志（唯一真相源，活跃加载时持有独占 flock）
├── meta.json                 # ~600B 派生名片侧车（含 eventsLen 校验戳，缺失或失配自动回退回放）
├── artifacts/
│   ├── art_0000.json         # FrozenEnvironment（基础提示 + AGENTS.md 原文 + Skills + 含 Schema 排序工具表）
│   ├── art_0002.png          # 用户输入或 MCP 返回图片的原始二进制（JSONL 绝不内联 base64）
│   ├── art_0003.txt          # 首次触达子目录时冻结的 crates/rpi-harness/AGENTS.md 原文
│   └── art_0007.txt          # 工具超限截断或 Prune 前保留的完整原始输出（供 read("artifact://...") 回读）
└── backups/
    └── tail-20261220T023000Z.jsonl
```

---

### 示例 5：同源观测接口 `GET /v1/sessions/{sessionId}/context` 返回 JSON（`SessionContextView`）

以 200k 模型（`maxOutputTokens = 8192`，按公式 `safetyReserveTokens = (200000 * 0.10).clamp(4000, 20000) = 20000`，`usableInputTokens = 200000 - 8192 - 20000 = 171808`）为例：

```json
{
  "sessionId": "ses_01J...",
  "loaded": true,
  "modelId": "anthropic/claude-sonnet-4-5",
  "headItemId": "itm_0025",
  "recordSeq": "34",
  "prefixHash": "sha256:4c8e91ab...",

  "budget": {
    "contextWindow": 200000,
    "maxOutputTokens": 8192,
    "safetyReserveTokens": 20000,
    "usableInputTokens": 171808,
    "currentInputTokens": 48210,
    "source": "provider_anchored",
    "utilization": 0.281,
    "pruneAtTokens": 111675,
    "compactAtTokens": 146036,
    "lastStepCache": {
      "cacheReadTokens": 41200,
      "cacheWriteTokens": 1840,
      "hitRate": 0.89
    }
  },

  "breakdown": {
    "systemBase": 420,
    "instructions": 1430,
    "skillsCatalog": 380,
    "toolsBuiltin": 2100,
    "toolsExtension": 0,
    "toolsMcp": 1850,
    "compactionSummary": 0,
    "runtimeContext": 190,
    "userMessages": 640,
    "assistantText": 4100,
    "assistantThinking": 2800,
    "toolResults": 34300
  },

  "system": [
    { "kind": "base", "tokens": 420, "bytes": 1620, "text": "You are rpi..." },
    { "kind": "agents_md", "path": "/Users/dev/rpi/AGENTS.md", "tokens": 1430, "bytes": 5120, "text": "# rpi Agent Guide..." },
    { "kind": "skills_catalog", "count": 2, "tokens": 380, "bytes": 1490, "cacheBreakpoint": true }
  ],

  "tools": {
    "totalCount": 13,
    "totalTokens": 3950,
    "cacheBreakpoint": true,
    "groups": [
      { "origin": "builtin", "count": 7, "tokens": 2100, "names": ["bash", "edit", "find", "grep", "ls", "read", "write"] },
      { "origin": "mcp", "server": "github", "count": 6, "tokens": 1850, "names": ["mcp__github__get_issue", "..."] }
    ]
  },

  "nodes": [
    {
      "itemId": "itm_0001",
      "nodeKind": "user",
      "delivery": "prompt",
      "status": "full",
      "tokens": 42,
      "preview": "帮我排查一下 session owner 的死锁问题"
    },
    {
      "itemId": "itm_0002",
      "nodeKind": "assistant",
      "status": "full",
      "tokens": 680,
      "thinkingStatus": "retained",
      "toolCalls": ["read"]
    },
    {
      "itemId": "itm_0003",
      "nodeKind": "tool_result",
      "toolName": "read",
      "origin": "builtin",
      "status": "pruned",
      "pruneReason": "superseded",
      "tokens": 36,
      "originalTokens": 4236
    },
    {
      "itemId": "itm_0018",
      "nodeKind": "tool_result",
      "toolName": "bash",
      "origin": "builtin",
      "status": "truncated",
      "tokens": 3200,
      "originalBytes": 121240,
      "originalLines": 1648,
      "artifactId": "art_0007"
    }
  ]
}
```

---

### 示例 6：`config.toml` 的 `[context]` 配置节规范

4 个窗口区间参数**缺省按模型窗口比例自动计算并带上下限 `clamp` 兜底**（适配 32k ~ 1M 模型，详见 [02-long-context-strategy.md 第三节](./02-long-context-strategy.md#三窗口预算与-token-感知模型)）。`[context]` 支持在宿主 `$RPI_HOME/config.toml`、`--config` 及已信任项目的 `<cwd>/.rpi/config.toml` 中声明（未信任仓库整份跳过 `.rpi/config.toml`；所有数值受引擎硬安全上界约束）：

```toml
[context]
# 开启 Anthropic 3 断点缓存 / OpenAI prompt_cache_key（默认 true）
prompt_caching = true
# 原生 Anthropic 端点可选优先启用服务端 Context Editing（clear_tool_uses / clear_thinking，默认 false）
provider_context_editing = false

# Layer 1：两级工具输出进入上下文的上限（覆盖 Builtin / Extension / MCP），超限原子存 ArtifactStore
tool_output_max_bytes = 32768       # 单条工具输出上限（默认 32 KB）
tool_output_max_lines = 400         # 单条工具输出行数上限（默认 400 行）
step_tool_output_max_bytes = 98304  # 单步并行多工具总输出聚合上限（默认 96 KB）

# Layer 2：缓存感知批量清理旧工具输出（零 LLM）
auto_prune = true
prune_trigger_ratio = 0.65          # 占用达到可用输入空间的 65% 时评估清理
# 以下区间参数缺省按「窗口比例 + clamp 上下限」自动计算，也可显式填写绝对 token 数覆盖：
# prune_protect_recent_tokens = 24000  # Prune 近期热保护窗，缺省 (usable * 0.20).clamp(8_000, 40_000)
# prune_min_reclaim_tokens = 12000     # 最小净回收门槛，缺省 (usable * 0.12).clamp(4_000, 20_000)
# cache_ttl_seconds = 300              # 冷缓存判定空闲阈值（默认 300s）

# Layer 3：Cache-Safe 结构化总结压缩
auto_compact = true
compact_trigger_ratio = 0.85        # 占用达到可用输入空间的 85% 时触发压缩
# compact_keep_recent_tokens = 16000   # 压缩尾部原文保留长度，缺省 (usable * 0.15).clamp(6_000, 24_000)
# safety_reserve_tokens = 20000        # 防撞墙安全缓冲，缺省 (context_window * 0.10).clamp(4_000, 20_000)
```

---

## 七、全仓瘦身与零兼容清理清单（Codebase Slimming）

遵循 `AGENTS.md` **零历史包袱**铁律，不做废弃字段兼容或新旧双函数并存，在 4 个阶段落地过程中一次性清理以下遗留代码：

### 1. 整文件 / 整符号直接删除的冗余模块

| 目标文件 / 符号 | 为什么是历史包袱 | 瘦身动作 |
| :--- | :--- | :--- |
| `crates/rpi-harness/src/prompt.rs`<br/>`crates/rpi-harness/src/projection.rs`<br/>`crates/rpi-harness/src/compaction.rs` | 旧裸字符串拼接（混入 `cwd` 且含过时 `"cwd is not a sandbox"`）、过渡态 `ContextProjection` / `same_committed_messages`、旧 JSON 字节版 `AutoCompact` | **整文件删除**，统一收口至 `crates/rpi-harness/src/context/{mod,build,budget,govern}.rs` |
| `crates/rpi-harness/src/tools/output.rs`（`OutputCapture` / `CapturedOutput`）及 `files::result()` 截断包装 | 仅服务内置工具且把临时文件散落到 `/tmp/rpi-output-*`；各内置工具重复传 `max_output_bytes` | **整文件删除**；`bash` 仅保留 `16 MiB` 有界流式读取上限防 OOM，统一由两阶段工具出口治理并写入 `ArtifactStore`；`tempfile` 从 `rpi-harness` 正式依赖移入 `dev-dependencies` |
| `crates/rpi-harness/src/session/input.rs` 的 `"rpi.input"` 信封 & `plain_message` / `plain_messages` | Schema v3 直接持久化 `AgentMessage` 时的历史妥协，导致 `policy.rs` 与 `owner.rs` 处处套壳/剥壳 `AgentMessage::Custom { kind: "rpi.input" }` | **彻底拆除** `"rpi.input"` 包装与全仓 `plain_message` 剥壳垫片，改为 `SessionOwner` 按 `run_id` 直接关联已受理输入元数据 |
| `crates/rpi-harness/src/policy.rs::unique_history_ids` | 与 `crates/rpi-ai/src/transform/mod.rs` 的 `call_id` 合法化与重映射逻辑重复 | **删除**，统一由 `rpi_ai::transform_messages` 单点完成全局去重与合法化 |
| `crates/rpi-harness/src/execution.rs::model_messages_bytes`、`Request::Compact { budget: usize }`、`Command::{Projection, PromptSnapshot}` | 旧字节预算与过渡态快照命令 | **直接删除**，统一收口为 `Command::Context`（返回 `SessionContextView`）与 `context::govern` |

### 2. 直接替换、零别名保留的跨 Crate 接口收敛

| Crate | 直接移除的旧字段 / 双轨定义 | 替换后的单一权威形态 |
| :--- | :--- | :--- |
| **`rpi-protocol`** | `CreateSessionRequest.{context_budget, auto_compact}` | 上移单点定义 `BudgetSource`、`PruneReason`；新增 `ErrorCode::ContextOverflow`、`SessionContextView`、`PruneSessionRequest/Response`、`ServerEventPayload::ContextPruned`；刷新 OpenAPI 3.1 |
| **`rpi-ai`** | `Context.system_prompt: Option<String>`；`Model` 的 `Option<u32>` 窗口字段 | `Context { system: Vec<SystemBlock>, messages, tools, cache: CacheHints }`；`Model.{context_window, max_output_tokens}: Option<u64>`；单一 `transform_messages()` 返回 `TransformedMessages { messages, report }` |
| **`rpi-agent`** | `AgentContext` 的裸 `system_prompt: Option<String>` | 直接透传 `system: Vec<SystemBlock>` 与 `cache: CacheHints`；`AgentHooks` 补默认透传的 `after_tool_batch` |
| **`rpi-session`** | `SessionState::last_step_usage()`、`ModelWindowSnapshot.context_window: u64`、私有重复 `BudgetSource`/`PruneReason` | `SessionState::last_step_telemetry() -> Option<&LastStepTelemetry>`、窗口基线 `EnvironmentSnapshot` 访问器、`ModelWindowSnapshot.context_window: Option<u64>`、复用 `rpi_protocol::{BudgetSource, PruneReason}` |
| **`rpi-config`** | `DefaultsConfig.{context_budget, auto_compact}`、`SessionDefaultsLayer` 与 `ResolvedSessionDefaults` 对应字段 | 统一为 `[context]`（`ContextSectionConfig` → `ContextConfig`），不留 serde alias |
| **`rpi-harness`** | `WorkspaceOptions.{max_output_bytes, context_budget, auto_compact}` | 收敛为单一字段 `WorkspaceOptions.context: ContextOptions` |
| **`rpi-server`** | `ServerConfig.{default_context_budget, default_auto_compact}` | 注入 `ContextOptions`，提供在线/离线同源 `GET /context` 与 `POST /prune` |
| **`apps/rpi-cli`** | `apps/rpi-cli/src/command.rs` 中带 `#[allow(dead_code)]` 的死字段 | 删除无用字段与 `#[allow(dead_code)]`，接入 `/context` 与 `/prune` |
| **`apps/rpi-desktop`** | `apps/rpi-desktop/ui/src/analytics/contextMetrics.ts`（1,400+ 行）中的前端正则 CJK/ASCII Token 估算与手拼提示词猜测 | **大幅瘦身**，直接消费 `GET /v1/sessions/{sessionId}/context` 返回的 `SessionContextView`，前端仅保留纯视图与图表格式化 |

### 3. 文档资产收敛（Phase 4 收尾必检）
- 删除已落地且与真相源重复的过时过程计划稿（如 `docs/permission-approval/plans/plan-01..06`）；
- 全部 4 个 Phase 落地完成后，将最终定稿契约合入 `docs/architecture.md`、`docs/api.md` 及对应 crate `README.md`，消除过程文档冗余，保持全仓真相源高密度、零冲突。
