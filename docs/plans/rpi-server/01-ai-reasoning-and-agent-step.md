# Plan 01（M1）：`rpi-ai` 打通 Reasoning 与 `rpi-agent` 统一 `Run` → `Step`

> **所属总设计**：[`docs/rpi-server-design.md`](../../rpi-server-design.md)  
> **前置条件**：无（可独立于 `rpi-protocol` 重写率先执行，并在收尾时全仓全绿）  
> **核心目标**：
> 1. 修复 `rpi-ai` 中 Reasoning / Thinking 的两处协议断口，补齐 `Usage` 累加能力；
> 2. 彻底清除 `rpi-agent` 中 `Run` 与 `Turn` 的概念混用，统一为行业标准 **`Run` → `Step`**，并透出 `step_index` 与 `usage`。

---

## 1. 范围与边界

### 包含
- `crates/rpi-ai`：OpenAI Chat 思考增量解析、Anthropic `thinking` 请求映射、`Usage` 累加方法及协议测试。
- `crates/rpi-agent`：将全部 `Turn*` 符号与状态机阶段统一重命名为 `Step*`；将 `AgentStart/End` 统一为 `RunStart/End`；在事件与 `RunResult` 中透出 `step_index` 与聚合 `usage`。
- `crates/rpi-harness` / `apps/rpi-cli`：仅做适配 `rpi-agent` 重命名所需的最小改动（不提前引入 M2 的新 `rpi-protocol`）。
- 同步更新 `docs/rpi-agent-design.md`、`docs/rpi-agent-state-machine-design.md`、`docs/architecture.md` 中的 `Turn` 描述。

### 不包含
- 不重写 `crates/rpi-protocol`（归属 M2）。
- 不升级 `rpi-harness` JSONL Schema v3 或实现 `SessionStore`（归属 M3）。
- 暂不新增 OpenAI Responses API 适配器（后续独立增量）。

---

## 2. 详细改造任务

### 2.1 `crates/rpi-ai`：打通 Reasoning 全链路

1. **修复 OpenAI Chat 流式思考解析**（`crates/rpi-ai/src/api/openai_chat.rs`）
   - 移除 L164-L168 对 `delta.reasoning_content` / `delta.reasoning` 直接报 `GenerationError::Protocol` 的硬拒绝。
   - 当 `delta.reasoning_content` 或 `delta.reasoning` 为非空字符串时：
     - 若当前未开启思考块，发送 `StreamEvent::BlockStart { index, kind: BlockKind::Thinking }` 并记录思考块索引；
     - 发送 `StreamEvent::BlockDelta { index, delta: ContentDelta::Thinking(s) }`；
     - 当后续开始 `content` 或 `tool_calls` 时，有序关闭已打开的思考块（`BlockEnd`）。
   - 确认 `usage.completion_tokens_details.reasoning_tokens` 解析逻辑不受影响。
   - 检查 OpenAI Chat 历史序列化：确认同源/跨源思考块转换规则（`crates/rpi-ai/src/transform/mod.rs`）与 DeepSeek/兼容端点回放策略一致，并在文档中明确说明。

2. **补齐 Anthropic `reasoning` 请求映射**（`crates/rpi-ai/src/client.rs` & `crates/rpi-ai/src/api/anthropic.rs`）
   - 在 `crates/rpi-ai/src/client.rs` 解除 `model.api != ApiKind::OpenAiChat` 的硬拒绝；改为只要 `model.capabilities.reasoning == true` 且适配器支持即放行。
   - 在 `crates/rpi-ai/src/api/anthropic.rs` 将 `RequestOptions.reasoning: Option<ReasoningLevel>` 映射为 Anthropic 的 `thinking` 请求参数（例如将 `Low / Medium / High` 映射到清晰定义的 `budget_tokens` 梯度，并校验 `max_tokens > budget_tokens` 与 Anthropic 对 `temperature` 的合法约束，不满足时返回明确的 `RequestError::Invalid`）。
   - 保持现有 Anthropic `thinking_delta` / `signature_delta` / `redacted_thinking` 解析与同源回放签名逻辑不变。

3. **`Usage` 聚合辅助**（`crates/rpi-ai/src/usage.rs`）
   - 为 `Usage` 增加累加辅助方法（例如 `pub fn accumulate(&mut self, other: &Usage)`），正确处理 `Option<u64>` 与防溢出饱和/受控加法，供 `rpi-agent` 和 `rpi-harness` 复用。

4. **更新 `rpi-ai` 测试**
   - 更新 `crates/rpi-ai/src/api/openai_chat.rs` 中原先断言 `reasoning_content` 报错的单元测试，改为断言正确产出 `BlockKind::Thinking` + `AssistantContent::Thinking`。
   - 在 `crates/rpi-ai/tests/http_protocols.rs` 新增 OpenAI Chat `reasoning_content` 流式集成测试与 Anthropic `options.reasoning` 请求体映射测试。

---

### 2.2 `crates/rpi-agent`：清除 `Turn`，统一 `Run` → `Step`

严格按 [`docs/rpi-server-design.md`](../../rpi-server-design.md#22-命名禁区与废弃术语对照) 统一符号：

| 文件 | 变更前 | 变更后 |
| --- | --- | --- |
| `src/events.rs` | `AgentEvent::AgentStart` / `AgentEnd` | `AgentEvent::RunStart` / `RunEnd` |
| `src/events.rs` | `AgentEvent::TurnStart` / `TurnEnd(TurnOutcome)` | `AgentEvent::StepStart { step_index: usize }` / `StepEnd { step_index: usize, outcome: StepOutcome }` |
| `src/events.rs` | `AgentEvent::ModelRetry { retry, error }` | `AgentEvent::StepRetry { step_index: usize, attempt: usize, error: StreamError }` |
| `src/types.rs` | `TurnOutcome` | `StepOutcome`（保持 `Completed { assistant, tool_results }` / `Failed` / `Cancelled`） |
| `src/types.rs` | `RunOutcome` | `LoopOutcome`（避免与 `rpi-protocol` 的 `RunStatus` 混淆） |
| `src/types.rs` | `RunResult { new_messages, outcome }` | 增加 `pub step_count: usize`、`pub usage: rpi_ai::Usage` |
| `src/hooks.rs` | `TurnDecision` / `AgentTurnContext` / `NextTurnUpdate` | `StepDecision` / `StepContext`（增加 `pub step_index: usize`）/ `NextStepUpdate` |
| `src/hooks.rs` | `AgentHooks::finish_turn` / `prepare_next_turn` | `AgentHooks::finish_step` / `prepare_next_step` |
| `src/hooks.rs` | `ModelRetryContext { error, retries }` | 增加 `pub step_index: usize`（`attempt` 语义明确为当前步内已重试次数） |
| `src/loop.rs` | `PreparingTurn` / `FinishingTurn` | `PreparingStep` / `FinishingStep`；在循环中维护 1-based `step_index` 与累计 `usage` |
| `src/lib.rs` | 旧 re-export | 同步导出新符号，彻底移除 `Turn*` 导出 |

> **风格约束**：确保 `crates/rpi-agent/src/error.rs` 集中存放全部错误类型（不把错误枚举散落到 `types.rs` / `hooks.rs` / `events.rs`）。

---

### 2.3 下游最小同步适配与文档更新

1. **`crates/rpi-harness`**：
   - 更新 `execution.rs`、`run_policy.rs`、`display.rs`、`extensions.rs` 中引用 `AgentHooks` / `AgentEvent` / `Turn*` 的代码以通过编译。
2. **`crates/rpi-agent/examples/` & `tests/`**：
   - 同步更新 `examples/agent/`、`examples/tool_loop.rs` 及全部单元测试/集成测试。
3. **文档同步**：
   - 更新 `docs/rpi-agent-state-machine-design.md`、`docs/rpi-agent-design.md`、`docs/architecture.md` 中所有 `Turn` 阶段名为 `Step`。

---

## 3. 验收标准

1. 全仓检索 `TurnStart` / `TurnEnd` / `TurnOutcome` / `TurnDecision` / `finish_turn` / `PreparingTurn` 结果为 **0 处**（仅历史调研文档 `codex-app-server-protocol-research.md` 除外）。
2. OpenAI Chat 兼容端点返回 `delta.reasoning_content` 时能完整聚合为 `AssistantContent::Thinking`；Anthropic 传入 `options.reasoning` 时正确发出 `thinking` 参数。
3. `rpi-agent` 单次多步执行正确递增 `step_index`（1, 2, ...），`RunResult.step_count` 与 `RunResult.usage` 与各步 `StepEnd` 汇总一致。
4. 全部工作区门禁命令通过：
   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
   cargo test --workspace --all-features --locked
   cargo test -p rpi-agent --example agent --locked
   RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
   ```
