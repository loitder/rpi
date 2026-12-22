# rpi-protocol

全仓共享的传输无关领域模型与线协议契约，服务于 `rpi-harness`、`rpi-server`、`rpi-client`、`rpi-cli`、OpenAPI 3.1 与多语言 SDK。

## 设计约束

- **零运行时与 HTTP 依赖**：默认仅依赖 `serde`、`serde_json`、`thiserror`；可选 `openapi` feature 条件派生 `utoipa::ToSchema`。
- **统一线格式**：
  - 所有结构体字段统一 `camelCase`，枚举标签与变体统一 `snake_case`；
  - 实体标识采用强制前缀字符串（`ses_*` / `run_*` / `itm_*` / `apr_*` / `art_*`），在构造与反序列化阶段自动校验前缀与 `[A-Za-z0-9_-]` 字符集；
  - 64 位序号（`Sequence`：`recordSeq` / `eventSeq`）严格按十进制字符串编解码，防止 JS/JSON 精度丢失；
  - 时间戳（`Timestamp`）统一为以 `Z` 结尾的 ISO-8601 UTC 字符串。
- **零凭证泄露**：契约类型不包含任何模型 API Key、运行时内部状态或传输框架类型。

## 模块总览

| 模块 | 核心类型 |
| --- | --- |
| `id` | `SessionId`、`RunId`、`ItemId`、`ApprovalId`、`ArtifactId`、`Sequence`、`Timestamp` |
| `error` | `ParseIdError`、`ParseSequenceError`、`ParseTimestampError`、`ErrorType`、`ErrorCode`（含 `ContextOverflow`、`SkillNotFound` 等）、`ApiErrorBody`、`ApiErrorEnvelope` |
| `content` | `ContentPart`（`text`/`file`/`image`/`custom`）、`Input`（`string \| ContentPart[]`）、`InputDelivery` |
| `usage` | `Usage`（按 `Step` → `Run` → `Session` 逐级累加） |
| `page` | `ListPage<T>`、`ListMeta`、`SortOrder` |
| `session` | `Session`、`SessionStatus`、`SessionModelRef`、`SessionTreeNode`、`SessionTreeView`、`SessionResources`（`instructions`、`skills`、`tools`）、`ResourceEntry`、`ToolDeclaration` |
| `context` | `BudgetSource`、`PruneReason`、`ToolOriginKind`、`SessionContextView`、`ContextBudgetView`、`LastStepCacheView`、`ContextBreakdownView`、`SystemBlockView`、`ContextToolsView`、`ContextNodeView`、`PruneSessionRequest`、`PruneSessionResponse` |
| `run` | `Run`、`RunStatus`、`IncompleteReason`、`IncompleteDetails`、`RequiredAction` |
| `step` | `StepSummary`、`StepStatus`、`StepFinishReason` |
| `item` | `Item`（6 标准变体）、`ItemStatus`、`MessagePhase`、`ItemDelta`（4 增量变体） |
| `approval` | `ToolOrigin`、`ApprovalKind`、`ApprovalDecision`、`ApprovalOutcome`、`ApprovalStatus`、`ApprovalScope`、`ApprovalRequest`、`ApprovalReply` |
| `event` | `ServerEvent`（`EventEnvelope`）、`ServerEventPayload`（全量 17 种 SSE 事件，含 `context.pruned`）、`ContextTrigger`、`ResyncReason`、`SessionCloseReason` |
| `api` | `HealthResponse`、`ReadyResponse`、`ServerInfo`、`PublicConfig`、`ModelInfo`、`CreateSessionRequest`、`UpdateSessionRequest`（含空闲切模型 `modelId`）、`ExpandSkillRequest`、`ExpandSkillResponse`、`StartRunRequest`、`EnqueueInputRequest` 等控制面 DTO |

完整线协议与端点规范见 [控制面 API 与线协议规范](../../docs/api.md)，整体领域模型见 [整体架构](../../docs/architecture.md)。
