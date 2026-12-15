# Plan 02（M2）：`rpi-protocol` 行业标准契约重写与 OpenAPI Schema

> **所属总设计**：[`docs/rpi-server-design.md`](../../rpi-server-design.md)  
> **前置条件**：建议在 M1 完成后执行（M2 与 M3 可在同一特性分支连续落地，确保最终全仓绿色）  
> **核心目标**：零历史包袱重写 `crates/rpi-protocol`，使其成为覆盖 `rpi-harness`、`rpi-server`、`rpi-cli`、OpenAPI 3.1 与全部多语言 SDK 的唯一领域与线协议契约。

---

## 1. 范围与设计约束

### 必须遵守的硬约束
1. **零运行时与 HTTP 依赖**：`rpi-protocol` 默认仅依赖 `serde`、`serde_json`、`thiserror`（不引入 `axum`、`tokio`、`rpi-ai`、`rpi-agent`）。
2. **可选 `openapi` feature**：在 `Cargo.toml` 中通过 `openapi = ["dep:utoipa"]` 条件派生 `#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]`。
3. **JSON 线格式硬规范**：
   - 所有结构体字段统一 `#[serde(rename_all = "camelCase")]`；
   - 所有枚举变体统一 `#[serde(rename_all = "snake_case")]`；
   - 所有业务 ID（`ses_*` / `run_*` / `itm_*` / `apr_*`）与 64 位序号（`recordSeq` / `eventSeq`）在 JSON 中**一律序列化为字符串**；
   - 所有时间戳采用 ISO-8601 UTC 字符串类型（如 `Timestamp` newtype 或 `String`，统一校验/格式化约定）。
4. **错误类型集中存放**：严格遵守 `.agents/skills/rpi-rust-style/SKILL.md`，所有协议校验错误与 `ApiError` / `ErrorType` / `ErrorCode` 集中定义在 `crates/rpi-protocol/src/error.rs`。

---

## 2. 模块拆分与类型清单

```text
crates/rpi-protocol/src/
├── lib.rs          // 公共重导出与 crate 文档
├── error.rs        // ParseIdError、ApiErrorEnvelope、ApiErrorBody、ErrorType、ErrorCode
├── id.rs           // SessionId(ses_*), RunId(run_*), ItemId(itm_*), ApprovalId(apr_*), Sequence(u64 <-> string)
├── content.rs      // ContentPart (Text/File/Image/Custom), Input (string | ContentPart[]), InputDelivery
├── usage.rs        // Usage (input/output/cache_read/cache_write/reasoning/total)
├── page.rs         // ListPage<T>, ListMeta, SortOrder (Asc/Desc)
├── session.rs      // Session, SessionStatus, SessionModelRef, SessionTreeNode, SessionTreeView, SessionResources
├── run.rs          // Run, RunStatus, IncompleteReason, IncompleteDetails, RequiredAction
├── step.rs         // StepSummary, StepStatus, StepFinishReason
├── item.rs         // Item (UserMessage/AssistantMessage/Reasoning/ToolCall/Compaction/Custom), ItemStatus, MessagePhase, ItemDelta
├── approval.rs     // ApprovalRequest, ApprovalKind, ApprovalDecision, ApprovalOutcome, ApprovalScope, ApprovalReply, ToolOrigin
├── event.rs        // ServerEvent (Stream/Session/Run/Step/Item/Approval 全量判别联合)
└── api.rs          // 核心请求/响应 DTO（CreateSessionRequest, UpdateSessionRequest, StartRunRequest, EnqueueInputRequest, ForkSessionRequest, CompactSessionRequest, ModelInfo, ServerInfo, PublicConfig 等）
```

---

## 3. 关键契约细节核查

### 3.1 带前缀 ID（`id.rs`）
- 校验规则：
  - `SessionId`：必须以 `ses_` 开头，后缀非空且仅含 `[A-Za-z0-9_-]`；
  - `RunId`：必须以 `run_` 开头，后缀非空且仅含 `[A-Za-z0-9_-]`；
  - `ItemId`：必须以 `itm_` 开头，后缀非空且仅含 `[A-Za-z0-9_-]`；
  - `ApprovalId`：必须以 `apr_` 开头，后缀非空且仅含 `[A-Za-z0-9_-]`。
- 反序列化时自动执行前缀与字符集校验，非法 ID 直接在反序列化层拒绝。
- `Sequence(pub u64)`：用于 `recordSeq` / `eventSeq`，内部保持 `u64` 便于比较运算，JSON 序列化/反序列化统一走十进制字符串（`"0"`, `"42"`）。

### 3.2 多模态输入简写（`content.rs`）
- `Input` 支持 `#[serde(untagged)]` 或自定义反序列化，同时接受：
  - 纯字符串：`"检查项目测试"` → 归一化为 `vec![ContentPart::Text { text: "检查项目测试".into() }]`；
  - 片段数组：`[{"type": "text", "text": "..."}, {"type": "image", ...}]`。
- 提供辅助方法 `Input::is_blank(&self) -> bool` 与 `Input::plain_text(&self) -> String`。

### 3.3 `Item` 与 `ServerEvent` 判别联合（`item.rs` / `event.rs`）
- `Item` 使用 `#[serde(tag = "type", rename_all = "snake_case")]` + `#[non_exhaustive]`，6 个标准变体：
  `UserMessage`、`AssistantMessage`、`Reasoning`、`ToolCall`、`Compaction`、`Custom`。
- `ItemDelta` 使用 `#[serde(tag = "type", rename_all = "snake_case")]`：
  `TextDelta`、`ReasoningDelta`、`ToolArgumentsDelta`、`ToolOutputDelta`。
- `ServerEvent` 使用 `#[serde(tag = "type")]`，`type` 值与 SSE `event:` 名称逐字一致（如 `"stream.connected"`、`"step.started"`、`"item.delta"`、`"approval.requested"`），且公共元信息（`event_id`、`timestamp`、`session_id`、`event_seq`、`record_seq`）可通过统一信封结构 `EventEnvelope` + `#[serde(flatten)]` 组织，避免每个变体重复声明 5 个公共字段。

### 3.4 审批模型（`approval.rs`）
- `ApprovalDecision`：`AllowOnce` / `AllowSession` / `Deny` / `CancelRun`。
- `ApprovalKind`：`CommandExecution` / `FileChange` / `FileRead` / `McpTool` / `ToolExecution`。
- `ApprovalRequest` 包含 `step_index: usize`、`item_id: ItemId`、`allowed_decisions: Vec<ApprovalDecision>`、`status`、`created_at`、`expires_at`。

### 3.5 错误码体系（`error.rs`）
- 定义强类型 `ErrorType` 与 `ErrorCode`（与 [`docs/rpi-server-design.md`](../../rpi-server-design.md#43-http-状态码与错误码映射) 表格逐项一致），提供 `ErrorCode::error_type()` 与 `ErrorCode::default_retryable()`，避免各层手写字符串拼错。

---

## 4. 单元测试与契约验证

在 `crates/rpi-protocol/tests/contract.rs` 编写完备的序列化快照测试：
1. **ID 校验测试**：合法前缀通过，空值、非法字符、跨前缀（如把 `run_1` 反序列化为 `SessionId`）全部失败。
2. **序号字符串化测试**：`Sequence(u64::MAX)` 序列化为 JSON 字符串且无损反序列化。
3. **`Input` 双形态反序列化测试**：纯字符串与 `ContentPart[]` 均正确解析。
4. **全量核心对象 Round-Trip 测试**：`Session`、`Run`、`StepSummary`、`Item`（6 变体）、`ApprovalRequest`、`ServerEvent`（全部事件）、`ListPage<Item>`、`ApiErrorEnvelope` 的 JSON 字段名严格符合 `camelCase` 与设计文档约定。
5. **OpenAPI Feature 验证**：开启 `--features openapi` 时全部 DTO 成功生成 `utoipa` Schema 且无冲突。

---

## 5. 验收标准

```sh
cargo fmt --all -- --check
cargo clippy -p rpi-protocol --all-targets --all-features --locked -- -D warnings
cargo test -p rpi-protocol --all-features --locked
RUSTDOCFLAGS='-D warnings' cargo doc -p rpi-protocol --no-deps --all-features --locked
```

> 注：若 M2 与 M3 分开提交，请在确认 M3 同步跟进前不要合并到主分支；若合并验收，紧接执行 [03-harness-alignment-and-store.md](03-harness-alignment-and-store.md) 后跑全仓门禁。
