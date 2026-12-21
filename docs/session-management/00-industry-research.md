# 主流 Harness Session 管理横向调研 & `rpi` 现状源码审计

本文对标业界 5 个主流 Coding Agent Harness / 协议（Claude Code、OpenAI Codex `codex-rs`、OpenCode、Pi `pi-mono`、ACP）的 Session 管理机制，对照审计 `rpi` 当前源码的真实短板，为统一概念设计（[01-concepts-and-architecture.md](./01-concepts-and-architecture.md)）与 `crates/rpi-session` 拆分（[02-crate-boundaries-and-api.md](./02-crate-boundaries-and-api.md)）提供依据。

---

## 一、业界 5 个主流方案的 Session 管理机制

“Session 管理”解决的是上下文窗口之外的**会话全生命周期问题**：创建与落盘时机、存储与索引发现、项目/工作区归属、分叉与子会话拓扑、回退与检查点、多端并发与空闲卸载、以及长期保留与运维治理。

### 1. Claude Code（文件优先 + 项目隔离 + Rewind 快照）
- **存储布局**：按编码后的 `cwd` 分目录存 `~/.claude/projects/<encoded-cwd>/<uuid>.jsonl`，每会话单文件追加写；明文 JSONL 易 `grep`/`jq` 排障。
- **恢复与分叉**：CLI 支持 `-c/--continue`（恢复当前目录最近会话）、`-r/--resume [name|id]`（交互式模糊搜索选择器或按命名恢复）、`--fork-session` / `/branch` 复制为独立新会话。重连恢复时**故意重置内存级临时授权**，守住安全底线。
- **检查点与回退**：每次用户 prompt 前对内置编辑工具（`Write`/`Edit`）记录文件快照（保留最近 100 个），双按 `Esc` 或 `/rewind` 可 4 选 1（回退代码+对话 / 仅对话 / 仅代码 / 从此处总结），并对 `Bash` 副作用诚实提示不纳入追踪。
- **子会话**：Subagent 拥有独立 transcript 并挂接主会话；主会话只消费汇总结论。
- **短板**：目录路径强绑定编码 `cwd`，同仓库子目录与 Git Worktree 无法聚合，移动目录后历史断链；缺少索引，海量长会话列表加载变慢。

### 2. OpenAI Codex（`codex-rs`：JSONL 真相源 + SQLite 状态库 + App-Server）
- **双层存储**：`~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` 作为不可变真相源；`~/.codex/state_5.sqlite` 作为元数据索引与状态库（记录活跃线程、归档、模型、`cwd`、`rollout_path`），支撑 `codex resume` 与 IDE 侧边栏秒级列举。
- **控制面原语**：长驻 `app-server` 定义 `thread/start`（支持 `ephemeral: true` 纯内存临时会话）、`thread/resume`、`thread/fork`（带 `forked_from_id`）、`thread/archive`、`thread/list` 与 `thread/revert`（已废弃旧的 `thread/rollback`）。
- **教训（必须规避）**：SQLite 与 JSONL 双写容易出现**状态漂移**——SQLite 存绝对路径，一旦目录迁移或文件被清理，会出现 `missing rollout file` 或会话从选择器消失，需要外部重建索引。

### 3. OpenCode（全量 SQLite + 项目/Worktree 聚合 + 隐藏 Git Snapshot）
- **存储模型**：全量使用本地 `opencode.db`（`session` / `message` / `part` 表 + `tool-output/` 侧车），`session` 表记录 `project_id`（基于 Git 根）、`workspace_id`、`parent_id`、`slug`、标题与用量统计。
- **拓扑与多端同步**：主会话、Fork、Subagent 子会话统一存于 `session` 表，通过服务端支持 TUI/Desktop/Web 实时同步。
- **回退机制**：每步前用内部隐藏 Git snapshot 捕获工作区变更，支持 `/undo` 与 `/redo`。
- **短板**：黑盒数据库不如 JSONL 透明、排障门槛高；单字段 `parent_id` 混用 Fork 来源与 Subagent 从属关系，导致列表过滤与生命周期语义模糊。

### 4. Pi（`pi-mono`：纯不可变对话树 + 零外部数据库）
- **核心优势**：单文件 JSONL 中每个节点带 `(uuid, parentUuid)` 构成不可变树；`/tree` 可在会话内原地跳转任意历史节点并开启新分支（切走时可选附带 `branch_summary`），`/clone` 复制为独立会话。
- **短板**：无跨会话索引与搜索、无子会话拓扑、无空会话与磁盘留存治理。

### 5. ACP（Agent Client Protocol：标准控制面原语）
- 不规定底层存储，定义了 IDE/客户端与 Agent 之间的标准正交原语：`session/new(cwd, mcpServers)`、`session/load(sessionId)`、`session/list(cwd, cursor)`、`session/fork(sessionId, cursorId)`、`session/prompt`、`session/cancel`。

### 6. 五家横向对比矩阵

| 维度 | Claude Code | Codex (`codex-rs`) | OpenCode | Pi (`pi-mono`) | ACP 规范 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **持久化载体** | 按项目分目录 JSONL | JSONL + SQLite 状态库 | 全量 SQLite + 侧车 | 按项目分目录树 JSONL | 存储无关 |
| **列表/检索速度** | 中（扫文件） | 快（SQLite，但易漂移） | 极快（SQL） | 中（扫文件） | 定义游标分页契约 |
| **项目/Worktree 聚合** | 弱（绑定编码 `cwd`） | 弱（按 `cwd` 或 `--all`） | 强（`project_id` + `cwd`） | 弱（绑定 `cwd`） | 按 `cwd` 过滤 |
| **会话内分支 vs 独立 Fork** | 仅独立 Fork | 仅独立 Fork | 仅独立 Fork | **两者皆有** | 定义 `session/fork` |
| **子会话 (Subagent)** | 独立 transcript 关联 | 线程派生 | 一等子 Session | 无 | 扩展能力 |
| **代码回退 (Rewind)** | 工具前文件快照（4 选 1） | `thread/revert` 对话回退 | 隐藏 Git snapshot | 仅对话树回退 | 未强制 |
| **空会话 / 临时会话** | 首消息前不污染列表 | 显式 `ephemeral: true` | 依赖清理 | 显式控制 | 由服务端决定 |

---

## 二、`rpi` 现状源码审计

`rpi` 现有底座已具备强工程基础：统一控制面 [`ServerCore`](../../crates/rpi-server/src/core/mod.rs)、Daemon-First 架构、单会话独占文件锁与崩溃恢复（[`persistence.rs`](../../crates/rpi-harness/src/session/persistence.rs)）、无锁只读 [`SessionStore`](../../crates/rpi-harness/src/store.rs)、对话树与双游标 SSE。

但逐行对照当前源码，存在 **8 处真实短板**，且 [`crates/rpi-harness`](../../crates/rpi-harness/Cargo.toml) 已膨胀至 **15,747 行**（其中存储、状态机与 `SessionStore` 占近半体量），必须借本次重构拆分为独立组件：

1. **幽灵空会话泛滥（无延迟物化）**：[`apps/rpi-cli/src/app.rs`](../../apps/rpi-cli/src/app.rs) 启动 `rpi` 即刻调用 `POST /v1/sessions` 创建文件并写入 Header；用户打开看一眼就退出，会在 `$RPI_HOME/sessions/` 堆积大量 0 轮空会话，污染 `rpi session ls` 并导致 `rpi resume` 撞上空会话。
2. **冷启动列表扫描随体量线性退化**：[`SessionStore::list_persisted`](../../crates/rpi-harness/src/store.rs) 仅靠进程内 `summary_cache`；Daemon 重启或嵌入式 CLI 每次列表查询，都必须全量打开并逐行反序列化整份 JSONL 做 `replay_records` 才能构造 `Session` 摘要。
3. **长运行 Daemon 存在真实内存泄漏与无上限加载**：
   - [`Runtime::register`](../../crates/rpi-harness/src/runtime.rs) 每次注册都往 `registry.tasks: Vec<Arc<SessionTask>>` 追加，但 `close_session_with_reason` 只移除了 `sessions` map，**从未清理 `tasks`**；
   - 缺少最大加载会话数（LRU 驱逐）保护，高频会话下仅靠 3600s 空闲超时兜底。
4. **仅按 `cwd` 精确字符串匹配，缺少项目/Worktree 聚合**：[`cwd_matches`](../../crates/rpi-harness/src/store.rs) 要求路径完全一致，在同仓库子目录或 Git Worktree 中运行 `rpi resume` 找不到仓库根目录的历史会话。
5. **血缘模型单一，无法承载 Fork 溯源与未来 Subagent**：[`Session`](../../crates/rpi-protocol/src/session.rs) 只有一个裸 `parent_session_id`；`fork_session` 未记录 `source_item_id` 无法精确溯源分叉点；也未区分主会话（`primary`）与子会话（`subagent`）。
6. **检索、前缀匹配与运维工具链缺失**：
   - `GET /v1/sessions` 不支持关键字 `q`、项目 `project`、`kind`、父会话过滤；
   - CLI 不支持 `ses_` 短前缀匹配，TUI [`sessions.rs`](../../apps/rpi-cli/src/tui/sessions.rs) 缺少实时模糊过滤与一键 Fork；
   - TUI 只有文本式 `/tree` 与手敲 `itm_000014` 的 `/checkout`；
   - 缺少磁盘清理（`gc`）、脱敏导出（`export`）、损坏日志修复（`repair`）；
   - `fresh_session_id()` 在 [`rpi-server/src/core/mod.rs`](../../crates/rpi-server/src/core/mod.rs) 与 [`rpi-harness/src/session/identity.rs`](../../crates/rpi-harness/src/session/identity.rs) 存在两套不一致的重复实现。
7. **`open_session` 重入存在静默吞参**：[`ServerCore::open_session`](../../crates/rpi-server/src/core/mod.rs) 遇到已加载会话时直接返回旧快照，请求中传入的 `model_id` / `permissions` / `options` 被静默丢弃。
8. **跨层概念命名混乱且与执行层强耦合**：`Record`/`Fact`、`SessionEntry`/`Item`、`cursor`（同时指分支头与分页游标）、`Storage`/`Session` 概念在 `rpi-harness` 内互相缠绕，且持久化层直接把 `rpi_agent::AgentMessage` 与 `rpi_ai::ToolCall` 写盘，导致存储与 LLM 执行无法解耦。
