# rpi-protocol

全仓共享的传输无关领域模型与线协议契约，服务于 `rpi-session`、`rpi-harness`、`rpi-server`、`rpi-client`、`rpi-cli`、OpenAPI 3.1 与多语言 SDK。

## 设计约束

- **零运行时与 HTTP 依赖**：默认仅依赖 `serde`、`serde_json`、`thiserror`；可选 `openapi` feature 条件派生 `utoipa::ToSchema`。
- **统一线格式**：
  - 所有结构体字段统一 `camelCase`，枚举标签与变体统一 `snake_case`（`SandboxMode` 使用 `kebab-case` 对齐 OS 沙箱取值）；
  - 实体标识采用强制前缀字符串（`ses_*` / `run_*` / `itm_*` / `apr_*` / `art_*`），在构造与反序列化阶段自动校验前缀与 `[A-Za-z0-9_-]` 字符集；
  - 64 位序号（`Sequence`：`recordSeq` / `eventSeq`）严格按十进制字符串编解码，防止 JS/JSON 精度丢失；
  - 时间戳（`Timestamp`）统一为以 `Z` 结尾的 ISO-8601 UTC 字符串。
- **三层导出边界**：
  - **基础原语**（`id`、`error`、`page`、`content`、`tool`、`usage`）与 **控制面主契约**（`system`、`permission`、`session`、`run`、`step`、`item`、`approval`、`context`、`event`）同时通过各自 `pub mod` 与 crate root 导出；
  - **持久化树真相源**（`node`）仅通过 `rpi_protocol::node::*` 访问，避免底层存储树类型污染前端控制面命名空间。
- **零凭证泄露**：契约类型不包含任何模型 API Key、运行时内部状态或传输框架类型。

## 模块总览

| 分层 | 模块 | 核心类型 |
| --- | --- | --- |
| 原语 | `id` | `SessionId`、`RunId`、`ItemId`、`ApprovalId`、`ArtifactId`、`Sequence`、`Timestamp` |
| 原语 | `error` | `ParseIdError`、`ParseSequenceError`、`ParseTimestampError`、`ErrorType`、`ErrorCode`、`ApiErrorBody`、`ApiErrorEnvelope` |
| 原语 | `page` | `ListPage<T>`、`ListMeta`、`SortOrder` |
| 原语 | `content` | `ContentPart`（`text`/`file`/`image`/`custom`）、`Input`（`string \| ContentPart[]`）、`InputDelivery` |
| 原语 | `tool` | `ToolOrigin`、`ToolDeclaration` |
| 原语 | `usage` | `Usage`（按 `Step` → `Run` → `Session` 逐级累加） |
| 控制面 | `system` | `HealthResponse`、`ReadyResponse`、`ServerInfo`、`PublicConfig`、`ModelRef`、`ModelInfo`、`ModelCapabilities`、`ReasoningEffort`、`ModelOptionsPatch` |
| 控制面 | `permission` | `PermissionMode`、`PermissionEffect`、`SandboxMode`、`WorkspaceTrust`、`PolicyTier`、`PolicyRule`、`PermissionsConfig`、`EffectiveRule`、`SessionGrant`、`RepoPolicySummary`、`SessionPermissionsView`、`WorkspaceTrustAction`、`UpdateSessionPermissionsRequest`、`RevokeGrantResponse` |
| 控制面 | `session` | `Session`、`SessionStatus`、`SessionStorage`、`SessionOrigin`、`SessionKind`、`WorkspaceIdentity`、`TitleSource`、`SessionTreeNode`、`SessionTreeView`、`SkillRef`、`SessionResources` 以及全套会话生命周期/分支/技能/导出/GC/修复 DTO（`RepairReport` 含 `TruncatedTailRecord` / `CorruptSessionRecord`） |
| 控制面 | `run` | `Run`、`RunStatus`、`IncompleteReason`、`RequiredAction`、`StartRunRequest`、`EnqueueInputRequest`、`EnqueueInputResponse`、`ClearInputsResponse` |
| 控制面 | `step` | `StepSummary`、`StepStatus`、`StepFinishReason`、`StepContextSummary` |
| 控制面 | `item` | `Item`（6 标准变体）、`ItemStatus`、`MessagePhase`、`ItemDelta`（4 增量变体） |
| 控制面 | `approval` | `ApprovalKind`、`ApprovalDecision`、`ApprovalStatus`、`ApprovalStatusFilter`、`ApprovalScope`、`RiskLevel`、`ApprovalRequest`、`ApprovalReply` |
| 控制面 | `context` | `ContextTrigger`、`BudgetSource`、`PruneReason`、`EnvironmentSource`、`SessionContextView`、`ContextBudgetView`、`StepCacheStatsView`、`ContextBreakdown`、`ContextBreakdownSummary`、`SystemBlockView`、`RuntimeBlockView`、`ToolGroupKey`、`ContextToolsView`、`ContextToolGroupView`、`ContextNodeView`、`PruneSession*`、`CompactSession*` |
| 控制面 | `event` | `ServerEvent`、`ServerEventPayload`（全量 17 种 SSE 事件）、`ResyncReason`、`SessionCloseReason` |
| 存储树 | `node` | `NodeKind`、`HistoryNode`、`NodePayload`、`UserNode`、`StoredPart`、`AssistantNode`、`ModelOrigin`、`AssistantBlock`、`ToolResultNode`、`DiscoveredInstruction`、`CompactionNode`、`WorkingSet`、`EnvDelta`、`single_line_preview` |

完整线协议与端点规范见 [控制面 API 与线协议规范](../../docs/api.md)，整体领域模型见 [整体架构](../../docs/architecture.md)。
