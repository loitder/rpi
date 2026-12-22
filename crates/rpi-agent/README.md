# rpi-agent

基于 `rpi-ai` 的内存态通用 Agent Core：驱动 `Run → Step` 四阶段循环、校验并调度工具、维护 `steer` / `follow_up` 队列与 Hooks，并通过 `ExecutionSink` 为宿主提供可靠提交屏障。持久化、会话树、权限审批与多会话宿主由上层 `rpi-harness` 负责。

## 基本用法

```rust,no_run
use rpi_agent::{Agent, AgentOptions};
use rpi_ai::SystemBlock;

let mut agent = Agent::new(AgentOptions {
    system: vec![SystemBlock::new("你是一个编程助手").with_cache_breakpoint(true)],
    tools,
    request_options,
    ..AgentOptions::new(client, model)
})?;

let result = agent.prompt("检查这个项目")
    .cancellation(token)
    .events(&observer)
    .execution_sink(owner)
    .hooks(policy)
    .await?;
println!("outcome={:?} steps={} usage={:?}", result.outcome, result.step_count, result.usage);
```

## 核心接口

- **`Agent` / `AgentOptions` / `AgentLoopRequest`**：`Agent::new(options)` 统一校验工具名与 JSON Schema；`agent.prompt(input)` 返回惰性可配置的 `AgentLoopRequest`（轮询前不发事件、不消费队列、不改历史），同一 `Agent` 可跨多次 `prompt` 复用内存历史。
- **工具抽象**：静态类型化工具实现 `Tool`（`Params: DeserializeOwned + JsonSchema`）并通过 `RegisteredTool::new` 注册；运行时 Schema 工具（如 MCP）通过 `DynamicTool` 接入同一校验、调度、取消与提交链路。`AgentOptions::tool_scheduling` 控制串行或按工具并行。
- **Hook 扩展（`AgentHooks`）**：支持 `prepare_next_step` / `prepare_request` / `transform_context` / `convert_to_llm` / `before_tool_call` / `after_tool_call` / `after_tool_batch` / `finish_step` / `retry_model`，可在 `AgentOptions::hooks` 或单次 `prompt` 上配置。
- **提交与观测分离**：
  - `ExecutionSink`（可靠提交屏障）：完整消息、工具起止与 raw/final 结果必须先经宿主确认，提交失败归类为 `AgentErrorKind::Commit`，立即停止新副作用并等待在途工具收尾。
  - `EventSink`（顺序观察者）：输出 `RunStart` / `RunEnd`、`StepStart` / `StepRetry` / `StepEnd`、`Message*` 与 `ToolExecution*`。
- **交互队列与结果**：`AgentHandle::steer` 与 `follow_up` 在工具批次结束后的安全步边界消费，不抢占在途工具；成功返回 `RunResult { new_messages, outcome: LoopOutcome, step_count, usage }`（`Completed` / `Cancelled` / `EndedByHook`），失败返回 `AgentError`。

## 四阶段执行状态机（`Run → Step`）

一次 `await prompt` 对应一个 **Run**，内部由 1..N 个 1-based **Step** 组成（实现见 [`src/loop.rs`](src/loop.rs)）：

```text
PreparingStep → Generating → [ExecutingTools] → FinishingStep
      ↑                                               │
      └─────────── Next(PreparingStep(...)) ──────────┤
                                                      └─ Terminal(Result<LoopOutcome, AgentError>)
```

| 阶段 | 职责 |
| --- | --- |
| `PreparingStep` | 追加输入、执行 `prepare_next_step` / `prepare_request` / `transform_context` / `convert_to_llm` 并构造携带分段 `Vec<SystemBlock>` 与 `CacheHints` 的请求 |
| `Generating` | 消费 `AssistantStream`、转发 `MessageUpdate`、提交完整 assistant（partial 草稿永不提交为正常消息） |
| `ExecutingTools` | 执行 `before_tool_call`、提交 `ToolStarted`、并发/串行调度工具并实时提交 `Raw` + `after_tool_call`；整批汇合后执行 `after_tool_batch`，再严格按调用顺序提交 `Final`、发出 `ToolExecutionEnd` 并追加 `ToolResult` |
| `FinishingStep` | 执行 `finish_step`、累加单步 `usage`、发出 `StepEnd` 并决策续步或终止 |

`FinishingStep` 按固定优先级决策：提交失败最高优先 → 本步失败时按 `retry_model` 决定**步内重试**（发出 `StepRetry`，**不递增 `step_index` / `step_count`**）→ 取消或 `finish_step` 终止 → 按 **`Steering → ToolResults → FollowUp → Hook`** 续步（递增 `step_index`）→ 否则 `Completed`。取消后必须继续 `await` 直至已启动工具完成收尾并补齐未启动调用的配对结果。

## 运行示例

```sh
# 离线工具循环（无需 API）
cargo run -p rpi-agent --example tool_loop

# 真实 API 示例（读取仓库根目录 agent.local.json，--verbose 在 stderr 输出诊断日志）
cargo run -p rpi-agent --example agent -- '查看 README.md，并介绍这个项目'
cargo run -p rpi-agent --example agent -- --verbose '查看 README.md，并介绍这个项目'
```

整体分层与系统不变量见 [整体架构](../../docs/architecture.md)。
