# rpi-agent

基于 `rpi-ai` 的内存态通用 Agent Core：驱动 `Run → Step` 四阶段循环、校验并调度工具、维护 `steer` / `follow_up` 队列与 Hooks，并通过 `ExecutionSink` 为宿主提供可靠提交屏障。

## 基本用法

```rust,ignore
use rpi_agent::{Agent, AgentOptions};

let mut agent = Agent::new(AgentOptions {
    system_prompt: Some("你是一个编程助手".into()),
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

## 核心能力

- **惰性 Run 驱动**：`prompt` 返回 `AgentLoopRequest`，轮询前不触发事件、不消费队列、不改历史；同一个 `Agent` 可跨多次 `prompt` 复用内存历史。
- **工具抽象**：静态工具实现 `Tool`（`Params: DeserializeOwned + JsonSchema`）并用 `RegisteredTool::new` 注册；运行时 Schema 工具（如 MCP）用 `DynamicTool` 接入同一校验、调度与提交链。`AgentOptions::tool_scheduling` 控制串行或按工具并行。
- **Hook 扩展**：实现 `AgentHooks`（`prepare_next_step` / `transform_context` / `convert_to_llm` / `before_request` / `before_tool_call` / `after_tool_call` / `finish_step` / `on_model_retry`），按次覆盖或配置在 `AgentOptions::hooks`。
- **提交与观测分离**：`ExecutionSink` 为可靠提交屏障（失败归类为 `AgentErrorKind::Commit`，停止新工作并等待在途工具收尾）；`EventSink` 顺序观察 `RunStart` / `RunEnd`、`StepStart` / `StepRetry` / `StepEnd`、`Message*` 与 `ToolExecution*`。
- **交互队列与取消**：`AgentHandle::steer` 与 `follow_up` 在安全步边界消费，不抢占在途工具批次；取消后继续 `await` 直至已启动工具收尾并返回 `RunResult { new_messages, outcome: LoopOutcome, step_count, usage }`。

## 运行示例

```sh
# 离线工具循环（无需 API）
cargo run -p rpi-agent --example tool_loop

# 真实 API 示例（读取仓库根目录 agent.local.json，--verbose 在 stderr 输出诊断日志）
cargo run -p rpi-agent --example agent -- '查看 README.md，并介绍这个项目'
cargo run -p rpi-agent --example agent -- --verbose '查看 README.md，并介绍这个项目'
```

详细状态机与不变量见 [rpi-agent 设计与状态机](../../docs/rpi-agent-design.md)。
