# rpi-server 设计与 API 规范

本文定义 `rpi-server` 的线协议格式、HTTP REST 控制面、SSE 实时事件流、统一配置加载（`rpi.json` / `ServerHost`）、安全边界以及官方 `rpi-client` SDK 接入方式。整体分层与四层核心概念（`Session → Run → Step → Item`）见 [整体架构](architecture.md)。

## 1. 架构、宿主封装与客户端解耦

- **传输无关核心（`rpi_server::core::ServerCore`）**：严禁引入任何 `axum` / `http` / `hyper` / `tower` 依赖，以 Rust `async fn` 暴露全部业务用例，返回 `rpi-protocol` 类型与 `ServerError`。
  - `ModelRegistry`：托管多 Provider / 多 Model Profile 与凭证，任何查询接口绝不暴露 API Key。
  - `EventHub`：桥接已加载 Session 的广播流，维护每会话有界环形回放缓冲、零竞态建连锚点与活跃订阅者计数。
  - `ApprovalIndex`：维护全局 `ApprovalId → SessionId` 索引，支撑扁平路由 `/v1/approvals/{approvalId}/reply`。
  - `IdempotencyStore`：基于 `(sessionId, Idempotency-Key)` + SHA-256 请求指纹去重与冲突检测。
  - `lifecycle`：后台空闲卸载（`idle` 且 0 活跃 SSE 订阅超时后以 `idle_timeout` 关闭并释放写锁）与优雅关闭编排。
- **统一配置与宿主生命周期（`rpi_server::bootstrap`）**：
  - `ConfigFile` 是全仓唯一配置文件解析器，严格解析 `camelCase` 格式的 `rpi.json`（`#[serde(deny_unknown_fields)]`），按 `--config` → `RPI_CONFIG` → `<cwd>/rpi.json` → `$XDG_CONFIG_HOME/rpi/config.json`（回退 `$HOME/.config/rpi/config.json`）顺序发现配置。
  - `models[].apiKey` 与 `server.token` 支持 `${ENV_VAR}` 占位符展开（未设置或为空时启动阶段即报错），所有 API、`Debug` 与日志严格脱敏。
  - `ServerHost` 集中持有 `Arc<ServerCore>`、已连接的 stdio `McpConnection` 列表与后台空闲卸载任务，提供 `ServerHost::from_config_file` 与 `ServerHost::shutdown`，由本地嵌入式 `rpi` 与常驻 `rpi serve` 共用。
- **路线 1（已落地，`rpi_server::http`）**：`axum` HTTP REST + SSE + OpenAPI 3.1（`utoipa`），支持本地 TCP、强制鉴权的非 loopback TCP 以及 `0600` 权限的 Unix Domain Socket。
- **路线 2（扩展预留）**：未来新增 JSON-RPC 2.0 / ACP（`stdio://` / `ws://`）时，仅需在 `crates/rpi-server/src/` 下新增传输适配模块，直接调用同一 `Arc<ServerCore>` 与 `rpi-protocol`。
- **官方客户端 SDK（`rpi-client`）**：提供统一的 `RpiClient` trait 与 `Client` 句柄，支持 `LocalClient`（`embedded` feature，零网络直调 `Arc<ServerCore>`）与 `HttpClient`（TCP / Unix Socket / Bearer / `Idempotency-Key` / SSE `Last-Event-ID` 自动重连），保证双传输语义完全等价。详见 [`crates/rpi-client/README.md`](../crates/rpi-client/README.md)。

## 2. 线格式契约（`rpi-protocol`）

所有 JSON 结构体字段统一 `camelCase`，枚举变体统一 `snake_case`（SSE 事件 `type` 为点分小写如 `step.started`），时间戳为 ISO-8601 UTC 字符串（以 `Z` 结尾），所有实体 ID 与 64 位序号一律序列化为字符串：

- **带前缀强校验 ID**：`SessionId`（`ses_*`）、`RunId`（`run_*`）、`ItemId`（`itm_*`）、`ApprovalId`（`apr_*`），后缀非空且仅含 `[A-Za-z0-9_-]`，构造与反序列化即校验。
- **双游标序号**：`Sequence(u64)` 严格按十进制字符串编解码（如 `"0"`、`"42"`），避免 JS/JSON 精度丢失。
- **统一分页信封**：`ListPage<T> { data, hasMore, nextCursor?, meta?: { recordSeq? } }`。
- **多模态输入**：`Input` 反序列化同时接受纯字符串（自动归一化为 `[ContentPart::Text]`）与 `ContentPart[]`（`text` / `file` / `image` / `custom`）。
- **核心实体**：
  - `Session`：`id`, `title`, `cwd`, `loaded`, `status`（`idle|busy|requires_action|cancelling|faulted|closed`）, `model`, `parentSessionId`, `activeRunId`, `recordSeq`, `eventSeq`, `usage`, `metadata`, `lastError`, `createdAt`, `updatedAt`, `archivedAt`。
  - `Run`：`id`, `sessionId`, `status`（`queued|in_progress|requires_action|cancelling|completed|cancelled|failed|incomplete`）, `maxSteps`, `stepCount`, `currentStepIndex`, `requiredAction`, `outputText`, `incompleteDetails`（`max_steps|max_tokens|interrupted`）, `error`, `usage`, `createdAt`, `startedAt`, `completedAt`。
  - `StepSummary`：`stepIndex`, `runId`, `sessionId`, `status`, `modelId`, `usage`, `finishReason`（`tool_calls|stop|max_tokens|cancelled|error`）, `itemIds`, `retryCount`, `startedAt`, `completedAt`。
  - `Item`（6 变体判别联合，tag `type`）：`user_message` / `assistant_message`（`phase: commentary|final`）/ `reasoning` / `tool_call` / `compaction` / `custom`。
  - `ItemDelta`（4 变体，tag `type`）：`text_delta` / `reasoning_delta` / `tool_arguments_delta` / `tool_output_delta`。
  - `ApprovalRequest`：`id`, `sessionId`, `runId`, `stepIndex`, `itemId`, `callId`, `kind`（`command_execution|file_change|file_read|mcp_tool|tool_execution`）, `toolName`, `origin`, `arguments`, `cwd`, `targetPath`, `reason`, `ruleId`, `sessionScope`, `allowedDecisions`, `status`, `createdAt`, `expiresAt`。
  - `SessionResources`：`instructions`（`AGENTS.md`）、`skills`（`SKILL.md`）与 `tools`（内置 / 扩展 / MCP 工具声明）。
- **统一错误信封**：`{ "error": { "type", "code", "message", "param"?, "retryable", "requestId"?, "details"? } }`。

完整字段定义以 [`crates/rpi-protocol/src/`](../crates/rpi-protocol/src/lib.rs) 与 `rpi serve openapi` 导出的 OpenAPI 3.1 Schema 为准。

## 3. 监听、鉴权与安全边界

- **监听地址**：`--listen 127.0.0.1:4096`（默认）、`--listen unix:///tmp/rpi.sock`（检测活跃监听避免误删，清理失效残余文件，绑定后立即 `chmod 0600`，退出时删除）、`--listen 0.0.0.0:4096`。
- **认证**：配置 `--token`（或 `RPI_SERVER_TOKEN` / `rpi.json` `server.token`）时，`/v1/*` 与 `/openapi.json` 要求 `Authorization: Bearer <token>`（常量时间比对），`/healthz` 与 `/readyz` 保持开放供探针检查。**非 loopback TCP 监听强制要求有效 Token**，缺失时拒绝启动。
- **浏览器 Origin 校验**：存在 `Origin` 请求头时严格校验同源或 `--allowed-origins` 白名单，非法来源返回 `403 forbidden`。
- **目录与策略上限**：
  - `--allowed-roots` 对 `cwd` 做 `canonicalize` 白名单 containment 校验，越界返回 `403 workspace_not_allowed`。
  - 服务端 `PolicyCeiling` 与客户端 `permissions` 合并求交：服务端禁止 `auto_approve` 时客户端请求返回 `403 policy_ceiling_exceeded`；服务端 `deny` 与强制 `ask` 规则永不可被客户端放宽。
- **追踪与幂等**：所有响应返回 `X-Request-Id`（并写入错误体 `error.requestId`）；`POST /v1/sessions/{id}/runs` 支持 `Idempotency-Key`（同 key 同体返回原 `Run`，同 key 异体返回 `409 idempotency_conflict`）。

## 4. HTTP REST 端点总表

### 系统、配置与模型发现
| 方法与路径 | 说明 | 返回 |
| --- | --- | --- |
| `GET /healthz` | 存活探针 | `200` |
| `GET /readyz` | 就绪探针（关闭中返回 `503`） | `200` / `503` |
| `GET /openapi.json` | 实时 OpenAPI 3.1 规范 | `200` |
| `GET /v1/info` | 服务版本、协议版本、特性、已加载会话数 | `200`: `ServerInfo` |
| `GET /v1/config` | 脱敏默认配置与策略上限 | `200`: `PublicConfig` |
| `GET /v1/models` | 可用模型 Profile 列表（无密钥） | `200`: `ListPage<ModelInfo>` |

### 会话、资源、历史、压缩与对话树
| 方法与路径 | 说明 | 关键参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/sessions` | 分页列出会话（未加载走只读 `SessionStore`） | `scope=all\|loaded\|persisted`, `cwd?`, `archived=false\|true\|all`, `cursor?`, `limit?` | `200`: `ListPage<Session>` |
| `POST /v1/sessions` | 创建并加载新会话 | `title?`, `cwd?`, `modelId?`, `persistence?`, `options?`, `permissions?`, `approvalTimeoutMs?`, `builtinTools?`, `maxSteps?`, `contextBudget?`, `autoCompact?`, `metadata?` | `201`: `Session` |
| `GET /v1/sessions/{sessionId}` | 只读获取会话详情（不强制加载） | — | `200`: `Session` |
| `PATCH /v1/sessions/{sessionId}` | 局部更新 `title`、`metadata`、`archived`，或空闲时原子切换 `modelId` / 更新 `options` | `{ title?, metadata?, archived?, modelId?, options? }` | `200`: `Session` |
| `POST /v1/sessions/{sessionId}/open` | 加载/恢复已有会话（已加载幂等） | `{ options?, approvalTimeoutMs? }` | `200`: `{ session, recovered? }` |
| `POST /v1/sessions/{sessionId}/close` | 关闭并卸载会话，释放文件写锁 | `{ force?: boolean }`（默认 `false`） | `200`: `{ id, closed: true }` |
| `POST /v1/sessions/{sessionId}/fork` | 从指定 `fromItemId`（默认末尾）分叉新会话 | `{ fromItemId?, title?, metadata? }` | `201`: `Session` |
| `GET /v1/sessions/{sessionId}/resources` | 查询会话可见的 `AGENTS.md`、Skills 与 Tools | — | `200`: `SessionResources` |
| `POST /v1/sessions/{sessionId}/skills/{name}/expand` | 按名称权威展开工作区 Skill（已加载用内存目录，未加载只读发现） | `{ arguments?: string }`（请求体可省略） | `200`: `ExpandSkillResponse` |
| `GET /v1/sessions/{sessionId}/items` | 分页读取当前活动路径 `Item`（未加载可只读） | `runId?`, `stepIndex?`, `order=asc\|desc`, `cursor?`, `limit?` | `200`: `ListPage<Item>` |
| `POST /v1/sessions/{sessionId}/compact` | 空闲时压缩上下文并保留原始日志 | `{ summary?, retainedFromItemId? }` | `200`: `{ compactionItem, recordSeq }` |
| `GET /v1/sessions/{sessionId}/tree` | 读取完整不可变对话树与当前指针 | `includeItems=false\|true` | `200`: `SessionTreeView` |
| `POST /v1/sessions/{sessionId}/checkout` | 空闲时原地切换分支指针（`null` 为空上下文） | `{ itemId: ItemId \| null }` | `200`: `{ headItemId, recordSeq }` |

- **`PATCH /v1/sessions/{sessionId}` 空闲切模型语义**：当 `modelId` 或 `options` 非空且会话非 `idle` 时返回 `409 session_busy`；`modelId` 不在 `ModelRegistry` 中时返回 `404 model_not_found`。切换时以目标 Profile 的默认 `RequestOptions` 为基底叠加本次 `options` patch，原子替换会话模型并落盘 `SessionMetadataUpdated`、广播 `session.updated`。
- **`POST /v1/sessions/{sessionId}/skills/{name}/expand` 语义**：返回 `{ name, path, expandedText }`；会话不存在返回 `404 session_not_found`，技能不存在返回 `404 skill_not_found`（`ErrorCode::SkillNotFound`）。

### 任务与多步控制
| 方法与路径 | 说明 | 请求头 / 参数 / 请求体 | 返回 |
| --- | --- | --- | --- |
| `GET /v1/sessions/{sessionId}/runs` | 分页列出历史与当前 `Run` | `order=desc\|asc`, `cursor?`, `limit?` | `200`: `ListPage<Run>` |
| `POST /v1/sessions/{sessionId}/runs` | 空闲时启动新 `Run`（忙时严格 `409 session_busy`） | Header `Idempotency-Key?`; Body `{ input, maxSteps?, options? }` | `201`: `Run` |
| `GET /v1/sessions/{sessionId}/runs/{runId}` | 查询 `Run` 状态、用量与 `requiredAction` | — | `200`: `Run` |
| `GET /v1/sessions/{sessionId}/runs/{runId}/wait` | SDK 快捷等待至终态（超时不取消） | `timeoutMs?`（默认 `30000`） | `200`: `Run` / `408` |
| `GET /v1/sessions/{sessionId}/runs/{runId}/steps` | 分页查看每步 `StepSummary` 与单步 `usage` | `cursor?`, `limit?` | `200`: `ListPage<StepSummary>` |
| `POST /v1/sessions/{sessionId}/runs/{runId}/inputs` | 在安全步边界向活跃 `Run` 注入输入 | `{ delivery: "steer" \| "follow_up", input }` | `202`: `{ accepted: true, recordSeq }` |
| `DELETE /v1/sessions/{sessionId}/runs/{runId}/inputs` | 清空尚未消费的队列输入 | — | `200`: `{ cleared: true }` |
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
| `404` | `not_found_error` | `session_not_found`, `run_not_found`, `item_not_found`, `approval_not_found`, `model_not_found`, `skill_not_found` | `false` |
| `408` | `timeout_error` | `wait_timeout` | `true` |
| `409` | `conflict_error` | `session_busy`, `session_already_exists`, `stale_run`, `approval_conflict`, `idempotency_conflict` | `false` |
| `422` | `invalid_request_error` | `invalid_approval_decision`, `invalid_cursor`, `invalid_compaction_boundary` | `false` |
| `423` | `conflict_error` | `session_locked` | `false` |
| `429` | `rate_limit_error` | `server_overloaded`（附 `Retry-After`） | `true` |
| `500` | `server_error` | `session_faulted`, `session_corrupt`, `internal_error` | `false` |
| `503` | `server_error` | `server_shutting_down` | `true` |

## 5. 实时事件流（SSE）

- **端点**：单会话 `GET /v1/sessions/{sessionId}/events`；全局多会话 `GET /v1/events`（支持重复 `?sessionId=ses_1&sessionId=ses_2` 过滤）。每 15 秒发送 `: keepalive`。
- **零竞态建连与重连**：先订阅广播通道，再读取权威 `Session` 与 `pendingApprovals` 快照并发送首帧 `stream.connected`，过滤 `eventSeq <= anchorEventSeq` 的重复帧；携带 `Last-Event-ID` 命中缓冲时自动补发，越界或消费滞后发送 `stream.resync_required`。单个 SSE 断连不取消 Run、不撤销待决审批。
- **16 种事件（`ServerEvent`）**：每帧 `event:` 与 `data.type` 同名，顶层平铺 `type`, `eventId`, `timestamp`, `sessionId`, `eventSeq`, `recordSeq`：

| 层级 | `type` | 关键载荷 |
| --- | --- | --- |
| **Stream** | `stream.connected` / `stream.resync_required` | 首帧锚点（`session`, `pendingApprovals`）/ 重同步原因（`lagged\|cursor_expired`, 当前双游标） |
| **Session** | `session.updated` / `session.closed` | `session` / `reason`（`client_closed\|idle_timeout\|server_shutdown\|faulted`） |
| **Run** | `run.created` / `run.started` / `run.requires_action` / `run.completed` | `run`（`requires_action` 含 `requiredAction.approvals`） |
| **Step** | `step.started` / `step.retrying` / `step.completed` | `runId`, `stepIndex`, `modelId` / `attempt`, `error` / `step: StepSummary` |
| **Item** | `item.started` / `item.delta` / `item.completed` | `runId`, `stepIndex`, `item`（或 `itemId` + `delta: ItemDelta`） |
| **Approval** | `approval.requested` / `approval.resolved` | `approval: ApprovalRequest` |

**SDK 接入示例**：使用官方 [`rpi-client`](../crates/rpi-client/README.md)（支持 `HttpClient` 与嵌入式 `LocalClient`）即可零样板完成创建会话、幂等启动 Run、消费 SSE 与等待完成；离线可运行示例见 [`sdk_client.rs`](../crates/rpi-server/examples/sdk_client.rs)。
