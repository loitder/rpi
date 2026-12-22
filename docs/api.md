# rpi 控制面 API、线协议与配置规范

本文定义 `rpi` 控制面的线协议契约（`rpi-protocol`）、统一配置文件（`config.toml`）、安全与鉴权边界、HTTP REST 端点、错误码映射及 SSE 实时事件流。整体架构、四层领域模型（`Session → Run → Step → Item`）与权限审批语义见 [整体架构](architecture.md)。

## 1. 线格式契约（`rpi-protocol`）

所有 JSON 结构体字段统一 `camelCase`，枚举变体统一 `snake_case`（SSE 事件 `type` 为点分小写如 `step.started`），时间戳为 ISO-8601 UTC 字符串（以 `Z` 结尾），所有实体 ID 与 64 位序号一律序列化为字符串：

- **带前缀强校验 ID**：`SessionId`（`ses_*`）、`RunId`（`run_*`）、`ItemId`（`itm_*`）、`ApprovalId`（`apr_*`）、`ArtifactId`（`art_*`），后缀非空且仅含 `[A-Za-z0-9_-]`，构造与反序列化即校验。
- **双游标序号**：`Sequence(u64)` 严格按十进制字符串编解码（如 `"0"`、`"42"`），避免 JS/JSON 精度丢失。
- **统一分页信封**：`ListPage<T> { data, hasMore, nextCursor?, meta?: { recordSeq? } }`。
- **多模态输入**：`Input` 反序列化同时接受纯字符串（自动归一化为 `[ContentPart::Text]`）与 `ContentPart[]`（`text` / `file` / `image` / `custom`）。
- **核心实体**：
  - `Session`：`id`, `title`, `titleSource`, `origin`（`user|fork|subagent`）, `cwd`, `workspace`（`projectId`, `repoRoot`, `gitBranch`）, `loaded`, `storage`（`memory|draft|persisted`）, `status`（`idle|busy|requires_action|cancelling|faulted|closed`）, `model`, `activeRunId`, `recordSeq`, `eventSeq`, `runCount`, `itemCount`, `activeSubscribers`, `usage`, `lastMessagePreview`, `metadata`, `lastError`, `createdAt`, `updatedAt`, `archivedAt`。
  - `Run`：`id`, `sessionId`, `status`（`queued|in_progress|requires_action|cancelling|completed|cancelled|failed|incomplete`）, `maxSteps`, `stepCount`, `currentStepIndex`, `requiredAction`, `outputText`, `incompleteDetails`（`max_steps|max_tokens|interrupted`）, `error`, `usage`, `createdAt`, `startedAt`, `completedAt`。
  - `StepSummary`：`stepIndex`, `runId`, `sessionId`, `status`, `modelId`, `usage`, `finishReason`（`tool_calls|stop|max_tokens|cancelled|error`）, `itemIds`, `retryCount`, `startedAt`, `completedAt`, `modelDurationMs?`, `toolDurationMs?`, `context?`（`StepContextSummary`）。
  - `Item`（6 变体判别联合，tag `type`）：`user_message` / `assistant_message`（`phase: commentary|final`）/ `reasoning` / `tool_call` / `compaction` / `custom`。
  - `ItemDelta`（4 变体，tag `type`）：`text_delta` / `reasoning_delta` / `tool_arguments_delta` / `tool_output_delta`。
  - `ApprovalRequest`：`id`, `sessionId`, `runId`, `stepIndex`, `itemId`, `callId`, `kind`（`command_execution|file_change|file_read|mcp_tool|tool_execution`）, `toolName`, `origin`, `arguments`, `cwd`, `targetPath`, `reason`, `ruleId`, `sessionScope`, `allowedDecisions`, `status`, `createdAt`, `expiresAt`。
  - `SessionResources`：`instructions`（`AGENTS.md`）、`skills`（`SKILL.md`）与 `tools`（内置 / 扩展 / MCP 工具声明）。
  - `SessionContextView`：与实际送模请求同源的上下文可观测快照，包含 `environmentSource`（`live|frozen_snapshot|unavailable`）、`prefixHash`、窗口容量与治理水位 `budget`（`BudgetSource` + `lastStepCache` 命中率）、12 项分类 Token 拆解 `breakdown`、分段 `system`（Block 1）、工具分组 `tools`（Block 2）、动态环境与子目录规范 `runtime`（Block 3）及活跃分支各节点处置态 `nodes`（Block 4：`full|truncated|pruned|compacted`）。
- **统一错误信封**：`{ "error": { "type", "code", "message", "param"?, "retryable", "requestId"?, "details"? } }`。

完整 Schema 以 [`crates/rpi-protocol/src/lib.rs`](../crates/rpi-protocol/src/lib.rs) 与 `rpi serve openapi` 导出的 OpenAPI 3.1 规范为准。

## 2. 统一配置与本机工作区状态（`config.toml` + `workspaces.toml`）

`rpi-config` 严格分离**宿主全局配置（`HostConfig`）**、**项目共享配置（`ProjectConfigFile`）**与**本机工作区状态（`WorkspaceStore`）**，所有 TOML 均采用 `snake_case` + `deny_unknown_fields`（`version = 1`）。`ServerHost` 启动 100% 与 `cwd` 无关；每个会话与 `rpi doctor` 共享唯一的 `WorkspaceConfig::resolve` 解析链路，按以下优先级合并（低 → 高）：

1. 用户全局（`UserGlobal`）：`$RPI_HOME/config.toml`（默认 `~/.rpi/config.toml`；宿主唯一配置，含 `[providers]`、`[server]` 与完整 MCP 启动定义）
2. 项目共享（`ProjectShared`）：`<cwd>/.rpi/config.toml`（可选、入 Git；**未信任仓库整份忽略**，类型层禁止 `[server]`、`[providers]` 与 MCP 启动命令，仅允许安全策略与会话级偏好）
3. 本机工作区状态（`WorkspaceLocal`）：`$RPI_HOME/workspaces.toml`（自动维护各目录 Trust 继承与审批弹窗「Always Allow / Deny」落盘规则，永不往用户仓库写文件）
4. 显式覆盖（`RuntimeCli`）：`-c, --config <PATH>` 或环境变量 `RPI_CONFIG`（Overlay 叠加）及 CLI 参数 / API 请求覆盖

```toml
model = "anthropic/claude-sonnet-4-5"
reasoning = "medium"

[providers.anthropic]
api = "anthropic-messages"
base_url = "https://api.anthropic.com"
api_key = "${ANTHROPIC_API_KEY}"
models = ["claude-sonnet-4-5", "claude-opus-4-1"]
max_tokens = 8192

[permissions]
mode = "auto"

[[permissions.rules]]
id = "deny-env"
effect = "deny"
tool = ["file_read", "file_write", "file_edit"]
path_glob = ["**/.env", "**/.env.*"]

[sandbox]
mode = "workspace-write"

[sandbox.workspace_write]
network_access = false
extra_writable_roots = ["/tmp"]
protected_readonly = [".git/hooks", ".git/config", ".git/HEAD", ".rpi"]

[mcp_servers.github]
enabled = true
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
trust = "trusted"
allowed_tools = ["get_*", "list_*"]
denied_tools = ["delete_*"]

[mcp_servers.github.env]
GITHUB_PERSONAL_ACCESS_TOKEN = "${GITHUB_TOKEN}"

[defaults]
max_steps = 32
model_retries = 0
bash_timeout_seconds = 120
builtin_tools = ["read", "edit", "write", "bash", "grep", "find", "ls"]
skill_directories = []

[context]
prompt_caching = true
provider_context_editing = false
tool_output_max_bytes = 32768
tool_output_max_lines = 400
step_tool_output_max_bytes = 98304
auto_prune = true
prune_trigger_ratio = 0.65
cache_ttl_seconds = 300
auto_compact = true
compact_trigger_ratio = 0.85

# [仅宿主允许] `[providers]`、`[server]`、`[sessions]` 与 `[mcp_servers]` 启动命令仅可在 `$RPI_HOME/config.toml` 或 `--config` 中声明；
# 出现在项目 `<cwd>/.rpi/config.toml` 中时在反序列化阶段即拒绝加载。
[sessions]
lazy_materialize = true
auto_title = true
max_loaded_sessions = 32
draft_ttl_seconds = 60
retention_days = 90
max_disk_mb = 2048

[server]
listen = "127.0.0.1:4096"
token = "${RPI_SERVER_TOKEN}"
allowed_roots = []
allowed_origins = []
allow_full_access = false
idle_unload_seconds = 3600
# session_dir = "~/.rpi/sessions"   # 可选；默认 $RPI_HOME/sessions，相对路径相对 $RPI_HOME
```

- `providers.<name>.api` 支持 `openai-chat` 与 `anthropic-messages`；无需认证时省略 `api_key`；所有模型统一以 `<provider>/<model>` 注册。
- `providers.*.api_key`、`providers.*.headers.*`、`mcp_servers.*.env.*` 与 `server.token` 均支持 `${ENV_VAR}` 占位符展开（未设置或为空时启动阶段报错），并在所有 API、`Debug` 与日志中严格脱敏。
- 会话持久化目录默认位于 `$RPI_HOME/sessions/<SessionId>/`（默认 `~/.rpi/sessions/`，目录 `0o700`、文件 `0o600`，Schema v4，包含 `events.jsonl`、`meta.json`、`artifacts/` 与 `backups/`），优先级为 `--session-dir` > `[server].session_dir` > `$RPI_HOME/sessions`（缺失时 Fail-Closed，不再写入工作区 `.rpi/sessions`）。默认开启 `lazy_materialize = true`（新建会话先处 `draft` 态，首次提交 Run 时原子落盘）。
- 首次提交用户输入时若会话尚无 `title`，将确定性截取首条用户文本（单行 ≤60 字符）作为默认标题，用户手动设置或重命名后永不覆盖。

## 3. 监听、鉴权与安全边界

- **监听地址**：`--listen 127.0.0.1:4096`（默认）、`--listen unix:///tmp/rpi.sock`（检测活跃监听避免误删，清理失效残余文件，绑定后立即 `chmod 0600`，退出时删除）、`--listen 0.0.0.0:4096`；可配合 `--pid-file <PATH>` 写入 PID/版本元数据并在优雅退出时自动清理（本机共享 Daemon 默认监听 `unix://$RPI_HOME/run/rpi.sock`，通过 `rpi daemon {status|start|stop|restart|logs}` 管理）。
- **认证**：配置 `--token`（或 `RPI_SERVER_TOKEN` / `config.toml` `server.token`）时，`/v1/*` 与 `/openapi.json` 要求 `Authorization: Bearer <token>`（常量时间比对），`/healthz` 与 `/readyz` 保持开放供探针检查。**非 loopback TCP 监听强制要求有效 Token**，缺失时拒绝启动。
- **浏览器 Origin 校验**：存在 `Origin` 请求头时严格校验同源或 `--allowed-origins` 白名单，非法来源返回 `403 forbidden`。
- **目录与策略上限**：
  - `--allowed-roots` 对 `cwd` 做 `canonicalize` 白名单 containment 校验，越界返回 `403 workspace_not_allowed`。
  - 服务端 `PolicyCeiling` 与客户端 `permissions` 合并求交：服务端未启用 `allow_full_access` 时客户端请求 `full_access` 返回 `403 policy_ceiling_exceeded`；服务端 `deny` 与强制 `ask` 规则永不可被客户端放宽。
- **追踪与幂等**：所有响应返回 `X-Request-Id`（并写入错误体 `error.requestId`）；`POST /v1/sessions/{id}/runs` 支持 `Idempotency-Key`（同 key 同体返回原 `Run`，同 key 异体返回 `409 idempotency_conflict`）。

## 4. HTTP REST 端点总表

### 系统、配置与模型发现
| 方法与路径 | 说明 | 返回 |
| --- | --- | --- |
| `GET /healthz` | 存活探针 | `200`: `HealthResponse` |
| `GET /readyz` | 就绪探针（关闭中返回 `503`） | `200` / `503`: `ReadyResponse` |
| `GET /openapi.json` | 实时 OpenAPI 3.1 规范 | `200` |
| `GET /v1/info` | 服务版本、协议版本、特性、已加载会话数 | `200`: `ServerInfo` |
| `GET /v1/config` | 脱敏默认配置与策略上限 | `200`: `PublicConfig` |
| `GET /v1/models` | 可用模型 Profile 列表（无密钥） | `200`: `ListPage<ModelInfo>` |

### 会话、资源、历史、压缩与对话树
| 方法与路径 | 说明 | 关键参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/sessions` | 分页列出会话（未加载走 `meta.json` 加速只读 `SessionStore`） | `scope=all\|loaded\|persisted`, `projectId?`, `projectCwd?`, `cwd?`, `kind=primary\|subagent`, `parentSessionId?`, `q?`, `archived=false\|true\|all`, `includeEmpty=false\|true`, `cursor?`, `limit?` | `200`: `ListPage<Session>` |
| `GET /v1/sessions/resolve` | 解析完整 `ses_*` ID 或唯一短前缀（歧义返回 `409 ambiguous_prefix`） | `prefix=<string>` | `200`: `ResolveSessionPrefixResponse` |
| `POST /v1/sessions` | 创建并加载新会话（默认 `draft` 延迟物化） | `title?`, `cwd?`, `modelId?`, `persistence?`（`memory\|draft\|persisted`）, `origin?`, `options?`, `permissions?`, `approvalTimeoutMs?`, `builtinTools?`, `maxSteps?`, `metadata?` | `201`: `Session` |
| `GET /v1/sessions/{sessionId}` | 只读获取会话详情（不强制加载） | — | `200`: `Session` |
| `PATCH /v1/sessions/{sessionId}` | 更新 `title` / `metadata` / `archived`（支持未加载会话离线更新），或空闲时原子切换 `modelId` / `options` | `{ title?, metadata?, archived?, modelId?, options? }` | `200`: `Session` |
| `DELETE /v1/sessions/{sessionId}` | 永久删除会话目录及其持久化数据（校验文件锁防跨进程误删） | `force=false\|true` | `200`: `DeleteSessionResponse` |
| `POST /v1/sessions/{sessionId}/open` | 加载/恢复已有会话（已加载空闲时可重入覆盖 `modelId`/`options`/`permissions`/`maxSteps`，忙时带覆盖返回 `409 session_busy`） | `{ modelId?, options?, permissions?, maxSteps?, approvalTimeoutMs? }` | `200`: `OpenSessionResponse` |
| `POST /v1/sessions/{sessionId}/close` | 关闭并卸载会话，释放文件写锁 | `{ force?: boolean }`（默认 `false`） | `200`: `CloseSessionResponse` |
| `POST /v1/sessions/{sessionId}/fork` | 从指定 `fromItemId`（默认末尾）分叉新会话 | `{ fromItemId?, title?, metadata? }` | `201`: `Session` |
| `GET /v1/sessions/{sessionId}/export` | 导出持久化会话为 Markdown 或 JSON（默认脱敏密钥） | `format=markdown\|json`, `redact=true\|false` | `200`: `ExportedSession` |
| `GET /v1/sessions/{sessionId}/artifacts/{artifactId}` | 下载会话外置 Artifact 原始字节与 `Content-Type` | — | `200`: raw bytes |
| `GET /v1/sessions/{sessionId}/artifacts/{artifactId}/lines` | 分页按行读取文本 Artifact（非文本返回 `422 non_text_artifact`） | `offset?`（1-based）, `limit?` | `200`: `ArtifactLinesPage` |
| `POST /v1/sessions/gc` | 清理过期归档会话、孤立临时文件与旧尾行备份（自动跳过持锁会话） | `{ dryRun?, olderThanDays?, cleanOrphanTmp?, cleanBackupsOlderThanDays? }` | `200`: `GcReport` |
| `POST /v1/sessions/repair` | 扫描并修复损坏 JSONL 尾行与重建 `meta.json` 索引 | `{ scope: "one", sessionId }` 或 `{ scope: "all" }` | `200`: `RepairReport` |
| `GET /v1/sessions/{sessionId}/resources` | 查询会话可见的 `AGENTS.md`、Skills 与 Tools | — | `200`: `SessionResources` |
| `POST /v1/sessions/{sessionId}/skills/{name}/expand` | 按名称权威展开工作区 Skill（未加载可只读发现） | `{ arguments?: string }`（请求体可省略） | `200`: `ExpandSkillResponse` |
| `GET /v1/sessions/{sessionId}/items` | 分页读取当前活动路径 `Item`（未加载可只读） | `runId?`, `stepIndex?`, `order=asc\|desc`, `cursor?`, `limit?` | `200`: `ListPage<Item>` |
| `GET /v1/sessions/{sessionId}/context` | 查询与送模请求同源的上下文预算、缓存命中率、12 项分类拆解与节点状态（在线活体与未加载离线会话均无锁可用） | — | `200`: `SessionContextView` |
| `POST /v1/sessions/{sessionId}/prune` | 空闲时批量折叠保护窗口外的历史工具输出 | `{ protectRecentTokens?: number }` | `200`: `PruneSessionResponse` |
| `POST /v1/sessions/{sessionId}/compact` | 空闲时生成或写入锚定摘要节点以压缩上下文（省略 `summary` 时由服务端自动生成 5 节结构化摘要）并保留原始日志 | `{ summary?, retainedFromItemId?, instructions? }` | `200`: `CompactSessionResponse` |
| `GET /v1/sessions/{sessionId}/tree` | 读取轻量不可变对话树骨架与当前指针（含 `id`/`parentId`/`kind`/`onActivePath`/`checkoutable`/`preview`，离线无锁） | — | `200`: `SessionTreeView` |
| `GET /v1/sessions/{sessionId}/nodes/{nodeId}` | 按需读取单个原始不可变 `HistoryNode`（4 变体：`user\|assistant\|tool_result\|compaction`，离线无锁） | — | `200`: `HistoryNode` |
| `POST /v1/sessions/{sessionId}/checkout` | 空闲时原地切换分支指针（`null` 为空上下文） | `{ itemId: ItemId \| null }` | `200`: `CheckoutResponse` |

- **`PATCH /v1/sessions/{sessionId}` 空闲切模型**：当 `modelId` 或 `options` 非空且会话非 `idle` 时返回 `409 session_busy`；`modelId` 不存在返回 `404 model_not_found`。切换时以目标 Profile 默认 `RequestOptions` 为基底叠加 `options` patch，原子落盘并广播 `session.updated`。
- **`POST /v1/sessions/{sessionId}/skills/{name}/expand`**：返回 `{ name, path, expandedText }`；会话不存在返回 `404 session_not_found`，技能不存在返回 `404 skill_not_found`。

### 任务与多步控制
| 方法与路径 | 说明 | 请求头 / 参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/sessions/{sessionId}/runs` | 分页列出历史与当前 `Run` | `order=desc\|asc`, `cursor?`, `limit?` | `200`: `ListPage<Run>` |
| `POST /v1/sessions/{sessionId}/runs` | 空闲时启动新 `Run`（忙时严格 `409 session_busy`） | Header `Idempotency-Key?`; Body `{ input, maxSteps?, options? }` | `201`: `Run` |
| `GET /v1/sessions/{sessionId}/runs/{runId}` | 查询 `Run` 状态、用量与 `requiredAction` | — | `200`: `Run` |
| `GET /v1/sessions/{sessionId}/runs/{runId}/wait` | 等待至终态（超时不取消） | `timeoutMs?`（默认 `30000`） | `200`: `Run` / `408` |
| `GET /v1/sessions/{sessionId}/steps` | 分页查看会话级（或按 `runId` 过滤的）每步 `StepSummary`、双段耗时与步前上下文摘要（离线无锁） | `runId?`, `order=asc\|desc`, `cursor?`, `limit?` | `200`: `ListPage<StepSummary>` |
| `POST /v1/sessions/{sessionId}/runs/{runId}/inputs` | 在安全步边界向活跃 `Run` 注入输入 | `{ delivery: "steer" \| "follow_up", input }` | `202`: `EnqueueInputResponse` |
| `DELETE /v1/sessions/{sessionId}/runs/{runId}/inputs` | 清空尚未消费的队列输入 | — | `200`: `ClearInputsResponse` |
| `POST /v1/sessions/{sessionId}/runs/{runId}/cancel` | 请求协作取消（终态经 SSE 或 `/wait` 确认） | — | `202`: `Run` |

### 权限审批
| 方法与路径 | 说明 | 参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/approvals` | 分页列出审批单 | `sessionId?`, `status=pending\|all`, `cursor?`, `limit?` | `200`: `ListPage<ApprovalRequest>` |
| `GET /v1/approvals/{approvalId}` | 查询单条审批详情 | — | `200`: `ApprovalRequest` |
| `POST /v1/approvals/{approvalId}/reply` | 提交决策（同决策幂等 `200`，冲突 `409`，禁用决策 `422`） | `{ decision, reason? }` | `200`: `ApprovalRequest` |

### HTTP 状态码与错误码映射
| HTTP | `error.type` | 常见 `error.code` | `retryable` |
| --- | --- | --- | --- |
| `400` | `invalid_request_error` | `malformed_json`, `invalid_parameter`, `blank_input` | `false` |
| `401` | `authentication_error` | `unauthenticated`, `invalid_token` | `false` |
| `403` | `permission_error` | `forbidden`, `workspace_not_allowed`, `policy_ceiling_exceeded` | `false` |
| `404` | `not_found_error` | `session_not_found`, `run_not_found`, `item_not_found`, `approval_not_found`, `artifact_not_found`, `model_not_found`, `skill_not_found` | `false` |
| `408` | `timeout_error` | `wait_timeout` | `true` |
| `409` | `conflict_error` | `session_busy`, `session_already_exists`, `ambiguous_prefix`, `stale_run`, `approval_conflict`, `idempotency_conflict` | `false` |
| `415` | `invalid_request_error` | `unsupported_media_type` | `false` |
| `422` | `invalid_request_error` | `invalid_approval_decision`, `invalid_cursor`, `invalid_compaction_boundary`, `non_text_artifact`, `context_overflow` | `false` |
| `423` | `conflict_error` | `session_locked` | `false` |
| `429` | `rate_limit_error` | `server_overloaded`（附 `Retry-After`） | `true` |
| `500` | `server_error` | `session_faulted`, `session_corrupt`, `internal_error` | `false` |
| `503` | `server_error` | `server_shutting_down` | `true` |

## 5. 实时事件流（SSE）

- **端点**：单会话 `GET /v1/sessions/{sessionId}/events`；全局多会话 `GET /v1/events`（支持重复 `?sessionId=ses_1&sessionId=ses_2` 过滤）。每 15 秒发送 `: keepalive`。
- **零竞态建连与重连**：先订阅广播通道，再读取权威 `Session` 与 `pendingApprovals` 快照并发送首帧 `stream.connected`，过滤 `eventSeq <= anchorEventSeq` 的重复帧；携带 `Last-Event-ID` 命中缓冲时自动补发，越界或消费滞后发送 `stream.resync_required`。单条 SSE 断连不取消 Run、不撤销待决审批。
- **17 种事件（`ServerEvent`）**：每帧 `event:` 与 `data.type` 同名，顶层平铺 `type`, `eventId`, `timestamp`, `sessionId`, `eventSeq`, `recordSeq`：

| 层级 | `type` | 关键载荷 |
| --- | --- | --- |
| **Stream** | `stream.connected` / `stream.resync_required` | 首帧锚点（`session`, `pendingApprovals`）/ 重同步原因（`lagged\|cursor_expired`, 当前双游标） |
| **Session** | `session.updated` / `session.closed` | `session` / `reason`（`client_closed\|idle_timeout\|evicted\|server_shutdown\|faulted`） |
| **Run** | `run.created` / `run.started` / `run.requires_action` / `run.completed` | `run`（`requires_action` 含 `requiredAction.approvals`） |
| **Step** | `step.started` / `step.retrying` / `step.completed` | `runId`, `stepIndex`, `modelId` / `attempt`, `error` / `step: StepSummary` |
| **Item** | `item.started` / `item.delta` / `item.completed` | `runId`, `stepIndex`, `item`（或 `itemId` + `delta: ItemDelta`） |
| **Approval** | `approval.requested` / `approval.resolved` | `approval: ApprovalRequest` |
| **Context** | `context.pruned` | `anchorItemId`, `trigger`（`auto\|manual\|overflow_recovery`）, `prunedCount`, `savedTokens` |

## 6. SDK 接入与 OpenAPI 导出

- **官方 Rust SDK**：使用 [`rpi-client`](../crates/rpi-client/README.md)（支持远程 `HttpClient` 与嵌入式 `LocalClient`），可运行离线示例见 [`crates/rpi-server/examples/sdk_client.rs`](../crates/rpi-server/examples/sdk_client.rs)。
- **OpenAPI 3.1 规范**：运行时访问 `GET /openapi.json`，或离线执行 `rpi serve openapi --out openapi.json` 导出。
