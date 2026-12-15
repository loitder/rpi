# rpi-agent 设计与状态机

`rpi-agent` 是基于 `rpi-ai` 的内存态通用 Agent Core：管理工作上下文、驱动 `Run → Step` 四阶段循环、校验并调度工具、维护输入队列与扩展 Hooks，并向宿主提供可靠提交屏障。持久化、会话树、权限策略与多会话调度由上层 `rpi-harness` 负责。

## 1. 核心入口与边界

- **`Agent` 与 `AgentOptions`**：`Agent::new(options)` 统一校验工具名称与 JSON Schema；`agent.prompt(input)` 返回惰性可配置的 `AgentLoopRequest`（未轮询前不发事件、不消费队列、不改历史），支持按次绑定 `.cancellation(...)`、`.events(...)`、`.execution_sink(...)`、`.hooks(...)`。
- **工具抽象**：
  - 静态类型化工具实现 `Tool`（`Params: DeserializeOwned + JsonSchema`），通过 `RegisteredTool::new` 注册，Core 统一生成/校验 Schema 并解码参数。
  - 运行时工具（如 MCP）通过 `DynamicTool` 接入同一条校验、调度、取消与提交链路。
  - `AgentToolResult` 区分给模型的 `content` 与给应用的 `details`；`AgentOptions::tool_scheduling` 控制串行或按工具并行。
- **两条观测/提交路径**：
  - `ExecutionSink`（可靠提交屏障）：完整消息、工具开始与 raw/final 结果必须先经宿主确认，提交失败归类为 `AgentErrorKind::Commit`，停止新工作并等待已启动工具收尾。
  - `EventSink`（顺序观察者）：发送 `RunStart` / `RunEnd`、`StepStart { step_index }` / `StepRetry { step_index, attempt, error }` / `StepEnd { step_index, outcome }`、`MessageStart` / `MessageUpdate` / `MessageEnd` / `MessageFailed`、`ToolExecution*`。
- **执行结果**：成功返回 `RunResult { new_messages, outcome: LoopOutcome, step_count, usage }`（`LoopOutcome` 为 `Completed` / `Cancelled` / `EndedByHook`）；失败返回 `AgentError`（集中定义于 [`src/error.rs`](../crates/rpi-agent/src/error.rs)）。

## 2. 四阶段执行状态机（`Run → Step`）

一次 `await prompt` 对应一个 **Run**，内部由 1..N 个 1-based **Step** 组成；实现位于 [`src/loop.rs`](../crates/rpi-agent/src/loop.rs)，回归测试见 [`tests/state_machine.rs`](../crates/rpi-agent/tests/state_machine.rs)。

```mermaid
stateDiagram-v2
    state decision <<choice>>
    state "Terminal(Result<LoopOutcome, AgentError>)" as Terminal

    [*] --> PreparingStep: 输入校验通过并触发 RunStart
    PreparingStep --> Generating: 请求就绪
    Generating --> ExecutingTools: 收到完整 assistant 且含工具调用
    Generating --> FinishingStep: 无工具调用 / 普通失败 / 取消
    ExecutingTools --> FinishingStep: 工具批次及必要收尾完成
    PreparingStep --> FinishingStep: 本步已开始后准备失败或取消
    FinishingStep --> decision
    decision --> PreparingStep: Next(PreparingStep(...))
    decision --> Terminal: Terminal(result)
    Terminal --> [*]
```

| 阶段 | 职责 | 出口 |
| --- | --- | --- |
| `PreparingStep` | 按来源追加输入、执行 `prepare_next_step` / `transform_context` / `convert_to_llm` / `before_request` 并构造模型请求 | `Generating`（或本步已开始后的失败/取消进入 `FinishingStep`） |
| `Generating` | 消费 `rpi_ai::AssistantStream`、转发 `MessageUpdate`、提交完整 assistant（partial 草稿永不提交为正常消息） | 有工具调用 → `ExecutingTools`；否则 → `FinishingStep` |
| `ExecutingTools` | 依次执行 `before_tool_call`、提交 `ToolStarted`、调度工具、执行 `after_tool_call` 与结果提交屏障 | `FinishingStep` |
| `FinishingStep` | 执行 `finish_step` hook、累加已完成步的 `usage`、发出 `StepEnd` 并决策下一步或终止 | `Next(PreparingStep(...))` 或 `Terminal` |

## 3. 续步、步内重试与输入队列

`FinishingStep` 按固定优先级决策：先保留提交失败 → 本步失败时按 `on_model_retry` 判断是否步内重试 → 本步成功时先检查取消与 `finish_step` 的 `End` → 再按 **`Steering → ToolResults → FollowUp → Hook`** 决定续步，均不满足则 `Completed`。

| 转换原因 | 触发与行为 | 对 `step_index` / `step_count` 的影响 |
| --- | --- | --- |
| `Steering` | 通过 `AgentHandle::steer` 注入的指令，在当前工具批次结束后优先消费 | 递增（进入下一 Step） |
| `ToolResults` | 存在非空工具结果且并非全部请求终止 | 递增（进入下一 Step） |
| `FollowUp` | 无 steering 且无工具续步时，消费 `AgentHandle::follow_up` 队列 | 递增（进入下一 Step） |
| `Hook` | `finish_step` 返回 `StepDecision::Continue` 且无其他续步原因 | 递增（进入下一 Step） |
| `Retry` | 瞬态模型流失败且 `on_model_retry` 允许重试；跳过 `prepare_next_step`，不重复追加输入、不消费队列 | **保持不变**（发出 `StepRetry { step_index, attempt }`，不膨胀 `step_count`） |

## 4. 关键不变量

- **不抢占在途工具批次**：`steer` 与 `follow_up` 只在工具批次结束后的安全步边界生效，空闲入队永不自动启动 Run。
- **取消等待收尾**：取消后继续 await 直到已启动工具完成收尾、未启动调用补齐配对结果后再返回 `Terminal(Ok(LoopOutcome::Cancelled))`。
- **提交失败最高优先级**：一旦 `ExecutionSink` 返回错误，立刻停止新副作用并等待在途工具收尾，跳过 `finish_step` / `StepEnd` / 重试，且提交错误不会被后续观察者错误覆盖。
- **步数与用量准确**：`RunResult.step_count` 仅计启动过的逻辑步（不含步内重试），`RunResult.usage` 通过 `Usage::accumulate` 与所有已完成 `StepEnd` 的 `assistant.usage` 精确一致。
