# Session 核心概念体系与组织架构

本文是 `rpi` **Session 概念词汇与组织架构的唯一真相源**。目标是彻底消灭跨组件“来回串词”与抽象黑话（如旧代码里的 `Fact`、`SessionEntry`、`cursor` 二义性），让协议层、存储层、执行层与 UI/CLI 共用同一套直白、统一的心智模型。

---

## 一、先破除 3 个历史混淆点

| 历史痛点 | 为什么会混淆 | 全仓统一约定 |
| :--- | :--- | :--- |
| **`Fact` / `Record` 黑话** | 旧代码沿用事件溯源术语：`Record`（信封：版本号+序号+时间戳）包着 `Fact`（信纸：发生了什么事），阅读成本高且容易泄漏到上层。 | 磁盘流水账的一行统一叫 **`LogRecord`**（第 1 行为独占 `Header`，第 2..N 行为 15 种可追加 **`LogEvent`**）；`LogEvent` 仅作为 `rpi-harness -> rpi-session` 的受控写入协议，不污染客户端/UI 业务词汇。 |
| **`SessionEntry` vs `Item`** | 模型一次回复可能含 `[思考 + 文本 + 工具A + 工具B]`：在**对话树**上这是一整块不可拆分节点（切分支/压缩的最小单位）；但在 **UI 界面**上需要拆成独立思考块、回复气泡、工具卡片（并合并对应工具结果）。旧代码两者都用混，极其割裂。 | 对话树上的不可变节点统一叫 **`HistoryNode`**（4 变体强类型）；面向客户端/UI 展示的卡片单元统一叫 **`Item`**；发给 LLM 前实时由 `build_session_context` 构建出的叫 **`SessionContext`**。 |
| **`cursor` 一词两用** | 旧代码既把“对话树当前停在哪个节点”叫 `cursor`，又把“列表翻页位置”叫 `cursor`。 | 当前活跃分支末尾指针全仓统一叫 **`head`**（树内 `head_node_id`，对外协议 `head_item_id`）；**`cursor` 仅专用于分页**。 |

---

## 二、全景组织架构：“1 份真相源 → 3 种视图”

全仓关于一个会话的**唯一真相源**只有一份（磁盘 `events.jsonl` 及其在内存中回放维护的确定性状态机 `SessionState`）。其余所有组件都只从这份真相源上切出各自需要的投影视图，绝不维护第二套状态：

```text
                        ┌──────────────────────────────────────────────┐
                        │        Session 容器 (ses_xxxx/)              │
                        │                                              │
  【唯一真相源】          │  1. events.jsonl  (按序号追加的流水账)       │
  (由 rpi-session 独占)  │     ├─ 档案与环境 (是谁、哪个项目、工具清单)   │
                        │     ├─ 对话树     (HistoryNode 不可变树)      │
                        │     ├─ 瘦身标记   (哪些旧工具输出已折叠)      │
                        │     └─ 运行流水   (Run/Step/审批，用于恢复)   │
                        │  2. artifacts/    (大工具输出原文 & 原图)     │
                        │  3. meta.json     (600B 派生名片，可删可重建) │
                        │  4. backups/      (断电残行修复备份)          │
                        └──────────────────────┬───────────────────────┘
                                               │ 回放 / 实时维护
                                               ▼
                        ┌──────────────────────────────────────────────┐
                        │       SessionState (内存确定性状态机)         │
                        └──────┬───────────────┬───────────────┬───────┘
                               │               │               │
             ┌─────────────────┘               │               └─────────────────┐
             ▼                                 ▼                                 ▼
   【视图 1：摘要名片】                【视图 2：UI 展示流】              【视图 3：模型输入】
   Session (meta.json)                Item / Run / StepSummary          SessionContext / View
   ──────────────────                 ────────────────────────          ──────────────────
   给列表、搜索、侧边栏用               给 TUI / Web / SDK 渲染用         给 LLM 推理 & GET /context 用
   (标题/项目/分支/用量/状态)           (聊天气泡、工具卡片、步骤统计)      (System+Tools+环境Diff+活动分支)
   [归属: rpi-session]                [归属: rpi-session]               [归属: rpi-harness::context]
```

> **零漂移保证**：`rpi-session` 负责维护唯一真相源并产出**视图 1（摘要名片）**与**视图 2（UI 展示流）**；`rpi-harness::context` 负责从同一份 `SessionState` 产出**视图 3（模型输入）**，且真实送模与 `GET /v1/sessions/{id}/context`（含未加载会话离线查询）调用同一个 `build_session_context` 函数。

---

## 三、全仓统一的 5 组核心概念定义

### 1. 会话身份、归属与四态生命周期

#### (1) 身份与血缘字段
| 概念 | 统一名称 | 定义与规则 |
| :--- | :--- | :--- |
| **会话容器** | `Session` (`ses_*`) | 长期协作容器，所有 `SessionId` 统一由 `rpi-session::fresh_session_id()` 生成时间有序 ID。 |
| **项目归属** | `WorkspaceIdentity` | 与顶层 `cwd` 正交（绝不重复存 `cwd`），包含 `project_id`（稳定项目指纹：Git 仓库取 `git:<root_commit_12>`，普通目录取 `dir:<sha256_12>`）、`repo_root`（Git 仓库根，非 Git 目录为 `None`）、`git_branch`（最近观测到的分支名，仅展示/筛选提示）。解决同仓库子目录与 Git Worktree 聚合问题。 |
| **血缘来源与派生角色** | `SessionOrigin` / `SessionKind` | 落盘与快照**唯一存储 `origin: SessionOrigin`**，取代二义性的裸 `parent_session_id`：`user`（用户新建） \| `fork { source_session_id, source_item_id }`（从指定节点分叉） \| `subagent { parent_session_id, parent_run_id, parent_call_id, role }`（子任务派生）。`SessionKind`（`primary` \| `subagent`）仅作为由 `origin.kind()` 推演的派生分类与列表查询过滤参数，杜绝非法组合。 |
| **标题来源** | `TitleSource` | `fallback`（首句确定性截断，0 延迟立即可见） \| `auto`（可选后台轻量总结） \| `user`（用户手动设置/重命名，一旦设定永不自动覆盖）。 |
| **存储形态** | `SessionStorage` | 3 态互斥枚举：`memory`（纯内存临时会话，如 `rpi run --ephemeral`，永不触盘） \| `draft`（内存中延迟物化草稿，无磁盘残留） \| `persisted`（已物化为 `ses_xxx/` 目录）。与 `loaded: bool` 正交配合，同时取代旧 `PersistenceMode` 与易冲突的 `ephemeral` + `materialized` 双 bool。 |

#### (2) 统一四态生命周期

```mermaid
stateDiagram-v2
    [*] --> Draft: "create (默认 lazy)"
    [*] --> Loaded: "create (materialize=true)"
    Draft --> Loaded: "首次 Run / Rename / Fork\n(原子建目录 + 落盘 Header)"
    Draft --> Discharged: "无订阅者超时(60s) 或 close\n(零磁盘残留)"
    Loaded --> Persisted: "close / idle_unload / LRU 驱逐\n(刷 meta.json + 释放文件锁)"
    Persisted --> Loaded: "open\n(加独占锁 + 崩溃恢复 + 重置临时 grants)"
    Loaded --> Deleted: "delete"
    Persisted --> Deleted: "delete (锁校验后删整目录)"
    Discharged --> [*]
    Deleted --> [*]
```

- **`Draft`（草稿）**：内存中已创建，可查看工具/资源/调整参数，但**不建磁盘目录、不占锁、不污染列表**；用户打开就退出不会留下一堆空会话垃圾。
- **`Loaded`（已加载）**：由活跃 `SessionOwner` 托管在内存，持有 `events.jsonl` 独占非阻塞写锁，可发起 Run 与推送 SSE。
- **`Persisted`（已落盘休眠）**：仅存在磁盘、零内存占用、**无写锁**；任何客户端可无锁只读查看，需要继续执行时通过 `open` 唤醒。
- **`Deleted`（已删除）**：锁校验通过后整目录物理移除。（`archived_at` 是归档隐藏标记位，独立于上述生命周期状态。）

---

### 2. 磁盘上的 4 个组成部分（一个会话 = 一个自包含目录）

位于 `$RPI_HOME/sessions/ses_xxxx/`（Unix 目录 `0700`、文件 `0600`），目录整体可迁移、删除即零残留：

| 路径 | 职责定位 | 核心不变量 |
| :--- | :--- | :--- |
| **`events.jsonl`** | **唯一真相源** | Schema v4 追加日志，每行一条带严格连续 `record_seq` 的 `LogRecord`；必须先 `sync_data()` 落盘确认再推进副作用。 |
| **`meta.json`** | **派生名片缓存** | ~600B 摘要侧车（全量 `camelCase` JSON，含 `eventsLen` 与 `recordSeq` 校验戳），让 `SessionStore::list` O(1) 冷启动；缺失或校验不符时自动回退 `events.jsonl`，绝不作为真相源。 |
| **`artifacts/`** | **附件仓库** | 存放截断/剪枝前的完整工具输出（`art_*.txt`）、用户上传图片（`art_*.png` 等）以及冻结的完整环境快照（`art_*.json`）；**先原子写完文件，再把 `ArtifactId` 写入日志**。 |
| **`backups/`** | **断电保险** | 进程崩溃残留半截尾行时，打开恢复前先备份到 `backups/tail-<ts>.jsonl` 再截断修复，不污染根会话目录。 |

> **为什么坚持单会话目录 + `meta.json`，而不是双写 SQLite？**  
> 彻底规避 Codex SQLite 状态库与 JSONL 双写漂移、绝对路径迁移断链以及 C 依赖锁争用问题；同时靠 `meta.json` 校验戳拿到 O(1) 列表速度与自动自愈能力。

---

### 3. 流水账（`events.jsonl`）里的 `Header` + 4 类 15 种可追加 `LogEvent`

所有落盘记录均为全量 `camelCase` JSON（与 HTTP/OpenAPI/SSE 完全统一，仅 `config.toml` 保持 `snake_case`）。第 1 行固定由 `SessionLog` 独占写入 `Header`（编译期禁止经 `commit()` 重复提交），第 2..N 行按语义归为 4 组共 **15 种可追加 `LogEvent`**（完整 Rust 结构体与存储接口见 [02-crate-boundaries-and-api.md 第三节](./02-crate-boundaries-and-api.md#34-schema-v4-日志信封header--15-种可追加-logeventcratesrpi-sessionsrcrecordrs)，端到端落盘编排示例见 [03-formats-and-examples.md](./03-formats-and-examples.md)）：

1. **档案与环境（Metadata & Environment：第 1 行 `header` + 2 种可追加）**
   - `header`（第 1 行不可变开户档案：ID、`cwd`、`WorkspaceIdentity`、`origin`、初始模型与标题；由 `SessionLog` 独占落盘）；
   - `session_metadata_updated`（精确三态补丁：`title: { value, source }`、`metadata: Option<Map>`、`archive: archive|unarchive`、切换绑定模型）；
   - `environment_snapshot`（记录生效模型窗口、运行时环境，并经 `snapshotArtifactId` 指向 `artifacts/` 中的完整 `FrozenEnvironment` JSON——含 `AGENTS.md` 原文、Skills 描述与含 Schema 的排序工具列表，保障离线 `GET /context` 100% 字节级同源）。
2. **对话树（Conversation Tree，2 种）**
   - `history_node`：向对话树追加一个不可变 **`HistoryNode`**（复用 `ItemId`，由 `SessionTree::resolve_node_id` 支撑任意子卡片反向寻址；严格互斥的 4 变体：`user` / `assistant` / `tool_result` / `compaction`，直接复用 `InputDelivery` 与 `ContextTrigger`）；
   - `branch_selected`：`checkout` 移动当前分支指针 **`head`**（`headNodeId`）。
3. **上下文瘦身标记（Context Governance，1 种）**
   - `context_pruned`：正交剪枝标记（不进对话树），带 `anchorNodeId`；`checkout` 回退到锚点之前时自动失效，原始 `tool_result` 与原文 `artifactId` 永不丢失。
4. **执行与审批流水（Execution & Approval Journal，10 种）**
   - `run_accepted` / `run_started` / `run_settled`、`input_queued`、`step_started` / `step_completed`（含 `headBefore` 与步前上下文摘要）、`approval_requested` / `permission_decided`、`tool_started` / `tool_settled`（单工具步直接提交 `HistoryNode::ToolResult` 避免 2x 双写，仅多工具并行乱序结算时写 `tool_settled`）。
   - **核心用途**：崩溃逻辑恢复（未结算 Run 标 `interrupted`、未决审批标 `expired`、未收齐工具调用补中断结果，**绝不自动重放工具**）与精确统计。

---

### 4. 运行期的 4 个“管理者”角色（职责零重叠）

| 角色名 | 归属 Crate | 同步/异步 | 通俗职责边界 |
| :--- | :--- | :--- | :--- |
| **`SessionLog`** | `rpi-session` | 纯同步 | **账房（单会话唯一写句柄）**：管单会话独占文件锁、`Draft → 落盘`、校验 → `sync_data` → 状态机 `apply` → 刷 `meta.json`。不懂 LLM/工具/网络。 |
| **`SessionStore`** | `rpi-session` | 纯同步 | **档案室（多会话查询与运维）**：无锁只读列表/搜索/详情/历史/树/附件，以及锁校验的 `fork` / 离线改名 / `delete` / `gc` / `export` / `repair`。不懂 LLM/工具/网络。 |
| **`SessionOwner`** | `rpi-harness` | 异步（Tokio） | **管家（单会话活体调度）**：独占持有 `SessionLog`，接收 `SessionHandle` 命令，驱动 `rpi-agent` 与 `context` 引擎执行 `Run`，管理审批弹窗与内存授权，广播 `ServerEvent`。 |
| **`Runtime`** | `rpi-harness` | 异步（Tokio） | **总管（多活体会话宿主）**：托管所有活跃 `SessionOwner` 任务的注册、查询、关闭（同步清理 `BTreeMap` 任务表防泄漏）与优雅关机。 |

> **一句话记忆**：没打开的会话找 **`SessionStore`（档案室）**；打开跑起来的会话由 **`Runtime`（总管）** 分配一个 **`SessionOwner`（管家）**，管家手里握着该会话唯一的 **`SessionLog`（账房）**。

---

### 5. 全仓统一的 4 组操作动词

HTTP REST、SDK（`LocalClient` / `HttpClient`）、CLI 与 TUI 严格共用同一套动词语义：

| 组别 | 动词 | 精确语义与边界 |
| :--- | :--- | :--- |
| **生命周期** | `create` / `open` / `close` / `archive` / `delete` | 驱动 `Draft / Loaded / Persisted / Deleted` 状态流转；`open` 唤醒时**不继承**上次运行的内存临时授权（`allow_session`）。 |
| **任务执行** | `submit` / `steer` / `follow_up` / `cancel` / `approve` | 同一会话同时最多 1 个活跃 `Run`；忙时新 `submit` 严格 `409 session_busy`，中途注入必须显式指定 `runId`。 |
| **历史演进** | `checkout` / `fork` / `prune` / `compact` | **全部非破坏性、绝不静默修改工作区代码文件**：<br/>• `checkout`：原地移动当前分支头 `head`；<br/>• `fork`：复制祖先链、有效剪枝与依赖附件，创建独立新会话；<br/>• `prune`：零 LLM 成本折叠旧工具输出为占位符；<br/>• `compact`：调模型总结旧历史，追加 `compaction` 节点。 |
| **运维治理** | `list` / `gc` / `export` / `repair` | 多维查询与前缀解析、安全清理过期归档与孤立 `.tmp`、脱敏 Markdown/JSON 导出、日志校验与 `meta.json` 重建。 |

---

## 四、防串词收敛对照表（全仓强制遵守）

| 废弃 / 易混淆旧词 | 统一新词 | 约束说明 |
| :--- | :--- | :--- |
| `Fact` / `Record` / `LogEntry` | **`LogRecord`** + **`LogEvent`** | 仅用于 `rpi-session` 持久化层 |
| `SessionEntry` / `Custom("rpi.input" \| "rpi.summary")` | **`HistoryNode`**（4 变体） | 彻底与 `AgentMessage` 解耦 |
| `SessionTree.cursor` | **`SessionTree.head`**（`head_node_id` / `head_item_id`） | `cursor` 专留给分页 |
| 裸 `parent_session_id` / 双存 `kind`+`origin` | 唯一存储 **`SessionOrigin`**（`SessionKind` 仅派生过滤） | 显式区分 `user` / `fork` / `subagent`，零非法状态组合 |
| 双 bool `ephemeral` + `materialized` / 旧 `PersistenceMode` | 3 态枚举 **`SessionStorage`**（`memory \| draft \| persisted`） | 与 `loaded: bool` 正交，消除非法布尔组合与平行枚举 |
| 重复的 `cwd` + `workspace.cwd` | 顶层唯一 **`cwd`** + `WorkspaceIdentity`（`projectId`/`repoRoot`/`gitBranch`） | 绝不重复存两份路径 |
| `ArtifactWriter`（带读方法） / `UserSource` / 双 Trigger | **`ArtifactStore`** / 复用 **`InputDelivery`** / 统一 **`ContextTrigger`** | 命名名实相符，砍掉冗余平行枚举 |
| JSON 大小写混搭（`snake_case` 嵌 `camelCase`） | 全仓 JSON 100% 统一 **`camelCase`**（仅 `config.toml` 用 `snake_case`） | 零包装转换、`jq` 排障零心智负担 |
| `ContextProjection` / `PromptSnapshot` | **`SessionContext`**（内部，由 `build_session_context` 构建）→ **`SessionContextView`**（对外） | 在线/离线唯一构建管线 |
| 两套 `fresh_session_id()` | **`rpi_session::fresh_session_id()`** | 删除 `rpi-server` 重复实现 |
| `Turn`（二义性旧词） | **禁用** | 严格用 `Run`（用户任务）与 `Step`（步迭代） |
