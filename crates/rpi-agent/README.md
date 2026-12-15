# rpi-agent

基于 `rpi-ai` 的内存 Agent Core，负责模型与工具循环、消息历史、事件、hook 和输入队列。持久化、审批、隔离等应用策略由上层实现。

已有 `Client` 和 `Model` 时，创建 Agent 并提交消息：

```rust,ignore
use rpi_agent::{Agent, AgentOptions};

let mut agent = Agent::new(AgentOptions::new(client, model))?;
let result = agent.prompt("你好").await?;
println!("{:?}", result.outcome);
// 同一个 Agent 保留工作历史，每次 prompt 启动一个新的 Run。
let next = agent.prompt("继续介绍一下工具调用").await?;
```

初始配置统一放在 AgentOptions 中，直接设置字段：

```rust,ignore
let options = AgentOptions {
    system_prompt: Some("你是一个编程助手".into()),
    tools,
    request_options: model_options,
    ..AgentOptions::new(client, model)
};
let mut agent = Agent::new(options)?;
```

核心入口：

- **工具**：实现类型化 `Tool`，使用 `RegisteredTool::new` 注册；运行时 JSON schema 使用 `DynamicTool`，转换成 RegisteredTool 后统一放入 `AgentOptions::tools`，由 `Agent::new` 校验。Core 校验参数、执行工具并将结果交回模型；`content` 给模型，`details` 留给应用。
- **Hook**：实现 `AgentHooks`，通过 `AgentOptions::hooks` 设置默认策略，或通过 `AgentLoopRequest::hooks` 替换本次策略；只需实现需要的方法。安装运行 hook 不影响下一次调用，但 hook 明确返回的上下文和设置更新仍然持久生效。
- **执行提交**：通过 `AgentLoopRequest::execution_sink` 为本次运行绑定唯一 `ExecutionSink`，在完整消息、工具真正开始以及 raw/final 结果处建立可失败屏障。默认无操作，提交失败独立分类为 `AgentErrorKind::Commit`，停止新工作并等待已启动工具收尾。
- **事件**：实现 `EventSink`，通过 `AgentLoopRequest::events` 为本次运行借用观察者，观察模型流、消息和工具生命周期；回调中可读取最新状态。多个观察者通过显式组合的 sink 依序调用。
- **历史与输入**：`state()` 读取状态，`prompt` 接受字符串、单条消息或消息批次；`replace_context` 同步完整工作上下文。`handle().steer()` 在工具批次结束后优先注入，`handle().follow_up()` 在没有 steering 和工具自动续步时消费，均触发同一 Run 的后续 Step。空闲入队不会自动启动执行。
- **取消与结果**：通过 `AgentLoopRequest::cancellation` 传入令牌，取消后继续 await 以等待工具收尾。成功返回 `RunResult`（含新增消息、调度结果 `LoopOutcome`、`step_count` 与累计 `usage`），失败返回 `AgentError`，均保留本次已提交的消息。

`prompt` 返回可配置、可 await 的 `AgentLoopRequest`，请求在被轮询前不发事件、不消费队列、不修改历史。Agent 由调用方 await 驱动，不启动后台任务，同一 Agent 的可变借用保证同时只有一次执行。单次任务和多轮对话都通过 Agent 入口。

```rust,ignore
let result = agent.prompt("检查这个项目")
    .cancellation(token)
    .events(&observer)
    .execution_sink(owner)
    .hooks(run_policy)
    .await?;
```

普通 EventSink 保持顺序 await 和订阅失败语义，与执行提交分离。提交错误可能留下未配对的内存历史，宿主必须根据可靠事实恢复后再继续。`AgentOptions::tool_scheduling` 设置批次调度：`ToolScheduling::PerTool(mode)` 允许工具覆盖默认模式，`ToolScheduling::Sequential` 强制所有工具串行，适用于要求副作用顺序的执行宿主。

工具作者接口与运行时的类型擦除边界分离：`Tool::Params` 同时实现 `DeserializeOwned + JsonSchema`，注册时自动生成并缓存声明，执行时解码成具体参数。私有的调度 trait 和适配器不需要调用方实现；`RegisteredTool` 克隆共享同一个实现，hooks 可以安全保留或替换句柄。类型化和动态工具都经过相同的参数校验、取消、调度、进度与可靠提交屏障。

```rust,no_run
use rpi_agent::{RegisteredTool, AgentToolResult, BoxFuture, Tool, ToolContext, ToolError};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EchoParams { text: String }
#[derive(Debug)]
struct Echo;
impl Tool for Echo {
    type Params = EchoParams;
    fn name(&self) -> &str { "echo" }
    fn description(&self) -> &str { "Return the supplied text" }
    fn execute(&self, params: EchoParams, _: ToolContext)
        -> BoxFuture<'_, Result<AgentToolResult, ToolError>>
    {
        Box::pin(async move { Ok(AgentToolResult::text(params.text)) })
    }
}
let tool = RegisteredTool::new(Echo);
// 将 tool 放入 AgentOptions.tools，由 Agent::new 统一校验。
# Ok::<(), Box<dyn std::error::Error>>(())
```

运行时工具使用 `DynamicTool::new(rpi_ai::Tool { ... }, callback)`。回调接收完整 `ToolCall` 和 `ToolContext` 并返回拥有调用状态的 future，适合 MCP 等动态声明。需要调度偏好时使用 `with_execution_mode`。原来的 `AgentTool` trait 已移除，调用方不再传递 `Arc<dyn AgentTool>`。

运行示例：

```sh
# 离线工具循环，无需 API
cargo run -p rpi-agent --example tool_loop

# 真实 API：文件查看、搜索、计算，默认仅输出最终回答
cargo run -p rpi-agent --example agent
cargo run -p rpi-agent --example agent -- '查看 README.md，并介绍这个项目'

# 同时显示 event / hook 调试日志
cargo run -p rpi-agent --example agent -- --verbose '查看 README.md，并介绍这个项目'
```

最终回答写入 stdout；`--verbose`（或 `-v`）开启的诊断日志写入 stderr。使用 `--help` 查看参数说明。如果最后一步没有可见正文，示例会报告结束原因；遇到输出上限时可调大配置中的 `max_tokens`。

真实 API 示例从仓库根目录的 `agent.local.json` 读取配置，该文件已被 Git 忽略：

```json
{
  "api": "openai-chat",
  "base_url": "https://api.example.com/v1",
  "model": "your-model",
  "api_key": "your-api-key",
  "max_tokens": 1024
}
```

`api` 支持 `openai-chat` 和 `anthropic-messages`；无需认证时，`api_key` 设为 `null`。

更多用法见 [Agent 示例](examples/agent.rs)，参数解析和控制台输出封装在 [cli.rs](examples/agent/cli.rs) 与 [console.rs](examples/agent/console.rs) 中，详细语义见 [设计文档](../../docs/rpi-agent-design.md)。
