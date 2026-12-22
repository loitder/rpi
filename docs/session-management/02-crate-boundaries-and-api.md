# `rpi-session` 与 `rpi-harness` 重构边界及对外 API 规范

本文定义工作区从 9 Crates 演进为 **10 Crates** 后，新增独立水平组件 **`crates/rpi-session`** 与瘦身重构后的 **`crates/rpi-harness`** 之间的职责边界、现有 37 个文件迁移去向、完整核心结构体与对外 Rust API、控制面配置/查询升级、三方协作时序以及多进程并发锁机制。

> 本文是 **`crates/rpi-session` 数据结构与对外 API 的唯一真相源**，严格遵守 [01-concepts-and-architecture.md](./01-concepts-and-architecture.md) 的统一词汇（`LogRecord`/`LogEvent`、`HistoryNode`、`head`、`SessionLog`/`ArtifactStore`/`SessionStore`/`SessionOwner`/`Runtime`）以及 [`rpi-rust-style`](../../.agents/skills/rpi-rust-style/SKILL.md) 约定（错误集中在 `src/error.rs`、配置统一 `*Options`、零空壳包装）。

---

## 一、10-Crate 依赖拓扑与编译器级红线

```mermaid
flowchart TB
    CLI["apps/rpi-cli\n纯客户端（零直连引擎与存储）"]
    Client["crates/rpi-client\nRpiClient / LocalClient / HttpClient / Daemon"]
    Server["crates/rpi-server\nServerHost / ServerCore / HTTP+SSE / LRU"]
    Harness["crates/rpi-harness\n活体执行引擎：Runtime / SessionOwner\nbuild_session_context 与治理 / Approvals / Tools / MCP / Skills"]
    Agent["crates/rpi-agent\n内存态 Run -> Step 循环"]
    AI["crates/rpi-ai\nOpenAI / Anthropic 流式与缓存"]
    Session["crates/rpi-session（新独立组件）\nSchema v4 日志 / 独占锁 / 状态机 / 对话树\nArtifactStore / meta.json / SessionStore / 运维"]
    Policy["crates/rpi-policy\n纯内存策略与 OS 沙箱"]
    Config["crates/rpi-config\n唯一配置与本机状态读盘"]
    Proto["crates/rpi-protocol\n领域模型 / ID / 事件 / 错误 / OpenAPI"]

    CLI --> Client
    CLI --> Config
    CLI -.本地宿主 / serve.-> Server
    Client --> Server
    Server --> Harness
    Server --> Session
    Harness --> Agent --> AI
    Harness --> Policy
    Harness --> Session
    Config --> Policy
    Session --> Proto
    Harness --> Proto
    Server --> Proto
    Client --> Proto
```

### 3 条硬边界（由 `Cargo.toml` 编译器强制保证）
1. **`crates/rpi-session` 极简纯同步内核**：仅依赖 `rpi-protocol`、`serde`、`serde_json`、`thiserror`、`tempfile`、`sha2`；**零 `rpi-ai`、零 `rpi-agent`、零 `rpi-policy`、零 `rpi-config`、零 `tokio`**。异步宿主在边界按需包 `spawn_blocking` 调用。
2. **`crates/rpi-harness` 只管活体执行与上下文引擎**：不再直接操作日志文件锁、JSONL 编解码、`meta.json` 或离线扫描，全部通过 `rpi-session` API。
3. **`crates/rpi-server` 线上/线下清晰分流**：已加载会话走 `rpi-harness::Runtime`；未加载会话的列表、检索、历史、树、附件、Fork、离线元数据更新、删除、GC/Export/Repair 直调 `rpi-session::SessionStore`（离线 `GET /context` 将 `SessionStore::read_state` 与 `ArtifactStore` 交给 `rpi-harness::context::inspect_offline`，保证在线/离线 100% 同源）。
   - 同时因为 `apps/rpi-cli` 不直连 `rpi-session`，所有检索、前缀解析、剪枝、附件读取、GC/Export/Repair 均经 `rpi-server` HTTP API 与 `rpi-client`（`LocalClient` / `HttpClient`）暴露，确保 Daemon 与 `--embedded` 语义完全等价。

---

## 二、`crates/rpi-harness` 现有 37 文件重构去向全量映射

| 现状路径（行数） | 重构去向 | 处置说明 |
| :--- | :--- | :--- |
| `session/persistence.rs` (263) | **`rpi-session::storage`** | 升级为 Schema v4 单会话目录、`events.jsonl` 独占锁与尾行备份截断 + `meta.json` 原子读写 |
| `session/record.rs` (154) | **`rpi-session::record`** | 升级为 Schema v4 `LogRecord`（行 1 `Header` + 15 种可追加 `LogEvent`），剥离 `rpi_ai::ToolCall` 依赖 |
| `session/state.rs` (1731) | **`rpi-session::state`** | 剥离 `AgentMessage`/`ToolResultMessage`，沉淀为确定性状态机 + 崩溃逻辑恢复 + 协议视图投影 |
| `session/identity.rs` (66) | **`rpi-session::identity`** | 成为全仓唯一 ID 生成器（删除 `rpi-server/src/core/mod.rs` 重复实现），新增 `WorkspaceIdentity` 探测 |
| `projection.rs` (236) | **`rpi-session::tree` + `node`** | 迁移并升级为 4 变体 `HistoryNode` 与 `SessionTree`（`cursor` 统一更名为 `head`）；删除旧 `ContextProjection` |
| `store.rs` (792) | **`rpi-session::store`** | 拆为 `mod.rs`（`meta.json` O(1) 列举/检索/前缀解析/分页）、`fork.rs`、`ops.rs`（离线更新/删除/GC/导出/修复） |
| `prompt.rs` (69) + `compaction.rs` (156) | **重构为 `rpi-harness::context/`** | 拆为 `build.rs`、`budget.rs`、`govern.rs`；删除旧字节预算与裸字符串拼接 |
| `session/owner.rs` (2025) | **留在 `rpi-harness::session::owner`** | 大幅瘦身（预计 ~700 行）：所有写盘、锁、Draft 物化与状态校验委托 `rpi_session::SessionLog` |
| `session/handle.rs`, `command.rs`, `view.rs`, `approval.rs`, `input.rs` | **留在 `rpi-harness::session`** | `input.rs` 改用 `ArtifactStore` 外置图片为 `ArtifactId`；其余职责不变 |
| `runtime.rs` (284) | **留在 `rpi-harness::runtime`** | 修复 `tasks` 泄漏（`Vec` → `BTreeMap<SessionId, Arc<SessionTask>>`），提供活跃/空闲/Draft 会话查询 |
| `execution.rs`, `display.rs`, `policy.rs`, `run_policy.rs` | **留在 `rpi-harness`** | `execution.rs` 接入每步 `context::build_session_context` 与 `ContextOverflow` 应急恢复钩子 |
| `permissions/*`, `tools/*`, `mcp/*`, `extensions.rs`, `skills.rs`, `resources.rs`, `options.rs`, `error.rs` | **留在 `rpi-harness`** | `tools/output.rs` 升级为全工具统一截断出口，通过 `ArtifactStore` 覆盖 Builtin/Extension/MCP |

---

## 三、`crates/rpi-session` 模块结构、核心结构体与对外 Rust API

> **设计克制原则（为什么长这样）**：
> 1. **绝不重复造轮子**：`SessionId`/`RunId`/`ItemId`/`ApprovalId`/`Sequence`/`Timestamp`/`Usage`/`Run`/`Item`/`StepSummary`/`ApprovalRequest`/`InputDelivery`/`ArchivedFilter`/`RecoverySummary`/`SortOrder`/`ListPage`/`PageQuery` 全部直接复用 `rpi-protocol`，不另造内部镜像类型。
> 2. **消灭非法状态与双份冗余**：
>    - `cwd` 只存顶层唯一一份，`WorkspaceIdentity` 不再重复存 `cwd`；
>    - 会话血缘只存 `origin: SessionOrigin`，`SessionKind` 仅作派生分类与查询过滤（杜绝 `kind=primary` 配 `origin=subagent` 的非法状态）；
>    - 存储形态全仓统一用 3 态枚举 `SessionStorage`（`memory | draft | persisted`），同时取代旧 `PersistenceMode` 与 `ephemeral` + `materialized` 双 bool；
>    - `Header` 在类型层与可追加 `LogEvent` 分离，编译期杜绝向活跃日志误提交第二个 `Header`；
>    - `SessionMetadataPatch` 采用精确三态补丁（`TitleUpdate` / `ArchiveUpdate` / `Option<BTreeMap>`），消除「未修改」与「清空/取消归档」歧义；
>    - 树节点复用 `ItemId`（`itm_*`），并由 `SessionTree` 维护 `item_to_node` 反向索引，确保任意 UI 卡片 `ItemId` 均可正确定位到所属树节点。
> 3. **全仓 JSON 100% 统一 `camelCase`**：所有 JSON 载体（HTTP API、SSE、OpenAPI、`events.jsonl`、`meta.json`、冻结环境快照）结构体字段一律 `#[serde(rename_all = "camelCase")]`，枚举 tag 与变体统一 `snake_case`（仅 `config.toml` 遵循 TOML 惯例使用 `snake_case`）。零包装转换，且彻底消灭同一 JSON 内大小写混搭。`Sequence` 全仓统一序列化为十进制字符串（如 `"1"`）防 JS 精度丢失。

### 3.1 内部模块结构

```text
crates/rpi-session/
├── Cargo.toml             # 仅依赖 rpi-protocol, serde, serde_json, thiserror, tempfile, sha2
└── src/
    ├── lib.rs             # 统一重导出公共类型、SessionLog、SessionStore、ArtifactStore、StoreError
    ├── error.rs           # 集中定义 StoreError
    ├── identity.rs        # 唯一 ID 生成器 + detect_workspace_identity (Git 根/project_id)
    ├── node.rs            # 4 变体强类型 HistoryNode、StoredPart、AssistantBlock、WorkingSet
    ├── record.rs          # Schema v4 LogRecord 信封（第 1 行 Header + 15 种可追加 LogEvent）
    ├── tree.rs            # SessionTree（head 指针、item_to_node 反向解析、祖先链、压缩边界、有效 Prune 判定）
    ├── state.rs           # SessionState（validate / apply / 崩溃逻辑恢复 / protocol 视图投影）
    ├── storage.rs         # FileLog 独占锁、events.jsonl、尾行备份截断、SessionMeta (meta.json)
    ├── artifacts.rs       # ArtifactStore（原子写入文本/JSON/图片与按行分页/二进制读取，支持内存配额）
    ├── log.rs             # SessionLog（单写入者统一入口：Memory / Draft / Persisted）
    └── store/
        ├── mod.rs         # SessionStore（无锁只读查询、meta.json O(1) 扫描、前缀解析、分页）
        ├── fork.rs        # fork（祖先链 + 最新环境快照 + 有效 Prune + 依赖附件硬链接/拷贝）
        └── ops.rs         # update_metadata / delete / gc / export / repair
```

---

### 3.2 共享协议层新增与演进类型（`crates/rpi-protocol`）

这些类型同时穿过 HTTP/OpenAPI、SDK、`rpi-session` 与 `rpi-harness`，归属 `crates/rpi-protocol` 单点定义：

```rust
// --- 1. 新增带前缀附件 ID（复用现有 define_prefixed_id! 宏，严防路径穿越）---
// 格式：^art_[A-Za-z0-9_-]+$（例如 "art_0001"）
pub struct ArtifactId(String);

// --- 2. 项目归属身份（与顶层 cwd 正交，绝不重复存 cwd）---
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIdentity {
    /// 稳定项目指纹：Git 仓库取 `git:<root_commit_12>`（空仓库回退 repo_root sha256_12）；
    /// 非 Git 目录取 `dir:<sha256_12(canonical_cwd)>`。用于跨子目录/Worktree 聚合会话。
    pub project_id: String,
    /// Git 仓库根目录（非 Git 目录为 None）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    /// 最近观测到的 Git 分支名（展示与过滤提示，不作为强约束）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

// --- 3. 唯一血缘真相源（取代旧的裸 parent_session_id）---
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionOrigin {
    /// 用户直接创建的主会话。
    #[default]
    User,
    /// 从已有会话的指定节点分叉出的独立主会话。
    Fork {
        #[serde(rename = "sourceSessionId")]
        source_session_id: SessionId,
        #[serde(rename = "sourceItemId", default, skip_serializing_if = "Option::is_none")]
        source_item_id: Option<ItemId>,
    },
    /// 由父会话某次 Run/工具调用派生的子会话（默认在主列表折叠隐藏）。
    Subagent {
        #[serde(rename = "parentSessionId")]
        parent_session_id: SessionId,
        #[serde(rename = "parentRunId")]
        parent_run_id: RunId,
        #[serde(rename = "parentCallId")]
        parent_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
    },
}

/// 派生角色分类与查询过滤枚举（不单独落盘，完全由 `SessionOrigin::kind()` 决定）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    #[default]
    Primary,
    Subagent,
}

impl SessionOrigin {
    #[must_use]
    pub const fn kind(&self) -> SessionKind {
        match self {
            Self::User | Self::Fork { .. } => SessionKind::Primary,
            Self::Subagent { .. } => SessionKind::Subagent,
        }
    }
}

// --- 4. 标题来源（防止后台 auto_title 覆盖用户手动重命名）---
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    Fallback, // 首条用户输入确定性截断（0 延迟立即可见）
    Auto,     // 可选后台轻量总结
    User,     // 用户显式命名或 rename，永不自动覆盖
}

// --- 5. 存储形态（3 态互斥，同时取代旧 `PersistenceMode` 与 `ephemeral`+`materialized` 双 bool）---
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionStorage {
    Memory,    // 纯内存临时会话（如 `rpi run --ephemeral`），永不写盘
    #[default]
    Draft,     // 延迟物化草稿（在内存中存在，尚未建目录，关闭即零残留释放）
    Persisted, // 已在磁盘物化为 `ses_xxx/` 目录
}

// --- 6. `Session`、`CreateSessionRequest`、`ModelInfo`、`SessionTreeNode` 协议演进 ---
// • `CreateSessionRequest.persistence` 直接复用 `Option<SessionStorage>`（删除旧 `PersistenceMode`）；
// • `ModelInfo.context_window` / `max_output_tokens` 统一为 `Option<u64>`（与 `Usage` / `ModelWindowSnapshot` 位宽一致）；
// • `CompactSessionRequest` 补齐 `pub instructions: Option<String>`（可选聚焦指令，与 `summary?` / `retained_from_item_id?` 并列）；
// • `Session` 移除裸 `parent_session_id`（由 `origin` 完整取代），新增：
//     pub origin: SessionOrigin,
//     pub workspace: WorkspaceIdentity,
//     pub storage: SessionStorage,                  // 与现有 `loaded: bool` 正交配合
//     pub title_source: Option<TitleSource>,
//     pub run_count: u64,
//     pub item_count: u64,                          // 当前活跃分支投影出的 UI `Item` 总数
//     pub active_subscribers: usize,                // 在线 SSE 监听数（未加载时为 0）
//     pub last_message_preview: Option<String>,     // ≤120 字符单行摘要，供列表展示
// • `SessionTreeNode` 升级（取代旧的 `item_type: String` 与单数 `item: Option<Item>`）：
//     pub item_id: ItemId,                          // 对应 HistoryNode.id
//     pub parent_item_id: Option<ItemId>,
//     pub node_kind: TreeNodeKind,                  // user | assistant | tool_result | compaction
//     pub run_id: Option<RunId>,
//     pub step_index: Option<usize>,
//     pub on_active_path: bool,
//     pub created_at: Timestamp,
//     pub preview: Option<String>,                  // ≤120 字符单行预览，供 /tree 面板零展开渲染
//     pub items: Vec<Item>,                         // includeItems=true 时填充该节点投影出的全部 Item（Assistant 可含多张卡片）

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TreeNodeKind {
    User,
    Assistant,
    ToolResult,
    Compaction,
}

// --- 7. 上下文治理触发来源（全仓统一，合并原 CompactionTrigger 与 PruneTrigger）---
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextTrigger {
    Auto,
    Manual,
    OverflowRecovery,
}

// --- 8. 文本附件按行分页响应（GET /v1/sessions/{id}/artifacts/{artId}/lines）---
// 说明：`offset` 为 1-based 起始行号；`lines` 返回原始行文本（不含预拼接行号前缀），行号展示交给客户端。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ArtifactLinesPage {
    pub artifact_id: ArtifactId,
    pub media_type: String,
    pub total_bytes: u64,
    pub total_lines: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub lines: Vec<String>,
}

// --- 9. 统一分页查询、剪枝与运维控制面 DTO（保障 LocalClient / HttpClient 等价）---
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PageQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PruneSessionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_recent_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PruneSessionResponse {
    pub pruned_count: usize,
    pub saved_tokens: u64,
    pub record_seq: Sequence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResolveSessionPrefixResponse {
    pub session_id: SessionId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Markdown,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExportedSession {
    pub session_id: SessionId,
    pub format: ExportFormat,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GcOptions {
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_than_days: Option<u32>,         // 仅针对已归档会话，绝不删除未归档或持锁会话
    #[serde(default)]
    pub clean_orphan_tmp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_backups_older_than_days: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub dry_run: bool,
    pub removed_sessions: Vec<SessionId>,
    pub skipped_locked: Vec<SessionId>,
    pub removed_orphan_tmp_files: usize,
    pub removed_backup_files: usize,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum RepairTarget {
    One {
        #[serde(rename = "sessionId")]
        session_id: SessionId,
    },
    All,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RepairReport {
    pub scanned: usize,
    pub rebuilt_meta: Vec<SessionId>,
    pub truncated_tails: Vec<(SessionId, u64)>,
    pub skipped_locked: Vec<SessionId>,
    pub corrupt: Vec<(SessionId, String)>,
}

// --- 10. SSE `ServerEvent` 增量对齐 ---
// • 新增 `context.pruned`（携带 `prunedCount`、`savedTokens`、`trigger`）；
// • 压缩完成统一通过既有 `item.completed`（`Item::Compaction`）广播，不另造重复的 `context.compacted` 事件。
```

> **如何区分 `loaded` 与 `storage`？**
> - `loaded: true,  storage: Memory` → 纯内存临时会话（关掉就没）；
> - `loaded: true,  storage: Draft` → TUI 刚打开的草稿（发首条消息时转为 `Persisted`，直接退出零残留）；
> - `loaded: true,  storage: Persisted` → 活跃持锁的持久化会话；
> - `loaded: false, storage: Persisted` → 磁盘休眠会话（无锁只读，`open` 后变为 `loaded: true`）。

---

### 3.3 对话树 4 变体节点（`crates/rpi-session/src/node.rs`）

对话树由不可变的 `HistoryNode` 经 `parent_id` 串成。**为什么复用 `ItemId` 而不造新 `NodeId`，又如何解决 UI 子卡片寻址？**
- 用户消息、工具结果、压缩节点在树节点与 UI `Item` 之间是 1:1 的；唯独一次 `Assistant` 推理可能同时产出 `[思考, 文本, 工具调用A, 工具调用B]`——在树上它是不可拆分的 1 个节点（用 `id` 标识，也是分叉/压缩的最小粒度），投射到 UI 时按 `item_ids` 拆成多张独立 `Item` 卡片；
- 为避免前端对着某张 UI 卡片（如 `Assistant` 的文本/工具卡片 `itm_000003`/`itm_000004`）点击 `fork` 或 `checkout` 时找不到树节点，`SessionTree` 维护反向索引 `item_to_node: BTreeMap<ItemId, ItemId>` 并提供 `resolve_node_id(&self, id: &ItemId)`，自动归一化到所属 `HistoryNode`（若目标是已完成工具调用卡片，分叉时可按边界校验避免截断在未闭合 `ToolCall` 上）。

```rust
/// 对话树不可变节点（公共头 + 4 变体强类型载荷，零 rpi-ai/rpi-agent 依赖；全量 camelCase JSON）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryNode {
    /// 节点唯一标识（复用 `itm_*` 体系）。
    pub id: ItemId,
    /// 父节点 ID；根节点为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<ItemId>,
    /// 产生该节点的 Run（Fork 继承节点或手动 Compaction 为 None）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// 产生该节点的 1-based Step 序号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    pub created_at: Timestamp,
    #[serde(flatten)]
    pub kind: NodeKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    User(UserNode),
    Assistant(AssistantNode),
    ToolResult(ToolResultNode),
    Compaction(CompactionNode),
}

// --- 变体 1：用户输入节点（取代旧 Custom("rpi.input")，直接复用 InputDelivery + 可选 SkillRef）---
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserNode {
    /// 直接复用 `rpi_protocol::InputDelivery`（`prompt` | `steer` | `follow_up`），与 `skill` 正交。
    pub delivery: InputDelivery,
    /// 若来自运行中排队的 steer/follow_up，记录入队 ID 以便去重追踪。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
    pub parts: Vec<StoredPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillRef>,
    /// 本轮前发生变化的动态环境字段（如 git 分支、权限模式变更），随节点持久化保证回放精确。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_delta: Option<EnvDelta>,
}

/// 持久化内容片段（图片先原子写 `artifacts/`，日志只存 `ArtifactId`，绝不内联 base64）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StoredPart {
    Text { text: String },
    #[serde(rename_all = "camelCase")]
    Image {
        artifact_id: ArtifactId,
        media_type: String,
        bytes: u64,
    },
    #[serde(rename_all = "camelCase")]
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_type: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillRef {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvDelta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
}

// --- 变体 2：模型回复节点（保留原始来源与思考签名，供跨模型适配）---
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantNode {
    pub origin: ModelOrigin,
    pub content: Vec<AssistantBlock>,
    /// 每个 tool_call 的受信任注册来源（call_id -> ToolOrigin），与模型输出分离防伪造。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_origins: BTreeMap<String, ToolOrigin>,
    /// 投射到 UI 视图时拆分出的有序 ItemId 列表（对应思考/文本/各工具卡片）。
    #[serde(default)]
    pub item_ids: Vec<ItemId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOrigin {
    pub provider: String,
    pub api: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantBlock {
    Text { text: String },
    Thinking {
        thinking: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    RedactedThinking { data: String },
    ToolCall {
        id: String,
        name: String,
        arguments: serde_json::Value,
    },
}

// --- 变体 3：工具结果节点（内容有界，超限原文外置在 artifacts/）---
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultNode {
    pub call_id: String,
    pub tool_name: String,
    pub origin: ToolOrigin,
    /// 进入上下文的有界预览/内容（超过阈值已被统一出口截断）。
    pub content: String,
    pub is_error: bool,
    #[serde(default)]
    pub truncated: bool,
    /// 完整原始输出的外置附件引用（截断或剪枝后可按行分页读回）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_lines: Option<usize>,
    /// 涉及的目标文件路径（供 Prune 判断旧 `read` 是否已被后续 `edit`/`write` 覆盖）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    /// 结构化工具诊断元数据（与 `Item::ToolCall.metadata` 类型对齐）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Map<String, serde_json::Value>>,
    /// 冗余保留审批结果，确保 `fork` 剔除执行流水后工具卡片仍保留审批来源徽标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_outcome: Option<ApprovalOutcome>,
    /// 首次读/改某个子目录时发现的嵌套 `AGENTS.md`（随树节点持久化，切分支自动生效/失效）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_instructions: Vec<DiscoveredInstruction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredInstruction {
    pub path: String,
    pub sha256: String,
}

// --- 变体 4：压缩检查点节点（取代旧 Custom("rpi.summary")，不删除历史节点）---
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionNode {
    pub trigger: ContextTrigger,
    /// 是否为单次长 Run 中途触发的 Split-Run 压缩。
    pub is_split_run: bool,
    /// 被本次摘要覆盖的最后一个节点 ID。
    pub summarized_through: ItemId,
    /// 压缩后仍原文保留的第一个近期节点 ID。
    pub retained_from: ItemId,
    pub summary: String,
    pub working_set: WorkingSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_after: Option<u64>,
}

/// 压缩时从被折叠历史中提取的结构化工作集，防止模型“失忆”忘记改过哪些文件。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkingSet {
    #[serde(default)]
    pub modified_files: Vec<String>,
    #[serde(default)]
    pub read_files: Vec<String>,
    #[serde(default)]
    pub active_skills: Vec<String>,
    #[serde(default)]
    pub nested_instructions: Vec<String>,
}
```

---

### 3.4 Schema v4 日志信封：`Header` + 15 种可追加 `LogEvent`（`crates/rpi-session/src/record.rs`）

`events.jsonl` 的每一行都是一个 `LogRecord`（通用信封 + 平铺载荷，全量 `camelCase`）。第 1 行固定由 `SessionLog::create_*` / `materialize()` 独占写入 `Header`；第 2..N 行为 **`LogEvent`（共 15 种可追加事件）**——编译期彻底杜绝上层调用 `SessionLog::commit` 误提交第二个 `Header`：

```rust
pub const SCHEMA_VERSION: u32 = 4;

/// `events.jsonl` 单行信封（物理落盘为单行 camelCase JSON + `\n`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogRecord {
    pub schema_version: u32,
    /// 从 1 起严格连续递增的持久化序号（序列化为十进制字符串，如 `"1"`）。
    pub record_seq: Sequence,
    pub timestamp: Timestamp,
    #[serde(flatten)]
    pub payload: LogPayload,
}

/// 磁盘行载荷：第 1 行为 `Header`（`"type": "header"`），第 2..N 行为 15 种可追加 `LogEvent`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LogPayload {
    Header(TaggedHeader), // 序列化为 { "type": "header", ...SessionHeader }
    Event(LogEvent),
}

/// Schema v4 全部 15 种可追加日志事件（4 组：档案与环境 2 + 对话树 2 + 上下文瘦身 1 + 执行与审批流水 10）。
/// 作为 `SessionLog::commit` 唯一受控写入协议，编译期排除 `Header`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogEvent {
    // --- A. 档案与环境（2 种；第 1 行 `Header` 由 SessionLog 独占写入）---
    /// 改标题/归档/metadata/切换绑定模型（精确三态补丁）。
    SessionMetadataUpdated(SessionMetadataPatch),
    /// 模型窗口、运行时环境与指向 `artifacts/` 冻结快照的引用（保障离线 GET /context 100% 字节级同源）。
    EnvironmentSnapshot(EnvironmentSnapshot),

    // --- B. 对话树（2 种）---
    /// 向不可变对话树追加一个强类型节点。
    HistoryNode { node: HistoryNode },
    /// `checkout` 移动当前活跃分支头指针 `head`。
    #[serde(rename_all = "camelCase")]
    BranchSelected {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head_node_id: Option<ItemId>,
    },

    // --- C. 上下文瘦身（1 种）---
    /// 正交剪枝标记（不进对话树）；若 `checkout` 回退到 `anchor_node_id` 之前则自动失效。
    ContextPruned(ContextPrunedEvent),

    // --- D. 执行与审批流水（10 种，支撑崩溃逻辑恢复与统计，绝不重放工具）---
    RunAccepted(RunAcceptedEvent),
    #[serde(rename_all = "camelCase")]
    RunStarted {
        run_id: RunId,
        started_at: Timestamp,
    },
    RunSettled {
        run: Run,
    },
    InputQueued(InputQueuedEvent),
    #[serde(rename_all = "camelCase")]
    StepStarted {
        run_id: RunId,
        step_index: usize,
        model_id: String,
        started_at: Timestamp,
    },
    StepCompleted(StepCompletedEvent),
    #[serde(rename_all = "camelCase")]
    ApprovalRequested {
        /// 触发审批的 Assistant 节点 ID（统一使用 `node_id`，取代旧 `entry_id`）。
        node_id: ItemId,
        request: ApprovalRequest,
    },
    PermissionDecided(PermissionDecidedEvent),
    #[serde(rename_all = "camelCase")]
    ToolStarted {
        authorization_seq: Sequence,
        run_id: RunId,
        call: RecordedToolCall,
    },
    /// 仅在多工具并行执行且乱序完成时暂存已结束结果供崩溃恢复；
    /// 单工具步直接提交 `HistoryNode::ToolResult`（一步结算 `in_flight_tools`），避免 2x 双写放大。
    ToolSettled(ToolSettledEvent),
}
```

#### 关键事件载荷结构体（精简无冗余，统一 `camelCase`）

```rust
/// A0. 不可变开户档案（第 1 行，由 SessionLog 独占落盘）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeader {
    pub session_id: SessionId,
    pub cwd: String,
    pub workspace: WorkspaceIdentity,
    pub origin: SessionOrigin, // 唯一血缘真相源，不再冗余落盘 kind
    pub model: SessionModelRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<TitleSource>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    pub created_at: Timestamp,
}

/// A1. 会话元数据精确三态补丁（彻底消除“不修改”与“清空/取消归档”歧义）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleUpdate {
    pub value: String,
    pub source: TitleSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ArchiveUpdate {
    Archive { at: Timestamp },
    Unarchive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetadataPatch {
    /// 原子绑定标题文本与来源，杜绝非法组合。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<TitleUpdate>,
    /// `None` 表示不改动；`Some(map)` 表示全量替换（传空 map 即显式清空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// `None` 表示不改动；`Archive { at }` / `Unarchive` 明确区分归档与取消归档。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<ArchiveUpdate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SessionModelRef>,
    pub updated_at: Timestamp,
}

/// A2. 环境与能力快照（仅在物化、切模型或工具集变更时写入；Draft 态缓存在内存不触盘）
/// 完整冻结载荷（基础提示、AGENTS.md 原文、Skills 描述、含完整 JSON Schema 的排序工具列表）
/// 原子存于 `artifacts/<snapshotArtifactId>.json`，保障离线 `GET /context`（含 MCP 工具 token 与 prefixHash）100% 字节级同源。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentSnapshot {
    pub model: ModelWindowSnapshot,
    pub runtime: RuntimeEnvSnapshot,
    /// 指向 `artifacts/` 中 `FrozenEnvironment` JSON 的外置快照 ID（先写附件、后写日志）。
    pub snapshot_artifact_id: ArtifactId,
    /// 轻量摘要计数，便于快速浏览日志而不必打开快照文件。
    pub instruction_count: usize,
    pub skill_count: usize,
    pub tool_count: usize,
}

/// 存入 `artifacts/<id>.json` 的冻结完整环境（离线/在线共用同一份上下文构建输入）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenEnvironment {
    pub base_system_prompt: String,
    #[serde(default)]
    pub instructions: Vec<InstructionEntry>,
    #[serde(default)]
    pub skills: Vec<ResourceEntry>,
    #[serde(default)]
    pub tools: Vec<ToolDeclaration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelWindowSnapshot {
    pub id: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEnvSnapshot {
    pub os: String,
    pub shell: String,
    pub permission_mode: String,
    pub sandbox: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

/// C1. 正交上下文剪枝事件
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPrunedEvent {
    /// 剪枝发生时的活跃分支头；checkout 回退到该锚点之前时本次剪枝自动失效。
    pub anchor_node_id: ItemId,
    pub trigger: ContextTrigger,
    pub targets: Vec<PruneTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneTarget {
    pub node_id: ItemId,
    pub call_id: String,
    pub reason: PruneReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    pub saved_tokens: u64,
}

// 说明：`PruneReason` 与后续 `BudgetSource` 均在上下文治理阶段上移至 `rpi-protocol` 单点定义，由 `rpi-session` 直接重导出复用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PruneReason {
    Superseded, // 同一文件旧读取已被后续修改覆盖
    Aged,       // 超出保护窗口的旧大输出
    Manual,     // 用户显式触发 /prune
}

/// D1/D4/D6/D8/D9/D10. 执行与审批流水关键载荷（均剥离 rpi-ai 依赖且图片外置）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunAcceptedEvent {
    pub run_id: RunId,
    pub parts: Vec<StoredPart>, // 图片已替换为 ArtifactId 引用
    pub max_steps: usize,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputQueuedEvent {
    pub run_id: RunId,
    pub input_id: String,
    pub parts: Vec<StoredPart>,
    pub delivery: InputDelivery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepCompletedEvent {
    /// 复用协议层 StepSummary（含 runId/stepIndex/status/usage/timing）。
    pub summary: StepSummary,
    /// 该步推理前的分支头，避免切分支后旧步骤统计串台。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_before: Option<ItemId>,
    /// 该步送模前的上下文构建摘要（用于追踪缓存命中与各块占比变化）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<StepContextSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepContextSummary {
    pub prefix_hash: String,
    pub budget_source: BudgetSource,
    pub input_tokens: u64,
    pub breakdown: ContextTokenBreakdown,
    pub pruned_count: usize,
    pub thinking_stripped_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetSource {
    ProviderAnchored, // 以上一步真实 provider usage 为锚点 + 增量估算
    Estimated,        // 尚无锚点或刚切分支/模型，纯本地估算
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextTokenBreakdown {
    pub system: u64,
    pub tools: u64,
    pub history: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDecidedEvent {
    pub run_id: RunId,
    pub node_id: ItemId,
    pub item_id: ItemId,
    pub call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    pub outcome: ApprovalOutcome,
    pub reason: String,
    pub origin: ToolOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ApprovalScope>,
}

/// 纯数据工具调用快照（取代对 `rpi_ai::ToolCall` 的直接依赖）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSettledEvent {
    pub run_id: RunId,
    pub call_id: String,
    pub content: String, // 已过统一截断出口，体积有界
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Map<String, serde_json::Value>>,
    pub is_error: bool,
    pub final_result: bool,
}
```

---

### 3.5 派生名片与接口入参/出参结构体（纯数据模型）

为避免数据结构与行为接口混杂，本节集中列出除协议层（3.2）、树节点（3.3）、日志记录（3.4）之外的其余数据结构体；所有行为方法统一收口在 [3.6 节](#36-对外-api-接口清单纯函数与核心类型方法)。

#### (1) 磁盘派生名片：`SessionMeta`（`storage.rs` → `ses_xxx/meta.json`）

纯派生缓存，~600B，全量 `camelCase` JSON，靠 `eventsLen` 与 `schemaVersion` 防漂移；任何时候删除或校验不符都会自动无锁回退 `events.jsonl`：

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub schema_version: u32,
    /// 写入本名片时 `events.jsonl` 的精确字节长度（快路径防漂移校验戳）。
    pub events_len: u64,
    pub record_seq: Sequence,
    pub session_id: SessionId,
    pub origin: SessionOrigin,
    pub cwd: String,
    pub workspace: WorkspaceIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<TitleSource>,
    pub model: SessionModelRef,
    /// 持久化推断状态（与 `SessionState::inferred_persisted_status()` 保持一致，不含 `cancelling`/`closed` 等瞬态）。
    pub status: SessionStatus,
    pub run_count: u64,
    /// 当前活跃分支投影出的 UI `Item` 总数。
    pub item_count: u64,
    pub usage: Usage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
}
```

#### (2) 单会话状态叠加、写入与附件 DTO（`state.rs` / `log.rs` / `artifacts.rs`）

```rust
/// 活体宿主叠加到 `SessionState::session_snapshot` 的运行期瞬态信息。
/// 离线查询直接传 `LiveSessionOverlay::persisted()`（`loaded: false`, `storage: Persisted`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSessionOverlay {
    pub loaded: bool,
    pub storage: SessionStorage,
    pub status: SessionStatus,
    pub event_seq: Option<Sequence>,
    pub active_subscribers: usize,
    pub last_error: Option<ApiErrorBody>,
}

/// 创建会话日志的初始化参数（去除了冗余的 kind 与 title_source）。
#[derive(Debug, Clone)]
pub struct CreateSessionOptions {
    pub session_id: Option<SessionId>,        // None 时调用 fresh_session_id()
    pub cwd: PathBuf,
    pub workspace: Option<WorkspaceIdentity>, // None 时按 cwd 自动探测
    pub model: SessionModelRef,
    pub origin: SessionOrigin,                // 默认 SessionOrigin::User
    /// 创建时显式指定的标题默认记为 `TitleSource::User`；None 时待首条输入生成 `Fallback`。
    pub title: Option<String>,
    pub metadata: BTreeMap<String, String>,
    /// 仅在 `SessionStorage::Memory` 模式下生效的内存附件配额（默认 32 MiB）。
    pub memory_artifact_limit_bytes: Option<u64>,
}

/// `SessionLog::open` 返回值：写句柄 + 可选崩溃恢复摘要。
pub struct OpenedSession {
    pub log: SessionLog,
    /// 直接复用 `rpi_protocol::RecoverySummary`（含 truncated_tail_bytes / interrupted_runs / expired_approvals）。
    pub recovery: Option<RecoverySummary>,
}

/// `SessionLog::commit` 返回的持久化提交凭据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedRecord {
    pub record_seq: Sequence,
    pub timestamp: Timestamp,
}

/// `ArtifactStore::write_*` 返回的已落盘附件元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredArtifact {
    pub id: ArtifactId,
    pub bytes: u64,
    pub lines: Option<usize>,
    pub media_type: String,
}

/// `ArtifactStore::read_bytes` 返回的原始附件二进制载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactBlob {
    pub id: ArtifactId,
    pub media_type: String,
    pub bytes: Vec<u8>,
}
```

#### (3) 多会话查询与离线操作参数（`store/`）

> 说明：`PageQuery`、`GcOptions`、`GcReport`、`ExportFormat`、`ExportedSession`、`RepairTarget`、`RepairReport` 均定义于 `rpi-protocol`（见 3.2 节）并被 `rpi-session` 与 `rpi-client` 直接复用，此处不再重复定义。

```rust
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionListQuery {
    pub project_id: Option<String>,           // 按 Git 项目根聚合（覆盖子目录与 worktree）
    pub cwd: Option<String>,                  // 精确工作目录过滤
    pub kind: Option<SessionKind>,            // Some(Primary) 默认只看主会话；None 表示全部
    pub parent_session_id: Option<SessionId>, // 匹配 Fork 的 source 或 Subagent 的 parent
    pub q: Option<String>,                    // 标题 / ID / 分支 / 最近消息预览子串匹配
    pub archived: ArchivedFilter,             // 复用 rpi_protocol::ArchivedFilter
    pub include_empty: bool,                  // 默认 false：过滤 0 item 的空会话
    pub cursor: Option<String>,               // 仅用于分页
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemQuery {
    pub run_id: Option<RunId>,
    pub step_index: Option<usize>,
    pub order: SortOrder,                     // 默认 Asc
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunQuery {
    pub order: SortOrder,                     // 默认 Desc（最新在前）
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForkOptions {
    /// 可传树节点 ID 或其展开的任意 UI `ItemId`（内部经 `SessionTree::resolve_node_id` 归一化）；None 表示当前 `head`。
    pub from_item_id: Option<ItemId>,
    pub title: Option<String>,
    pub metadata: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OfflineMetadataPatch {
    pub title: Option<String>,
    pub metadata: Option<BTreeMap<String, String>>,
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,                 // 复用 rpi_protocol::ExportFormat
    pub redact: bool,                         // 脱敏常见凭证模式与本机敏感路径
}
```

---

### 3.6 对外 API 接口清单（纯函数与核心类型方法）

`crates/rpi-session` 对外仅暴露 **1 组纯函数 + 5 个核心类型**，全部纯同步、零 `tokio` 依赖：

| 接口入口 | 所在模块 | 职责定位 | 典型调用方 |
| :--- | :--- | :--- | :--- |
| **ID & 工作区探测函数** | `identity.rs` | 全仓唯一 ID 生成与 Git 项目指纹探测 | `rpi-harness` / `rpi-server` |
| **`SessionTree` / `SessionState`** | `tree.rs` / `state.rs` | 内存确定性状态机与不可变对话树（只读查询与协议视图投影） | `SessionOwner` / `context::build_session_context` / `SessionStore` |
| **`SessionLog`** | `log.rs` | 单会话唯一写句柄（独占锁、Draft 物化、原子提交、刷 `meta.json`） | `SessionOwner`（独占持有） |
| **`ArtifactStore`** | `artifacts.rs` | 线程安全附件存储（文本/JSON/图片原子写入与分页/二进制读取） | `tools` / `input` / `context::inspect_offline` |
| **`SessionStore`** | `store/` | 多会话无锁只读检索 + 锁校验离线操作（`fork`/`delete`/`gc`/`export`/`repair`） | `ServerCore` |

#### (1) 唯一 ID 生成与工作区归属探测（`identity.rs`）

```rust
pub fn fresh_session_id() -> SessionId;
pub fn fresh_approval_id() -> ApprovalId;
pub fn fresh_event_id() -> String;
pub fn fresh_artifact_id() -> ArtifactId;
pub fn run_id_for_number(n: u64) -> RunId;
pub fn item_id_for_number(n: u64) -> ItemId;

/// 纯只读探测规范化工作目录的 Git 根、稳定 project_id 与当前分支。
pub fn detect_workspace_identity(cwd: &Path) -> Result<WorkspaceIdentity, StoreError>;
```

#### (2) 不可变对话树与确定性状态机：`SessionTree` / `SessionState`（`tree.rs` / `state.rs`）

在线（`SessionLog::state()`）与离线（`SessionStore::read_state()`）共享完全相同的结构、回放逻辑与协议投影；由于每次 `apply` 已校验不变量，`active_nodes()` / `next_run_id()` 等查询均为不可失败调用：

```rust
/// 不可变对话树（仅追加节点与移动分支头 `head`，内部维护 `item_to_node` 反向索引）。
#[derive(Debug, Clone, Default)]
pub struct SessionTree { /* private: nodes, order, children, item_to_node, head */ }

impl SessionTree {
    /// 将树节点 ID 或其展开出的任意子 UI `ItemId` 归一化为所属 `HistoryNode.id`。
    pub fn resolve_node_id(&self, id: &ItemId) -> Option<&ItemId>;
    pub fn head(&self) -> Option<&ItemId>;
    pub fn active_nodes(&self) -> Vec<&HistoryNode>;
}

/// 单会话确定性内存状态机（由 events.jsonl 从 recordSeq="1" 确定性归约得出）。
#[derive(Debug, Clone)]
pub struct SessionState { /* private: identity, tree, prunes, env_snapshot, runtime_index, stats */ }

impl SessionState {
    // --- 投影视图 1：摘要名片 & meta.json ---
    pub fn session_snapshot(&self, live: LiveSessionOverlay) -> Session;
    pub fn to_meta(&self, events_len: u64) -> SessionMeta;

    // --- 投影视图 3 原料：供给 rpi-harness::context::build_session_context ---
    pub fn tree(&self) -> &SessionTree;
    pub fn active_nodes(&self) -> Vec<&HistoryNode>;
    pub fn effective_prunes(&self) -> BTreeMap<ItemId, &PruneTarget>;
    pub fn latest_environment_snapshot(&self) -> Option<&EnvironmentSnapshot>;
    pub fn last_step_telemetry(&self) -> Option<&LastStepTelemetry>;

    // --- 投影视图 2：UI 展示流（在线/离线共用）---
    pub fn query_items(&self, query: ItemQuery) -> Result<ListPage<Item>, StoreError>;
    pub fn query_runs(&self, query: RunQuery) -> Result<ListPage<Run>, StoreError>;
    pub fn query_steps(&self, run_id: &RunId, page: PageQuery) -> Result<ListPage<StepSummary>, StoreError>;
    pub fn tree_view(&self, include_items: bool) -> SessionTreeView;

    // --- 执行态与序号查询 ---
    pub fn next_run_id(&self) -> RunId;
    pub fn next_item_num(&self) -> u64;
    pub fn active_run_id(&self) -> Option<&RunId>;
    pub fn pending_approvals(&self) -> Vec<ApprovalRequest>;
    pub fn run_snapshot(&self, run_id: &RunId, is_cancelling: bool) -> Option<Run>;
    pub fn inferred_persisted_status(&self) -> SessionStatus;
}
```

#### (3) 单会话唯一写句柄：`SessionLog`（`log.rs`）

封装 **校验 → 按需物化 → `sync_data` 落盘 → 状态机 `apply` → 关键边界刷 `meta.json`** 的原子提交屏障：

```rust
pub struct SessionLog { /* private: storage_mode (Memory | Draft | Persisted), state, artifacts */ }

impl SessionLog {
    // --- 构造与打开 ---
    /// 创建纯内存临时会话（`SessionStorage::Memory`，永不触盘）
    pub fn create_memory(options: CreateSessionOptions) -> Result<Self, StoreError>;
    /// 创建延迟物化草稿会话（`SessionStorage::Draft`：不建目录、不占锁；
    /// `EnvironmentSnapshot` 仅暂存内存不触盘，首次提交业务事件或显式 `materialize()` 时原子建目录落盘）
    pub fn create_draft(store_root: impl Into<PathBuf>, options: CreateSessionOptions) -> Result<Self, StoreError>;
    /// 立即在 `store_root/<id>/` 创建目录、加独占锁并落盘第 1 行 `Header`（`SessionStorage::Persisted`）
    pub fn create_persisted(store_root: impl Into<PathBuf>, options: CreateSessionOptions) -> Result<Self, StoreError>;
    /// 打开已有会话目录：加非阻塞独占锁 → 尾行备份截断 → 清孤立 .tmp → 回放与逻辑恢复
    pub fn open(session_dir: impl AsRef<Path>) -> Result<OpenedSession, StoreError>;

    // --- 提交与物化 ---
    /// 原子提交一条 `LogEvent`（不含 `Header`）：validate → 按需物化并 sync_data → apply → 关键边界刷 meta.json
    pub fn commit(&mut self, event: LogEvent) -> Result<CommittedRecord, StoreError>;
    /// 连续提交一组 `LogEvent`：全部预校验后以单次 `write_all` + `sync_data` 写入（失败时截断回滚）
    pub fn commit_batch(&mut self, events: Vec<LogEvent>) -> Result<Vec<CommittedRecord>, StoreError>;
    /// 显式触发 `Draft -> Persisted`：原子建目录 + 加独占锁 + 落盘缓冲的 `[Header, EnvironmentSnapshot?]` 与暂存附件
    pub fn materialize(&mut self) -> Result<(), StoreError>;

    // --- 访问与关闭 ---
    /// 获取可克隆、线程安全的会话附件存储句柄（Persisted 写盘 / Draft 暂存随物化刷盘 / Memory 有界内存）
    pub fn artifacts(&self) -> ArtifactStore;
    pub fn state(&self) -> &SessionState;
    pub fn storage(&self) -> SessionStorage;
    /// 优雅关闭：已物化时刷新最终 meta.json 并释放文件锁；仍为 Draft/Memory 时零残留释放
    pub fn close(self) -> Result<(), StoreError>;
}
```

#### (4) 线程安全附件存储：`ArtifactStore`（`artifacts.rs`）

支持封闭 MIME 白名单（`.txt` / `.json` / `.png` / `.jpg` / `.webp` / `.gif`），独立于日志写锁，供并行工具先落盘再将 `ArtifactId` 提交进 `SessionLog`：

```rust
#[derive(Debug, Clone)]
pub struct ArtifactStore { /* private: Arc<RwLock<ArtifactBackend>> */ }

impl ArtifactStore {
    /// 只读绑定已有会话的 `artifacts/` 目录（供离线 `inspect_offline` / `SessionStore` 复用）
    pub fn read_only_dir(artifacts_dir: impl Into<PathBuf>) -> Self;

    // --- 原子写入（`.art_*.tmp` -> `sync_data` -> `rename` -> `sync_dir`）---
    pub fn write_text(&self, content: &str) -> Result<StoredArtifact, StoreError>;
    pub fn write_json<T: Serialize>(&self, value: &T) -> Result<StoredArtifact, StoreError>;
    pub fn write_image(&self, media_type: &str, bytes: &[u8]) -> Result<StoredArtifact, StoreError>;

    // --- 对称读取（在线/离线行为一致）---
    /// 按 1-based `offset` 分页读取文本附件原始行（不拼接行号前缀；非文本返回 `NonTextArtifact`）
    pub fn read_lines(&self, id: &ArtifactId, offset: usize, limit: usize) -> Result<ArtifactLinesPage, StoreError>;
    /// 按受支持扩展名探测并读取原始字节流与 `media_type`
    pub fn read_bytes(&self, id: &ArtifactId) -> Result<ArtifactBlob, StoreError>;
    /// 读取并反序列化 JSON 附件（如离线恢复 `FrozenEnvironment`）
    pub fn read_json<T: DeserializeOwned>(&self, id: &ArtifactId) -> Result<T, StoreError>;
}
```

#### (5) 多会话无锁查询与离线运维：`SessionStore`（`store/`）

所有只读查询全程不加写锁、不改盘、不触发尾行修复；所有离线变更均先校验 `events.jsonl` 排他锁，防止与活跃进程冲突：

```rust
/// 廉价可克隆的多会话档案室（内部通过 `Arc<RwLock<...>>` 共享 `(events_len, mtime)` 校验的内存 meta 缓存）。
#[derive(Debug, Clone)]
pub struct SessionStore { /* private: root + Arc<RwLock<MetaCache>> */ }

impl SessionStore {
    // --- 构造与路径访问 ---
    pub fn new(root: impl Into<PathBuf>) -> Self;
    pub fn root(&self) -> &Path;
    pub fn session_dir(&self, id: &SessionId) -> PathBuf;
    /// 返回指定持久化会话的只读 `ArtifactStore`（供离线 `inspect_offline` 与附件查询共用）
    pub fn artifacts(&self, id: &SessionId) -> ArtifactStore;

    // --- 无锁只读查询（绝不加写锁、绝不改盘、绝不触发尾行修复）---
    pub fn list(&self, query: SessionListQuery) -> Result<ListPage<Session>, StoreError>;
    /// 返回磁盘上所有匹配 `prefix` 的候选 ID（供 `ServerCore` 合并 `Runtime` 中的 Draft/Memory 会话联合消歧）
    pub fn find_by_prefix(&self, prefix: &str) -> Result<Vec<SessionId>, StoreError>;
    /// 纯离线前缀唯一解析便捷方法（无匹配报 NotFound，多匹配报 AmbiguousPrefix）
    pub fn resolve_prefix(&self, prefix: &str) -> Result<SessionId, StoreError>;
    pub fn read_session(&self, id: &SessionId) -> Result<Session, StoreError>;
    pub fn read_state(&self, id: &SessionId) -> Result<SessionState, StoreError>;
    pub fn read_items(&self, id: &SessionId, query: ItemQuery) -> Result<ListPage<Item>, StoreError>;
    pub fn read_runs(&self, id: &SessionId, query: RunQuery) -> Result<ListPage<Run>, StoreError>;
    pub fn read_steps(&self, id: &SessionId, run_id: &RunId, page: PageQuery) -> Result<ListPage<StepSummary>, StoreError>;
    pub fn read_tree(&self, id: &SessionId, include_items: bool) -> Result<SessionTreeView, StoreError>;
    pub fn read_artifact_lines(&self, id: &SessionId, art: &ArtifactId, offset: usize, limit: usize) -> Result<ArtifactLinesPage, StoreError>;
    pub fn read_artifact_bytes(&self, id: &SessionId, art: &ArtifactId) -> Result<ArtifactBlob, StoreError>;

    // --- 锁校验离线变更与运维 ---
    /// 无锁读取源会话一致性前缀快照并物化独立子会话（含祖先链、最新冻结环境快照、有效剪枝与硬链接/拷贝的依赖附件）
    pub fn fork(&self, source_id: &SessionId, options: ForkOptions) -> Result<Session, StoreError>;
    pub fn update_metadata(&self, id: &SessionId, patch: OfflineMetadataPatch) -> Result<Session, StoreError>;
    pub fn delete(&self, id: &SessionId) -> Result<(), StoreError>;
    pub fn gc(&self, options: GcOptions) -> Result<GcReport, StoreError>;
    pub fn export(&self, id: &SessionId, options: ExportOptions) -> Result<ExportedSession, StoreError>;
    pub fn repair(&self, target: RepairTarget) -> Result<RepairReport, StoreError>;
}
```

---

### 3.7 集中错误定义（`crates/rpi-session/src/error.rs`）

```rust
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    Io { path: PathBuf, #[source] source: std::io::Error },
    NotFound(SessionId),
    ArtifactNotFound(ArtifactId),
    NonTextArtifact(ArtifactId),
    UnsupportedMediaType(String),
    ArtifactLimitExceeded { limit_bytes: u64 },
    UnknownRun(RunId),
    UnknownItem(ItemId),
    UnknownApproval(ApprovalId),
    AmbiguousPrefix { prefix: String, candidates: Vec<SessionId> },
    Locked(PathBuf),
    Corrupt { record_seq: u64, reason: String },
    UnsupportedSchemaVersion { found: u32, expected: u32 },
    Invalid(String),
    InvalidCursor(String),
    InvalidCompactionBoundary(String),
    ApprovalConflict(ApprovalId),
    Busy { active_run_id: Option<RunId> },
    StaleRun { expected: Option<RunId>, actual: RunId },
}
```

> `rpi_harness::SessionError` 通过 `#[from] rpi_session::StoreError` 组合承载存储/状态机错误，自身仅保留执行层专有变体（`BlankInput`、`InvalidInput`、`UnknownSkill`、`InvalidApprovalDecision`、`Tools`、`Run`、`Incomplete`、`ContextOverflow`、`Faulted`、`Closed`、`ShuttingDown`）。

---

## 四、重构后的 `crates/rpi-harness` 模块边界与对外 API

剥离持久化与存储后，`crates/rpi-harness` 瘦身为纯粹的**活体执行与上下文引擎**：

```text
crates/rpi-harness/src/
├── lib.rs              # 精简重导出（不再承担 SessionStore 宿主职责）
├── error.rs            # SessionError (wraps StoreError) & RuntimeError
├── options.rs          # RuntimeOptions / SessionOptions / WorkspaceOptions / ContextOptions
├── runtime.rs          # Runtime（BTreeMap 任务表零泄漏 + 创建/打开/关闭/查询活体会话）
├── context/            # 上下文核心引擎（唯一 build_session_context 管线，执行与观测 100% 同源）
│   ├── mod.rs          # build_session_context() / inspect_offline() / SessionContext
│   ├── build.rs        # SessionState -> System段 + 排序Tools + 环境Diff + rpi_ai::Message
│   ├── budget.rs       # 窗口公式 + 双源 Token 计量 + TokenEstimator
│   └── govern.rs       # 缓存感知批量 Prune + Split-Run Compact + ContextOverflow 恢复
├── session/            # 活体会话异步管家（基于 rpi_session::SessionLog）
│   ├── mod.rs
│   ├── owner.rs        # 瘦身后的异步命令循环 + 提交屏障 + 审批通道 + 事件广播
│   ├── handle.rs       # SessionHandle
│   ├── command.rs      # 内部 Command
│   ├── view.rs         # SessionView
│   ├── approval.rs     # 内存会话授权与审批超时
│   └── input.rs        # Input 校验 + 经 ArtifactStore 外置图片 -> StoredPart
├── execution.rs        # 单次 Run 驱动 rpi-agent + RunPort 提交桥
├── display.rs          # 流式事件转换
├── permissions/        # 工具来源登记与调用 rpi-policy 求值
├── tools/              # Builtin 工具 + 覆盖 Builtin/Extension/MCP 的统一截断出口
├── mcp/                # MCP 连接与工具桥接
├── extensions.rs       # Extension trait
├── resources.rs        # AGENTS.md / 嵌套子目录规则发现
└── skills.rs           # Skill 发现与展开
```

### 关键对外接口摘要
- **创建持久化模式（与 `SessionStorage` 命名完全对齐）**：
  ```rust
  #[derive(Debug, Clone)]
  pub enum SessionPersistence {
      Memory,
      Draft { store_root: PathBuf },
      Persisted { store_root: PathBuf },
  }
  ```
- **`Runtime`**：
  - `create_session(&self, options: SessionOptions)`（通过 `options.persistence: SessionPersistence` 选择存储形态）
  - `open_session(&self, options: SessionOptions, session_dir: impl AsRef<Path>)`
  - `close_session_with_reason(&self, id: &SessionId, force: bool, reason: SessionCloseReason)`（join 完毕同步从 `BTreeMap` 移除 `SessionTask`）
  - `session(&self, id)` / `loaded_handles(&self)` / `shutdown(&self)`
- **`SessionHandle`**：
  - 执行与审批：`submit` / `submit_with_options` / `wait` / `cancel` / `enqueue_input` / `clear_inputs` / `reply_approval` / `permissions_view` / `update_permissions` / `revoke_grant` / `clear_grants`
  - 历史与分支：`update_session` / `checkout` / `tree` / `items` / `runs` / `steps` / `resources` / `expand_skill`
  - 上下文与附件：`context_view()` / `prune(req)` / `compact(req)` / `read_artifact_lines(...)` / `read_artifact_bytes(...)`
- **`context::inspect_offline`**：
  ```rust
  /// 对未加载会话运行与在线执行完全一致的 `build_session_context` 构建管线（无锁、零漂移）：
  /// 通过 `artifacts` 读取冻结的 `FrozenEnvironment` 快照（含完整 AGENTS.md 与 MCP 工具 Schema），
  /// 保证离线 `GET /context` 产出的 token 拆解与 `prefixHash` 与在线 100% 字节级一致。
  pub fn inspect_offline(
      state: &rpi_session::SessionState,
      artifacts: &rpi_session::ArtifactStore,
      options: &ContextOptions,
  ) -> Result<SessionContextView, SessionError>;
  ```

---

## 五、控制面策略、配置与 CLI/TUI 协同升级

### 1. `rpi-config` 新增 `[sessions]` 配置节（纯注入，与 `[context]` 并列）

```toml
[sessions]
lazy_materialize = true       # 默认延迟到首次 Run / Rename 才落盘，消灭幽灵空会话
auto_title = false            # 默认关闭；开启后首轮结束异步生成语义标题（CAS 永不覆盖用户标题）
# auto_title_model = "anthropic/claude-haiku-4-5"
max_loaded_sessions = 32      # 常驻 Daemon 最大同时加载会话数（超限 LRU 驱逐无订阅空闲会话）
draft_ttl_seconds = 60        # 无订阅者 Draft 会话内存宽限期
retention_days = 90           # `rpi session gc` 清理已归档会话默认天数（永不自动删未归档会话）
max_disk_mb = 2048            # 磁盘软上限告警与 GC 参考线
```

### 2. 控制面 HTTP / `RpiClient` 新增与升级端点总表

因 `apps/rpi-cli` 不直连 `rpi-session`，所有检索、短前缀解析、剪枝、附件读取与离线运维端点均经 `rpi-server` 与 `rpi-client`（`LocalClient` / `HttpClient`）对称暴露，保障 Daemon 与 `--embedded` 100% 行为等价：

| 方法与路径 | `RpiClient` 方法 | 关键参数 / 请求体 | 返回与错误契约 |
| :--- | :--- | :--- | :--- |
| `GET /v1/sessions` | `list_sessions` | `scope`, `projectId?`, `cwd?`, `kind=primary\|subagent`（默认 `primary`）, `parentSessionId?`, `q?`, `archived`, `includeEmpty=false`, `cursor?`, `limit?` | `200`: `ListPage<Session>` |
| `GET /v1/sessions/resolve` | `resolve_session_prefix` | `prefix=<ses_...>`（合并 `Runtime` 与 `SessionStore::find_by_prefix` 联合消歧） | `200`: `ResolveSessionPrefixResponse`；`404` / `409 ambiguous_prefix` |
| `POST /v1/sessions` | `create_session` | `persistence?: memory\|draft\|persisted`（默认遵循 `[sessions].lazy_materialize`） | `201`: `Session` |
| `POST /v1/sessions/{id}/prune` | `prune_session` | `PruneSessionRequest`（空闲态生效） | `200`: `PruneSessionResponse`；忙时 `409 session_busy` |
| `POST /v1/sessions/{id}/compact` | `compact_session` | `{ instructions?, summary?, retainedFromItemId? }` | `200`: `CompactSessionResponse`；忙时 `409 session_busy` |
| `GET /v1/sessions/{id}/artifacts/{artId}` | `read_artifact_bytes` | — | `200`: 原始字节流（`Content-Type` 为实际 `media_type`）；`404 artifact_not_found` |
| `GET /v1/sessions/{id}/artifacts/{artId}/lines` | `read_artifact_lines` | `offset=1`（1-based）, `limit=200` | `200`: `ArtifactLinesPage`（原始行文本）；非文本返回 `422 non_text_artifact` |
| `GET /v1/sessions/{id}/export` | `export_session` | `format=markdown\|json`, `redact=true\|false` | `200`: `ExportedSession` |
| `POST /v1/sessions/gc` | `gc_sessions` | `GcOptions` | `200`: `GcReport` |
| `POST /v1/sessions/repair` | `repair_sessions` | `RepairTarget`（`{ scope: "one", sessionId }` 或 `{ scope: "all" }`） | `200`: `RepairReport` |

### 3. 控制面与客户端关键行为收紧
- **`open_session` 重入语义收紧**：已加载会话收到不带覆盖参数的 `POST /open` 幂等返回；若携带与当前不一致的 `modelId`/`options`/`permissions`/`maxSteps`，`Idle` 时显式应用（切模型时同步落盘 `SessionMetadataUpdated`）并广播 `session.updated`，`Busy` 时诚实返回 `409 session_busy`（绝不静默丢参）。
- **Draft 会话的 `fork` 边界**：`Draft` 会话尚无任何历史节点，对 `Draft` 调用 `POST /fork` 返回空上下文分叉或直接拒绝 `422`（由调用方先物化或新建会话）。
- **SSE 事件增量**：`ServerEvent` 仅新增 `context.pruned`；压缩完成统一通过既有 `item.completed`（`Item::Compaction`）广播，不重复推送 `context.compacted`。
- **CLI 升级**：支持 `ses_` 短前缀解析（走 `resolve_session_prefix`）；`rpi resume` / `rpi session ls` 默认按当前 Git `projectId` 聚合（`--exact-cwd` 精确目录、`-g` 全局）；新增 `rpi resume --fork [id]`、`rpi run --ephemeral`、`rpi session gc / export / repair`。
- **TUI 升级**：`/sessions` 弹窗支持即时过滤搜索、相对时间、项目/目录/全局切换、`f` 一键 Fork；`/tree` 升级为交互式分支面板（方向键选中后 `Enter` Checkout / `f` Fork）。

---

## 六、三方协作主链路时序（`ServerCore` ↔ `rpi-harness` ↔ `rpi-session`）

```mermaid
sequenceDiagram
    participant Client as RpiClient (CLI/TUI/HTTP)
    participant Server as rpi-server (ServerCore)
    participant Harness as rpi-harness (Runtime / SessionOwner)
    participant Session as rpi-session (SessionLog / SessionStore)

    Note over Client,Session: 链路 1：TUI 启动（Draft）-> 首条 Run 物化 -> 工具落盘附件 -> 结算刷新 meta.json
    Client->>Server: POST /v1/sessions (persistence=draft)
    Server->>Harness: runtime.create_session(Draft)
    Harness->>Session: SessionLog::create_draft()（零磁盘触碰）
    Server-->>Client: 201 Session (loaded: true, storage: "draft")

    Client->>Server: POST /v1/sessions/{id}/runs
    Server->>Harness: handle.submit(input)
    Harness->>Session: log.materialize() -> 建 ses_xxx/ + flock + Header + FrozenEnv Artifact + EnvSnapshot
    Harness->>Session: artifacts.write_image(...) -> art_0001.png
    Harness->>Session: log.commit(RunAccepted) -> sync_data
    Harness->>Harness: context::build_session_context(log.state()) -> 调 rpi-ai -> 执行工具
    Harness->>Session: artifacts.write_text(超限输出) -> art_0002.txt
    Harness->>Session: log.commit(HistoryNode::ToolResult { artifact_id: art_0002 }) -> sync_data
    Harness->>Session: log.commit(RunSettled) -> sync_data + 原子刷新 meta.json
    Harness-->>Server: 广播 ServerEvent

    Note over Client,Session: 链路 2：未加载会话列举与离线 GET /context（零写锁、不启 Owner）
    Client->>Server: GET /v1/sessions?projectId=...&q=...
    Server->>Session: store.list(query)（读 meta.json 校验 eventsLen，O(1) 返回）
    Server-->>Client: 200 ListPage<Session>

    Client->>Server: GET /v1/sessions/{unloaded_id}/context
    Server->>Session: store.read_state(id) + store.artifacts(id)（无锁只读回放）
    Server->>Harness: context::inspect_offline(&state, &artifacts, &context_options)
    Server-->>Client: 200 SessionContextView（与在线 100% 字节级同源）
```

---

## 七、多进程并发读写冲突与文件锁机制

### 1. 锁模型：单锁锚点 + 写写互斥 + 读写无锁

- **有 OS 级排他文件锁（零 `unsafe`、零僵尸锁文件）**：沿用并强化 Rust 标准库 `std::fs::File::try_lock()`（Unix 下 `flock(LOCK_EX | LOCK_NB)`，Windows 下 `LockFileEx`），**唯一锁锚点直接加在 `ses_xxx/events.jsonl` 的文件描述符上**。
- **为什么不单独建 `.lock` 文件**：进程被 `kill -9` 或断电时，OS 内核自动回收 fd 并瞬间释放锁，绝不会留下卡死后续启动的僵尸 `.lock` 文件。
- **子进程隔离**：Rust 标准库打开文件默认带 `O_CLOEXEC`，且 `FileLog::drop` 显式调用 `unlock()`，`bash` 工具 `exec` 子进程不会泄漏持有父进程的会话锁。
- **单进程优先**：日常多个 CLI / TUI / Desktop 均连到同一个共享本机 Daemon，所有请求经由 `ServerCore` 汇聚到该会话唯一的 `SessionOwner` 串行队列，不触发跨进程锁冲突；文件锁专门兜底 Daemon 与 `--embedded`、多实例或离线工具同时触碰 `$RPI_HOME/sessions/` 的场景。

### 2. 五类多进程并发冲突处理矩阵

| 并发场景 | 谁持锁 | 处理规则 | 安全性保障 |
| :--- | :--- | :--- | :--- |
| **写 vs 写**（进程 A、B 同时 `open` / 离线 `update_metadata` / `repair` 同一会话） | 先到者独占持有 `events.jsonl` 排他锁 | 后到者 `try_lock()` 立刻返回 `WouldBlock` → `StoreError::Locked`（HTTP `423 session_locked`），fail-fast 不死等 | 严格 Single-Writer，绝不会交错追加把 JSONL 写花 |
| **写 vs 读**（A 正在写，B 用 `SessionStore` 只读 `list` / `read_items` / `fork` / `export`） | 仅 A 持锁，**B 全程无锁** | ① `events.jsonl` 仅尾部追加且每条以 `\n` 结尾，B 解析时自动忽略尚未写完 `\n` 的半截尾行；<br/>② `meta.json` 与 `artifacts/*` 全部走 `写隐藏 .tmp → sync_data → 原子 rename`；<br/>③ B 若读到滞后的 `meta.json` 发现 `events_len != actual_len`，自动透明回退只读回放 `events.jsonl` | 读不阻塞写、写不破坏读，B 始终看到一致的前缀快照 |
| **写 vs 删**（A 活跃持锁，B 执行 `delete` 或 `gc`） | A 持排他锁 | B 删除前必须先打开 `events.jsonl` 并 `try_lock()`；撞锁立刻返回 `StoreError::Locked`（`gc` 安全跳过） | 绝不会误删正在运行的会话 |
| **删 vs 开**（B 刚拿锁开始删目录，C 同时 `open` 同会话） | B 持锁执行两步原子删除 | ① B 对 `events.jsonl` 拿排他锁；<br/>② **持锁期间**先将 `ses_xxx/` 原子 `rename` 到同级隐藏目录 `.deleting-ses_xxx-<nonce>/` 并 `sync_dir(sessions/)`；<br/>③ 再递归删除隐藏目录并释放锁；同时 `open` 拿锁后校验路径仍存在 | 消除“删到一半被另一进程打开看到残缺目录”的 TOCTOU 竞态 |
| **进程强杀 / 断电** | OS 内核自动释放 fd 锁 | 下次 `open` 拿锁后，将残缺尾行备份到 `backups/` 并截断，再按状态机规则补齐 `interrupted` Run / `expired` Approval | 零僵尸锁、无静默丢数据、绝不自动重放工具 |

> **适用边界**：POSIX `flock` 依赖本机内核状态，因此 `$RPI_HOME/sessions/` 限定部署在**本机文件系统**（APFS / ext4 / NTFS），不支持多机共享 NFS 并发写同一会话目录。
