# Session 文件格式与端到端内容编排示例

本文用**同一个真实会话从创建、执行、剪枝、切分支、压缩到分叉与导出的完整过程**，具体展示磁盘目录结构、`events.jsonl`、`meta.json`、`artifacts/`、三种视图对照、控制面 API 响应、`config.toml` 配置以及 CLI 输出的真实编排格式。

> 说明：
> - **全仓 JSON 100% 统一 `camelCase`**（`events.jsonl`、`meta.json`、冻结环境快照、HTTP 控制面 API、SSE、OpenAPI 全部 `camelCase`，枚举 tag/变体 `snake_case`）；仅 `config.toml` 遵循 TOML 惯例使用 `snake_case`；
> - `Sequence`（`recordSeq`）全仓统一序列化为十进制字符串（如 `"1"`），防止 JS/JSON 64 位精度丢失；
> - 文中的默认数字与具体 ID 均为参考示例，字段契约与 [01-concepts-and-architecture.md](./01-concepts-and-architecture.md)、[02-crate-boundaries-and-api.md](./02-crate-boundaries-and-api.md) 及 [03-session-persistence.md](../context-management/03-session-persistence.md) 的 Rust 结构体定义 100% 一致。

---

## 示例 1：磁盘目录全景（`$RPI_HOME/sessions/`）

```text
~/.rpi/sessions/
│
│  # （说明：刚打开 TUI 还没发消息的 Draft 会话仅在内存，磁盘上不建目录，退出即消失）
│
├── ses_01JXYZ001/                        # 主会话（0700，自包含自治目录）
│   ├── events.jsonl                      # 唯一真相源追加日志（Schema v4，0600，持有独占写锁）
│   ├── meta.json                         # ~600B 派生名片缓存（0600，校验通过 O(1) 读取）
│   ├── artifacts/                        # 会话私有附件目录（0700）
│   │   ├── art_0000.json                 # 冻结的完整环境快照（AGENTS.md 原文 + Skills + 含 Schema 工具表）
│   │   ├── art_0001.png                  # 用户贴入的报错截图原始二进制（不写 base64 进 JSONL）
│   │   └── art_0002.txt                  # 超限被截断的 `cargo test` 完整输出原文
│   └── backups/                          # 异常断电尾行修复备份目录（0700）
│       └── tail-20261220T031500Z.jsonl
│
├── ses_01JXYZ002/                        # 从 ses_01JXYZ001 的 itm_0003 分叉出的独立会话
│   ├── events.jsonl                      # 仅含祖先链 + 有效剪枝 + 最新环境快照（新 recordSeq 从 1 起）
│   ├── meta.json                         # 独立名片（origin: fork）
│   └── artifacts/
│       ├── art_0000.json                 # 硬链接自父会话的冻结环境快照
│       └── art_0001.png                  # 硬链接（跨设备回退拷贝）自父会话，删父会话不受影响
│
└── ses_01JXYZ003/                        # 由 ses_01JXYZ001 的 run_000001 派生的子会话（Subagent）
    ├── events.jsonl                      # origin.type: subagent（派生 kind=subagent），默认列表折叠隐藏
    ├── meta.json
    └── artifacts/
```

---

## 示例 2：`events.jsonl` 清晰格式拆解（Schema v4）

> **格式说明**：磁盘上 `events.jsonl` 是标准的 **NDJSON（每行一条压缩后的单行 JSON + `\n`）**。为了便于阅读，下面先拆解**通用行信封**，再按 4 类事件给出**格式化展开后的 JSON**，最后附上真实落盘的物理形态。

### 2A. 每一行共享的通用信封（`LogRecord`）

每一行记录都固定长这样——外层 3 个信封字段 + 平铺载荷（全量 `camelCase`，由 `type` 区分第 1 行 `header` 与后续 15 种 `LogEvent`）：

```json
{
  "schemaVersion": 4,                  // 固定为 4，严格校验，不兼容旧版 v3
  "recordSeq": "1",                    // Sequence：从 "1" 起严格连续递增的十进制字符串，断号即判 Corrupt
  "timestamp": "2026-12-20T03:00:00Z", // UTC ISO-8601 写入时间
  "type": "<event_type>",              // 事件类型（第 1 行 header + 4 组 15 种 LogEvent）
  "...": "具体事件字段平铺在这里"
}
```

---

### 2B. 第 1 组：档案与环境（`header` / `environment_snapshot` / `session_metadata_updated`）

**① `recordSeq: "1"` — `header`（第 1 行，由 `SessionLog` 独占写入的不可变开户档案）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "1",
  "timestamp": "2026-12-20T03:00:00Z",
  "type": "header",
  "sessionId": "ses_01JXYZ001",
  "cwd": "/Users/dev/rpi",             // 唯一工作目录字段，workspace 内不再重复存 cwd
  "workspace": {
    "projectId": "git:9a4f2c10e8b1",
    "repoRoot": "/Users/dev/rpi",
    "gitBranch": "main"
  },
  "origin": { "type": "user" },        // 唯一血缘真相源（user | fork | subagent），不再冗余落盘 kind
  "model": { "id": "anthropic/claude-sonnet-4-5", "provider": "anthropic" },
  "createdAt": "2026-12-20T03:00:00Z"
}
```

**② `recordSeq: "2"` — `environment_snapshot`（轻量索引 + 指向 `artifacts/art_0000.json` 的完整冻结环境，保障离线 `GET /context` 100% 字节级同源）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "2",
  "timestamp": "2026-12-20T03:00:00Z",
  "type": "environment_snapshot",
  "model": {
    "id": "anthropic/claude-sonnet-4-5",
    "contextWindow": 200000,
    "maxOutputTokens": 8192
  },
  "runtime": {
    "os": "macOS 15.3 (arm64)",
    "shell": "/bin/zsh",
    "permissionMode": "auto",
    "sandbox": "workspace-write (seatbelt)",
    "gitBranch": "main"
  },
  "snapshotArtifactId": "art_0000",    // artifacts/art_0000.json 存完整 FrozenEnvironment（AGENTS.md 原文 + Skills + 含 Schema 工具定义）
  "instructionCount": 1,
  "skillCount": 2,
  "toolCount": 14
}
```

**③ `recordSeq: "17"` — `session_metadata_updated`（精确三态补丁：改名 / 归档与取消归档 / 替换或清空 metadata / 切模型）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "17",
  "timestamp": "2026-12-20T03:00:21Z",
  "type": "session_metadata_updated",
  "title": {
    "value": "排查 SessionOwner 并发审批死锁",
    "source": "user"                   // 原子绑定标题与来源，用户手改后永不被 auto_title 覆盖
  },
  "updatedAt": "2026-12-20T03:00:21Z"
}
```
> 取消归档时写入 `"archive": { "op": "unarchive" }`，归档时写入 `"archive": { "op": "archive", "at": "..." }`；省略字段表示不改动。

---

### 2C. 第 2 组：对话树（`history_node` 4 变体 + `branch_selected`）

所有真正构成聊天历史的节点都通过 `type: "history_node"` 追加，`node` 内用 `kind` 严格区分 4 种互斥形态，靠 `parentId` 串成不可变树：

**① 用户节点（`kind: "user"`，直接复用 `delivery`，图片先落盘 `art_0001.png`，日志只记引用）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "5",
  "timestamp": "2026-12-20T03:00:02Z",
  "type": "history_node",
  "node": {
    "id": "itm_000001",
    "runId": "run_000001",
    "stepIndex": 1,
    "createdAt": "2026-12-20T03:00:02Z",
    "kind": "user",
    "delivery": "prompt",              // prompt | steer | follow_up（与可选 skill 正交）
    "parts": [
      { "type": "text", "text": "帮我排查一下 session owner 的并发审批死锁，附图是测试报错" },
      { "type": "image", "artifactId": "art_0001", "mediaType": "image/png", "bytes": 184320 }
    ]
  }
}
```

**② 模型回复节点（`kind: "assistant"`，一次推理的思考/文本/工具调用作为不可拆分的树节点）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "7",
  "timestamp": "2026-12-20T03:00:05Z",
  "type": "history_node",
  "node": {
    "id": "itm_000002",
    "parentId": "itm_000001",
    "runId": "run_000001",
    "stepIndex": 1,
    "createdAt": "2026-12-20T03:00:05Z",
    "kind": "assistant",
    "origin": {
      "provider": "anthropic",
      "api": "anthropic-messages",
      "model": "claude-sonnet-4-5"
    },
    "content": [
      { "type": "thinking", "thinking": "先跑一下审批回归测试复现死锁...", "signature": "EqoB..." },
      { "type": "text", "text": "我先运行 `rpi-harness` 的审批测试来复现问题。" },
      { "type": "tool_call", "id": "toolu_01", "name": "bash", "arguments": { "command": "cargo test -p rpi-harness approval" } }
    ],
    "toolOrigins": { "toolu_01": "builtin" },
    "itemIds": ["itm_000002", "itm_000003", "itm_000004"]
  }
}
```

**③ 工具结果节点（`kind: "tool_result"`，大输出截断预览 + 完整原文 `artifactId`；单工具步直接结算，无需再双写 `tool_settled`）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "12",
  "timestamp": "2026-12-20T03:00:14Z",
  "type": "history_node",
  "node": {
    "id": "itm_000005",
    "parentId": "itm_000002",
    "runId": "run_000001",
    "stepIndex": 1,
    "createdAt": "2026-12-20T03:00:14Z",
    "kind": "tool_result",
    "callId": "toolu_01",
    "toolName": "bash",
    "origin": "builtin",
    "content": "Compiling rpi-harness...\n... [truncated: full output in art_0002] ...\ntest approval_cancel_race ... FAILED",
    "isError": true,
    "truncated": true,
    "artifactId": "art_0002",
    "originalBytes": 96460,
    "originalLines": 1380,
    "approvalId": "apr_01JXYZ...",
    "approvalOutcome": "allow_once"
  }
}
```

**④ 压缩检查点节点（`kind: "compaction"`，不删历史节点，只记录摘要与保留边界）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "20",
  "timestamp": "2026-12-20T03:20:00Z",
  "type": "history_node",
  "node": {
    "id": "itm_000007",
    "parentId": "itm_000006",
    "createdAt": "2026-12-20T03:20:00Z",
    "kind": "compaction",
    "trigger": "manual",
    "isSplitRun": false,
    "summarizedThrough": "itm_000005",
    "retainedFrom": "itm_000006",
    "summary": "### Goal & Constraints\n- 修复 SessionOwner 并发审批死锁...",
    "workingSet": {
      "modifiedFiles": [],
      "readFiles": ["crates/rpi-harness/src/session/owner.rs"],
      "activeSkills": [],
      "nestedInstructions": []
    }
  }
}
```

**⑤ 切换分支游标（`branch_selected`，移动 `head`，不删原分支）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "19",
  "timestamp": "2026-12-20T03:10:00Z",
  "type": "branch_selected",
  "headNodeId": "itm_000001"         // 将当前活跃分支头移回 itm_000001，后续提问将分叉出新枝
}
```

---

### 2D. 第 3 组：上下文瘦身标记（`context_pruned`）

正交标记，不插入对话树、不删原节点；若 `checkout` 回退到 `anchorNodeId` 之前，该剪枝自动失效：

```json
{
  "schemaVersion": 4,
  "recordSeq": "18",
  "timestamp": "2026-12-20T03:08:00Z",
  "type": "context_pruned",
  "anchorNodeId": "itm_000006",
  "trigger": "manual",
  "targets": [
    {
      "nodeId": "itm_000005",
      "callId": "toolu_01",
      "reason": "manual",
      "artifactId": "art_0002",
      "savedTokens": 1420
    }
  ]
}
```

---

### 2E. 第 4 组：执行与审批流水（崩溃恢复与统计）

以下记录不改变聊天树本身，专门用于在断电/强杀后做确定性恢复（绝不重放工具）和每步耗时/Token 审计：

- `run_accepted` / `run_started` / `run_settled`（Run 起止与终态汇总）
- `input_queued`（运行中插队 `steer` / 排队 `follow_up`）
- `step_started` / `step_completed`（单步 `StepSummary` + `headBefore` + 步前上下文快照）
- `approval_requested` / `permission_decided`（审批屏障落盘）
- `tool_started` / `tool_settled`（仅多工具并行乱序结算时写 `tool_settled` 暂存；单工具步直接提交 `HistoryNode::ToolResult` 避免 2x 双写）

以 `approval_requested` 与 `step_completed` 为例（全量 `camelCase`，与内嵌协议结构体零风格割裂）：

```json
{
  "schemaVersion": 4,
  "recordSeq": "8",
  "timestamp": "2026-12-20T03:00:05Z",
  "type": "approval_requested",
  "nodeId": "itm_000002",
  "request": {
    "id": "apr_01JXYZ...",
    "runId": "run_000001",
    "stepIndex": 1,
    "itemId": "itm_000004",
    "callId": "toolu_01",
    "kind": "command_execution",
    "toolName": "bash",
    "origin": "builtin",
    "reason": "command requires approval",
    "status": "pending"
  }
}
```

```json
{
  "schemaVersion": 4,
  "recordSeq": "13",
  "timestamp": "2026-12-20T03:00:14Z",
  "type": "step_completed",
  "summary": {
    "stepIndex": 1,
    "runId": "run_000001",
    "sessionId": "ses_01JXYZ001",
    "status": "completed",
    "modelId": "anthropic/claude-sonnet-4-5",
    "finishReason": "tool_calls",
    "itemIds": ["itm_000002", "itm_000003", "itm_000004"],
    "retryCount": 0,
    "startedAt": "2026-12-20T03:00:02Z",
    "completedAt": "2026-12-20T03:00:14Z",
    "usage": {
      "inputTokens": 7820,
      "outputTokens": 290,
      "cacheReadTokens": 0,
      "cacheWriteTokens": 5600,
      "reasoningTokens": 140,
      "totalTokens": 8110
    }
  },
  "headBefore": "itm_000001",
  "context": {
    "prefixHash": "sha256:4c8e...",
    "budgetSource": "estimated",
    "inputTokens": 7760,
    "breakdown": { "system": 1850, "tools": 3950, "history": 1960 },
    "prunedCount": 0,
    "thinkingStrippedCount": 0
  }
}
```

---

### 2F. 实际落盘时的物理文件形态（每条一行 `\n` 结尾）

真正写进 `ses_01JXYZ001/events.jsonl` 时，上面每一段 JSON 都会压缩为单行、末尾加 `\n` 并 `sync_data()`：

```text
第 1 行: {"schemaVersion":4,"recordSeq":"1","timestamp":"2026-12-20T03:00:00Z","type":"header",...}\n
第 2 行: {"schemaVersion":4,"recordSeq":"2","timestamp":"2026-12-20T03:00:00Z","type":"environment_snapshot",...}\n
第 3 行: {"schemaVersion":4,"recordSeq":"3","timestamp":"2026-12-20T03:00:02Z","type":"run_accepted",...}\n
...
第 19 行: {"schemaVersion":4,"recordSeq":"19","timestamp":"2026-12-20T03:10:00Z","type":"branch_selected","headNodeId":"itm_000001"}\n
```

---

## 示例 3：直观对照“1 份真相 → 3 种视图”

以上面 `recordSeq: "7"`（`Assistant` 节点 `itm_000002`）和 `recordSeq: "12"`（`ToolResult` 节点 `itm_000005`）为例，看同一份底层数据在三个地方分别长什么样：

| 层次 | 产出者 | 具体形态 |
| :--- | :--- | :--- |
| **真相源：`HistoryNode`** | `rpi-session` | **2 个不可变树节点**：<br/>• `itm_000002` (`kind: assistant`, `content: [thinking, text, tool_call(toolu_01)]`)<br/>• `itm_000005` (`kind: tool_result`, `parentId: itm_000002`, `callId: toolu_01`, `artifactId: art_0002`) |
| **视图 2：UI 卡片 (`GET /items`)** | `rpi-session::SessionState::query_items` | **3 张独立展示卡片**（结果已自动合并进对应工具卡片）：<br/>1. `itm_000002` (`type: reasoning`, text: `"先跑一下..."`)<br/>2. `itm_000003` (`type: assistant_message`, `phase: commentary`, text: `"我先运行..."`)<br/>3. `itm_000004` (`type: tool_call`, `callId: toolu_01`, `status: failed`, `output: "Compiling..."`, `artifactId: "art_0002"`, `approvalOutcome: "allow_once"`) |
| **视图 3：模型输入 (`CompiledContext`)** | `rpi-harness::context::compile` | **2 条 LLM 消息**（若已被 `recordSeq: "18"` Prune，工具结果自动变为短占位符）：<br/>1. `role: assistant` -> `[thinking, text, tool_use(toolu_01)]`<br/>2. `role: user` -> `[tool_result(toolu_01): "[pruned: ... in artifact art_0002]"]` |

---

## 示例 4：`meta.json` 派生名片格式与自愈规则

`ses_01JXYZ001/meta.json` 始终控制在 ~600 字节内，在关键边界（物化、`RunSettled`、改名/归档、切分支、关闭）通过 `.meta.tmp -> rename` 原子刷新：

```json
{
  "schemaVersion": 4,
  "eventsLen": 4128,
  "recordSeq": "17",
  "sessionId": "ses_01JXYZ001",
  "origin": { "type": "user" },
  "cwd": "/Users/dev/rpi",
  "workspace": {
    "projectId": "git:9a4f2c10e8b1",
    "repoRoot": "/Users/dev/rpi",
    "gitBranch": "main"
  },
  "title": "排查 SessionOwner 并发审批死锁",
  "titleSource": "user",
  "model": {
    "id": "anthropic/claude-sonnet-4-5",
    "provider": "anthropic"
  },
  "status": "idle",
  "runCount": 1,
  "itemCount": 6,
  "usage": {
    "inputTokens": 17230,
    "outputTokens": 470,
    "cacheReadTokens": 7600,
    "cacheWriteTokens": 7410,
    "reasoningTokens": 140,
    "totalTokens": 17700
  },
  "lastMessagePreview": "已定位到 `approval_cancel_race` 死锁根因：等待审批通道时仍持有状态借用。",
  "createdAt": "2026-12-20T03:00:00Z",
  "updatedAt": "2026-12-20T03:00:21Z"
}
```

**防漂移校验规则（`SessionStore::list` 读取流程）**：
1. 先 `stat(ses_xxx/events.jsonl)` 拿到实时字节长度 `actual_len`；
2. 读 `ses_xxx/meta.json`：若 `meta.schemaVersion == 4 && meta.eventsLen == actual_len` → **直接命中快路径返回**（零 JSONL 解析）；
3. 若 `meta.json` 不存在、JSON 损坏、或 `eventsLen != actual_len`（例如上次断电未来得及刷名片）→ **静默回退到无锁只读回放 `events.jsonl`**，结果 100% 准确；待下次 `open` 或执行 `rpi session repair` 时自动重写最新 `meta.json`。

---

## 示例 5：`artifacts/` 附件编排与双端点读取接口

为保证 OpenAPI 3.1 与 `RpiClient` 强类型契约清晰，原始字节流与文本按行分页拆分为两个正交端点：

### 5A. 文本附件按行分页读取（`/lines`，始终返回 JSON）
请求：`GET /v1/sessions/ses_01JXYZ001/artifacts/art_0002/lines?offset=1370&limit=20`（`offset` 为 **1-based** 起始行号，`lines` 返回**原始行文本**，行号前缀由 CLI/UI 自行渲染）

```json
{
  "artifactId": "art_0002",
  "mediaType": "text/plain; charset=utf-8",
  "totalBytes": 96460,
  "totalLines": 1380,
  "offset": 1370,
  "limit": 20,
  "hasMore": false,
  "lines": [
    "running 12 tests",
    "test session::approval_tests::allow_once_flow ... ok",
    "test session::approval_tests::approval_cancel_race ... FAILED",
    "",
    "failures:",
    "    session::approval_tests::approval_cancel_race"
  ]
}
```

### 5B. 原始字节流读取（图片或原始文本下载）
请求：`GET /v1/sessions/ses_01JXYZ001/artifacts/art_0001`  
响应：`200 OK`，`Content-Type: image/png`，`Content-Length: 184320`，响应体为 `artifacts/art_0001.png` 原始字节流（对图片调用 `/lines` 返回 `422 non_text_artifact`）。

---

## 示例 6：`fork` 分叉会话 vs `subagent` 子会话的 `header` 对比

两者都不再混用裸 `parent_session_id`，且**只存储唯一的 `origin` 字段**；列表展示角色 `SessionKind` 直接由 `origin.kind()` 派生，杜绝非法状态组合：

| 对比项 | `fork` 分叉会话 | `subagent` 子会话 |
| :--- | :--- | :--- |
| **`origin`**（唯一落盘字段） | `{ "type": "fork", "sourceSessionId", "sourceItemId" }` | `{ "type": "subagent", "parentSessionId", "parentRunId", "parentCallId", "role" }` |
| **派生角色 `origin.kind()`** | `primary`（和普通主会话一样，默认显示在列表里） | `subagent`（默认列表隐藏，按父会话展开查看） |
| **初始内容** | 继承 `root..=sourceItemId` 祖先链 + 最新环境快照 + 有效剪枝 + 引用附件 | 全新空白上下文，独立执行子任务 |

### 6A. 分叉子会话 `ses_01JXYZ002/events.jsonl`（格式化展开）

用户从 `ses_01JXYZ001` 的 `itm_000005` 节点执行 `fork`，尝试另一种修复方案（实际落盘为单行 JSON + `\n`）：

**① `recordSeq: "1"` — `header`（记录精确分叉来源与节点）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "1",
  "timestamp": "2026-12-20T03:12:00Z",
  "type": "header",
  "sessionId": "ses_01JXYZ002",
  "cwd": "/Users/dev/rpi",
  "workspace": {
    "projectId": "git:9a4f2c10e8b1",
    "repoRoot": "/Users/dev/rpi",
    "gitBranch": "main"
  },
  "origin": {
    "type": "fork",                            // 派生 kind=primary，正常出现在列表与 resume 中
    "sourceSessionId": "ses_01JXYZ001",        // 来自哪个源会话
    "sourceItemId": "itm_000005"               // 精确分叉自哪个对话节点
  },
  "model": { "id": "anthropic/claude-sonnet-4-5", "provider": "anthropic" },
  "title": "排查 SessionOwner 并发审批死锁 (方案B)",
  "titleSource": "user",
  "createdAt": "2026-12-20T03:12:00Z"
}
```

**② `recordSeq: "2"` — 继承自源路径的 `environment_snapshot`（硬链接对应 `art_0000.json` 冻结环境）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "2",
  "timestamp": "2026-12-20T03:00:00Z",
  "type": "environment_snapshot",
  "model": { "id": "anthropic/claude-sonnet-4-5", "contextWindow": 200000, "maxOutputTokens": 8192 },
  "runtime": {
    "os": "macOS 15.3 (arm64)",
    "shell": "/bin/zsh",
    "permissionMode": "auto",
    "sandbox": "workspace-write (seatbelt)",
    "gitBranch": "main"
  },
  "snapshotArtifactId": "art_0000",
  "instructionCount": 1,
  "skillCount": 2,
  "toolCount": 14
}
```

**③ `recordSeq: "3"..N` — 依次写入祖先链上的 `history_node`（省略 `runId`/`stepIndex`，不再耦合旧 Run）**
```json
{
  "schemaVersion": 4,
  "recordSeq": "3",
  "timestamp": "2026-12-20T03:00:02Z",
  "type": "history_node",
  "node": {
    "id": "itm_000001",
    "createdAt": "2026-12-20T03:00:02Z",
    "kind": "user",
    "delivery": "prompt",
    "parts": [
      { "type": "text", "text": "帮我排查一下 session owner 的并发审批死锁，附图是测试报错" },
      { "type": "image", "artifactId": "art_0001", "mediaType": "image/png", "bytes": 184320 }
    ]
  }
}
```

- `ses_01JXYZ002/artifacts/` 中自动硬链接（跨设备回退拷贝）被祖先链引用的 `art_0000.json`、`art_0001.png` 与 `art_0002.txt`；
- 之后两个会话完全独立，删除 `ses_01JXYZ001` 不会破坏 `ses_01JXYZ002`。

---

### 6B. Subagent 子会话 `ses_01JXYZ003/events.jsonl`（`header` 格式化展开）

```json
{
  "schemaVersion": 4,
  "recordSeq": "1",
  "timestamp": "2026-12-20T03:01:00Z",
  "type": "header",
  "sessionId": "ses_01JXYZ003",
  "cwd": "/Users/dev/rpi",
  "workspace": {
    "projectId": "git:9a4f2c10e8b1",
    "repoRoot": "/Users/dev/rpi",
    "gitBranch": "main"
  },
  "origin": {
    "type": "subagent",                        // 派生 kind=subagent：默认列表隐藏，不污染主列表
    "parentSessionId": "ses_01JXYZ001",        // 所属父会话
    "parentRunId": "run_000001",               // 由父会话哪个 Run 派生
    "parentCallId": "toolu_09",                // 对应哪个子任务工具调用
    "role": "codebase-researcher"              // 子 Agent 角色标识
  },
  "model": { "id": "anthropic/claude-sonnet-4-5", "provider": "anthropic" },
  "title": "Search all lock usages in rpi-harness",
  "titleSource": "auto",
  "createdAt": "2026-12-20T03:01:00Z"
}
```

- 因为 `origin.kind() == subagent`，默认 `GET /v1/sessions`（`kind=primary`）与 `rpi session ls` 不会把它混进主列表；传入 `?parentSessionId=ses_01JXYZ001&kind=subagent` 可按父会话精确展开。

---

## 示例 7：控制面 API 响应与 `config.toml` 配置编排

### 7A. `GET /v1/sessions?projectId=git:9a4f2c10e8b1&q=死锁`
```json
{
  "data": [
    {
      "id": "ses_01JXYZ002",
      "title": "排查 SessionOwner 并发审批死锁 (方案B)",
      "titleSource": "user",
      "origin": {
        "type": "fork",
        "sourceSessionId": "ses_01JXYZ001",
        "sourceItemId": "itm_000005"
      },
      "cwd": "/Users/dev/rpi",
      "workspace": {
        "projectId": "git:9a4f2c10e8b1",
        "repoRoot": "/Users/dev/rpi",
        "gitBranch": "main"
      },
      "loaded": false,
      "storage": "persisted",
      "status": "idle",
      "model": { "id": "anthropic/claude-sonnet-4-5", "provider": "anthropic" },
      "recordSeq": "5",
      "runCount": 0,
      "itemCount": 3,
      "activeSubscribers": 0,
      "usage": { "inputTokens": 0, "outputTokens": 0, "totalTokens": 0 },
      "lastMessagePreview": "Compiling rpi-harness... test approval_cancel_race ... FAILED",
      "createdAt": "2026-12-20T03:12:00Z",
      "updatedAt": "2026-12-20T03:12:00Z"
    },
    {
      "id": "ses_01JXYZ001",
      "title": "排查 SessionOwner 并发审批死锁",
      "titleSource": "user",
      "origin": { "type": "user" },
      "cwd": "/Users/dev/rpi",
      "workspace": {
        "projectId": "git:9a4f2c10e8b1",
        "repoRoot": "/Users/dev/rpi",
        "gitBranch": "main"
      },
      "loaded": true,
      "storage": "persisted",
      "status": "idle",
      "model": { "id": "anthropic/claude-sonnet-4-5", "provider": "anthropic" },
      "recordSeq": "17",
      "eventSeq": "42",
      "runCount": 1,
      "itemCount": 6,
      "activeSubscribers": 1,
      "usage": { "inputTokens": 17230, "outputTokens": 470, "totalTokens": 17700 },
      "lastMessagePreview": "已定位到 `approval_cancel_race` 死锁根因：等待审批通道时仍持有状态借用。",
      "createdAt": "2026-12-20T03:00:00Z",
      "updatedAt": "2026-12-20T03:00:21Z"
    }
  ],
  "hasMore": false
}
```

### 7B. `GET /v1/sessions/ses_01JXYZ001/tree`（切分支后）
```json
{
  "sessionId": "ses_01JXYZ001",
  "headItemId": "itm_000001",
  "recordSeq": "19",
  "nodes": [
    { "itemId": "itm_000001", "parentItemId": null,         "nodeKind": "user",        "onActivePath": true,  "preview": "帮我排查一下 session owner 的并发审批死锁...", "createdAt": "2026-12-20T03:00:02Z" },
    { "itemId": "itm_000002", "parentItemId": "itm_000001", "nodeKind": "assistant",   "onActivePath": false, "preview": "我先运行 rpi-harness 的审批测试...",           "createdAt": "2026-12-20T03:00:05Z" },
    { "itemId": "itm_000005", "parentItemId": "itm_000002", "nodeKind": "tool_result", "onActivePath": false, "preview": "[bash error] approval_cancel_race FAILED",     "createdAt": "2026-12-20T03:00:14Z" },
    { "itemId": "itm_000006", "parentItemId": "itm_000005", "nodeKind": "assistant",   "onActivePath": false, "preview": "已定位到 approval_cancel_race 死锁根因...",    "createdAt": "2026-12-20T03:00:19Z" }
  ]
}
```
> 传入 `?includeItems=true` 时，每个节点通过 `items: Vec<Item>` 返回该节点投影出的全部卡片（例如 `itm_000002` 返回对应的 `reasoning` + `assistant_message` + `tool_call` 三张卡片）。

### 7C. `$RPI_HOME/config.toml` 中 `[sessions]` 配置节
```toml
[sessions]
lazy_materialize = true       # 默认延迟到首次 Run / Rename 才建目录落盘
auto_title = false            # 默认关闭，保持零额外模型调用
# auto_title_model = "anthropic/claude-haiku-4-5"
max_loaded_sessions = 32      # 常驻 Daemon 最大同时加载会话数（超限 LRU 驱逐无订阅空闲会话）
draft_ttl_seconds = 60        # 无订阅者 Draft 会话内存宽限期
retention_days = 90           # `rpi session gc` 清理已归档会话默认保留天数
max_disk_mb = 2048            # 磁盘软上限告警线
```

---

## 示例 8：CLI 输出与脱敏 Markdown 导出编排

### 8A. `rpi session ls`（在子目录 `crates/rpi-harness` 运行，自动按项目根聚合）
```text
Project: /Users/dev/rpi (git:9a4f2c10e8b1)

ID              STATE    RUNS  BRANCH  UPDATED   TITLE
ses_01JXYZ002   disk     0     main    2m ago    排查 SessionOwner 并发审批死锁 (方案B) [fork:ses_01JXYZ001]
ses_01JXYZ001   loaded   1     main    12m ago   排查 SessionOwner 并发审批死锁
```

### 8B. `rpi session gc --dry-run`
```text
Dry run (no files removed):
  archived sessions > 90d:   3 sessions (41.2 MB)
  orphan artifact tempfiles: 2 files (1.4 MB)
  stale tail backups > 30d:  1 file (12 KB)
Total reclaimable: 42.6 MB
Run without `--dry-run` to apply.
```

### 8C. `rpi session export ses_01JXYZ001 --format md --redact`
```markdown
# 排查 SessionOwner 并发审批死锁

- **Session**: `ses_01JXYZ001`
- **Project**: `git:9a4f2c10e8b1` (`main`)
- **Model**: `anthropic/claude-sonnet-4-5`
- **Usage**: 17,230 in / 470 out (7,600 cache read)

---

## User (`itm_000001`, 2026-12-20 03:00:02 UTC)

帮我排查一下 session owner 的并发审批死锁，附图是测试报错

> Attachment: `art_0001` (`image/png`, 180 KB)

## Assistant (`itm_000002`, Step 1)

我先运行 `rpi-harness` 的审批测试来复现问题。

### Tool: `bash` (`allow_once`, error)
```sh
cargo test -p rpi-harness approval
```
```text
Compiling rpi-harness...
... [truncated: omitted 1,248 lines (94.2 KB); full output in art_0002] ...
test approval_cancel_race ... FAILED
```

## Assistant (`itm_000006`, Step 2)

已定位到 `approval_cancel_race` 死锁根因：等待审批通道时仍持有状态借用。
```

---

## 示例 9：多进程并发读写冲突实景推演

假设进程 A（共享 Daemon）正活跃打开 `ses_01JXYZ001` 并执行工具，此时进程 B（另一个 `rpi --embedded` 或离线脚本）并发访问同一目录：

```text
时间线   进程 A (Daemon, 持有 events.jsonl 排他锁)      进程 B (另一进程)
─────────────────────────────────────────────────────────────────────────────────────
t1       SessionLog::open() -> File::try_lock() 成功
         正在追加第 12 行（刚写了一半字节，尚未写 \n）
                                                        rpi session ls (无锁只读):
t2                                                      1. stat(events.jsonl) 发现长度 != meta.eventsLen
                                                        2. 自动回退只读回放 events.jsonl
                                                        3. 忽略末尾不完整半行，安全返回第 1~11 行一致快照 ✅

t3       第 12 行写完 \n 并 sync_data()
         写 .meta.tmp -> sync_data -> rename(meta.json)
                                                        rpi --embedded resume ses_01JXYZ001 (尝试抢写):
t4                                                      File::try_lock() -> WouldBlock
                                                        立刻返回 423 session_locked（绝不写花日志）✅

                                                        rpi --embedded session rm ses_01JXYZ001 (尝试删除):
t5                                                      File::try_lock() -> WouldBlock
                                                        立刻返回 423 session_locked（绝不误删活会话）✅

t6       进程 A 关闭会话（或被 kill -9 崩溃）
         -> 内核立即释放 fd 排他锁，无任何僵尸 .lock 文件
                                                        rpi --embedded session rm ses_01JXYZ001:
t7                                                      1. 对 events.jsonl try_lock() 成功
                                                        2. 持锁 rename ses_01JXYZ001/ -> .deleting-ses_01JXYZ001-xxx/
                                                        3. sync_dir(sessions/) -> 递归删除隐藏目录 -> 释放锁 ✅
```

完整锁模型与边界说明见 [02-crate-boundaries-and-api.md 第七节](./02-crate-boundaries-and-api.md#七多进程并发读写冲突与文件锁机制)。
