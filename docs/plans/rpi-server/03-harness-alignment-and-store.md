# Plan 03（M3）：`rpi-harness` 对齐四层模型、Schema v3、只读 `SessionStore` 与 `rpi-cli` 适配

> **所属总设计**：[`docs/rpi-server-design.md`](../../rpi-server-design.md)  
> **前置条件**：M1（`rpi-ai` Reasoning + `rpi-agent` `Step`）、M2（新 `rpi-protocol`）完成  
> **核心目标**：
> 1. 让 `rpi-harness` 全面采用新 `rpi-protocol` 四层模型（`Session / Run / Step / Item / Approval / ServerEvent`）；
> 2. 升级 JSONL 持久化至 `SCHEMA_VERSION = 3`（记录单步统计与会话元数据）；
> 3. 新增无锁只读 `SessionStore` 与 `fork`，为 `rpi-server` 提供干净的存储底座；
> 4. 同步适配 `apps/rpi-cli`，使全仓编译与全部测试恢复全绿。

---

## 1. `crates/rpi-harness` 详细改造任务

### 1.1 配置与状态语义对齐
1. **`WorkspaceOptions`（`src/options.rs`）**：
   - 将 `max_model_requests` 替换为 `pub max_steps: usize`（默认 `32`），并在 `run_policy.rs` 中严格按 `Step` 计数，达到上限时以 `RunStatus::Incomplete` + `IncompleteReason::MaxSteps` 结算（而非泛化的 `Failed`）。
   - 保留 `model_retries` 作为单步内瞬态模型重试次数，不再消耗 `max_steps`。
   - 新增会话初始元数据支持：`title: Option<String>`、`metadata: BTreeMap<String, String>`、`parent_session_id: Option<SessionId>`。
2. **复用 `rpi_protocol::SessionStatus`**：
   - 移除 `crates/rpi-harness/src/session/view.rs` 中重复定义的旧 `SessionStatus`，统一使用 `rpi_protocol::SessionStatus`（`Idle` / `Busy` / `RequiresAction` / `Cancelling` / `Faulted` / `Closed`）。
3. **带前缀 ID 生成（`src/session/identity.rs`）**：
   - 生成符合 `rpi-protocol` 规范的带前缀 ID：`ses_*`、`run_*`、`itm_*`、`apr_*`（保持排序与单调语义清晰）。

### 1.2 执行引擎与实时事件升级（`execution.rs` & `display.rs`）
1. **打通 `Thinking` 与 `Step` 事件（`src/display.rs`）**：
   - 监听 `rpi_agent::AgentEvent` 全量关键事件：
     - `RunStart` / `RunEnd` → 配合 Session Owner 结算发出 `run.started` / `run.completed`
     - `StepStart { step_index }` → 发出 `step.started`
     - `StepRetry { step_index, attempt, error }` → 发出 `step.retrying`
     - `StepEnd { step_index, outcome }` → 提交并汇总单步 `StepSummary`，发出 `step.completed`
     - `MessageUpdate(StreamEvent::BlockStart / BlockDelta / BlockEnd)`：
       - `ContentDelta::Text` → `item.delta` (`text_delta`)
       - `ContentDelta::Thinking` → `item.delta` (`reasoning_delta`)，不再静默丢弃！
       - 工具调用流式参数增量 → `item.delta` (`tool_arguments_delta`)
     - `ToolExecutionStart` / `ToolExecutionUpdate` / `ToolExecutionEnd` → 统一投影为 `tool_call` Item 的 `item.started` / `item.delta (tool_output_delta)` / `item.completed`。
2. **多模态输入透传（`src/session/input.rs`）**：
   - 将 `SessionHandle::submit` / `steer` / `follow_up` 参数升级为 `rpi_protocol::Input`，把 `ContentPart::Text` 与 `ContentPart::Image` 映射为 `rpi_ai::UserContent`；不支持的片段类型（如尚未接入的文件二进制）显式返回类型化校验错误而非静默吞掉。
3. **审批模型对齐（`src/session/approval.rs`）**：
   - 构造 `rpi_protocol::ApprovalRequest` 时填充 `step_index`、`item_id`、`kind: ApprovalKind`（按 builtin 工具类型准确区分 `CommandExecution` / `FileChange` / `FileRead` / `McpTool` / `ToolExecution`）、`allowed_decisions`（命中强制 `ask` 规则时自动排除 `AllowSession`）、`created_at`、`expires_at`。
   - `respond_approval` 适配 `ApprovalDecision::{AllowOnce, AllowSession, Deny, CancelRun}`，保持同决策幂等、冲突报 `ApprovalConflict` 的现有不变量。

### 1.3 持久化日志升级到 `SCHEMA_VERSION = 3`（`src/session/record.rs` & `persistence.rs` & `state.rs`）
- 升级 `SCHEMA_VERSION` 为 `3`（不保留旧版兼容迁移逻辑，遇旧版日志按现有原则显式报错拒绝）。
- 扩展 `Fact` 记录：
  - `Header`：增加 `title`、`metadata`、`parent_session_id`、`created_at`；
  - 新增 `SessionMetadataUpdated { title, metadata, archived_at }`（支撑 `PATCH /v1/sessions/{id}` 持久化）；
  - 新增 `StepStarted { run_id, step_index, model_id, started_at }`；
  - 新增 `StepCompleted { summary: StepSummary }`（确保进程重启后 `GET /runs/{id}/steps` 与 `Session.usage` 可从日志完整重建）；
  - `RunAccepted` / `InputQueued` / `ApprovalRequested` / `PermissionDecided` / `RunSettled` 全部使用新 `rpi-protocol` 类型。
- 重建状态投影（`state.rs` & `projection.rs`）：
  - 直接提供方法产出权威的 `rpi_protocol::Session`、`Vec<rpi_protocol::Run>`、`Vec<rpi_protocol::StepSummary>`、`Vec<rpi_protocol::Item>` 与 `Vec<rpi_protocol::ApprovalRequest>`；
  - `SessionHandle::wait` 返回权威 `rpi_protocol::Run`；新增 `SessionHandle::run(&self, run_id)`、`SessionHandle::steps(&self, run_id)`、`SessionHandle::items(...)`、`SessionHandle::update_metadata(...)`。
  - `SessionHandle::navigate` 重命名为 `checkout`（`Option<ItemId>`），保持原有不可变树与安全边界校验不变。

### 1.4 新增无锁只读 `SessionStore` 与 `fork`（`src/store.rs`）
将原 `apps/rpi-cli/src/sessions.rs` 的目录遍历与路径拼接逻辑收口到 `crates/rpi-harness/src/store.rs`：
- **核心能力（不获取写锁、不启动 Session Owner）**：
  - `list_persisted(&self, filter, cursor, limit) -> Result<ListPage<Session>, SessionError>`：扫描会话目录的 `*.jsonl`，只读解析构建 `Session`（`loaded: false`）；
  - `read_session(&self, id: &SessionId) -> Result<Session, SessionError>`；
  - `read_items(&self, id: &SessionId, query) -> Result<ListPage<Item>, SessionError>`；
  - `read_runs(&self, id: &SessionId, query) -> Result<ListPage<Run>, SessionError>`；
  - `read_steps(&self, id: &SessionId, run_id: &RunId, query) -> Result<ListPage<StepSummary>, SessionError>`；
  - `read_tree(&self, id: &SessionId, include_items: bool) -> Result<SessionTreeView, SessionError>`；
  - `fork_session(&self, source_id: &SessionId, from_item: Option<ItemId>, options) -> Result<SessionId, SessionError>`：从源会话的活动路径截取到指定 `from_item`，生成带 `parent_session_id` 的新 `.jsonl` 文件。
- **并发安全**：只读扫描绝不修改目标文件、不触发尾部修复（尾部修复仍仅在 `Runtime::open_session` 拿到独占写锁后执行）。

---

## 2. `apps/rpi-cli` 同步适配

1. **配置与模型能力（`apps/rpi-cli/src/settings.rs` & `args.rs`）**：
   - 在 `agent.local.json` 与 CLI 参数中暴露 `reasoning: Option<ReasoningLevel>` 及 `max_steps`（替代旧 `max_requests`）；
   - 当配置开启 `reasoning` 或显式配置 `reasoning_capable: true` 时正确设置 `model.capabilities.reasoning = true`。
2. **消费新 `rpi-protocol` 与 `SessionStore`**：
   - `sessions.rs` 改为委托 `rpi_harness::SessionStore`；
   - `print.rs` / `repl.rs` / `tui/` / `approval.rs` / `output.rs` 切换为消费标准 `ServerEvent`、`Item` 与 `ApprovalDecision::{AllowOnce, AllowSession, Deny, CancelRun}`；
   - TUI / verbose 模式增加对 `reasoning_delta` 思考块与 `step.completed` 单步用量的展示。

---

## 3. 验收标准

1. **核心行为测试（`crates/rpi-harness/tests/`）**：
   - 多步执行正确持久化 `StepStarted` / `StepCompleted`，崩溃恢复与重新打开会话后 `Session.usage` 与 `steps()` 一致；
   - 达到 `max_steps` 时 Run 结算为 `RunStatus::Incomplete { reason: MaxSteps }`；
   - 模型流式输出 `Thinking` 时收到 `item.delta (reasoning_delta)` 与完整 `Item::Reasoning`；
   - 未加载会话调用 `SessionStore::list_persisted` / `read_items` 不创建写锁，与同时被 `Runtime` 打开的其他会话互不干扰；
   - `fork_session` 正确继承截断前缀并保留 `parent_session_id`，且新旧会话完全独立。
2. **全仓门禁通过**：
   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
   cargo test --workspace --all-features --locked
   cargo test -p rpi-agent --example agent --locked
   RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
   ```
