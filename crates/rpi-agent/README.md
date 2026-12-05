# rpi-agent

基于 `rpi-ai` 的内存 Agent Core，负责模型与工具循环、消息历史、事件、hook 和输入队列。持久化、审批、隔离等应用策略由上层实现。

已有 `Client` 和 `Model` 时，创建 Agent 并提交消息：

```rust,ignore
use rpi_agent::{Agent, AgentLoopConfig, CancellationToken};
use rpi_ai::{Message, UserContent, UserMessage};

let mut agent = Agent::new(AgentLoopConfig::new(client, model));
let input = Message::User(UserMessage {
    content: vec![UserContent::Text("你好".into())],
});
let result = agent.prompt(vec![input.into()], CancellationToken::new()).await?;
println!("{:?}", result.outcome);
```

核心入口：

- **工具**：实现 `AgentTool`，通过 `AgentContext::with_tools` 注册。Core 校验参数、执行工具并将结果交回模型；`content` 给模型，`details` 留给应用。
- **Hook**：实现 `AgentHooks`，通过 `AgentLoopConfig::with_hooks` 安装，可调整请求、拦截工具和控制回合；只需实现需要的方法。
- **事件**：实现 `EventSink`，通过 `Agent::subscribe` 观察模型流、消息和工具生命周期，回调中可读取最新状态。
- **历史与输入**：`state()` 读取状态，`continue_run()` 继续执行；`handle().steer()` 插入优先指令，`handle().follow_up()` 排入后续任务。
- **取消与结果**：传入 `CancellationToken`，取消后继续 await 以等待工具收尾。成功返回 `LoopResult`，失败返回 `AgentError`，均保留本次已提交的消息。

Agent 由调用方 await 驱动，不启动后台任务。无需持有 Agent 实例时，也可使用 `agent_loop` / `agent_loop_continue`。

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

最终回答写入 stdout；`--verbose`（或 `-v`）开启的诊断日志写入 stderr。使用 `--help` 查看参数说明。如果最后一轮没有可见正文，示例会报告结束原因；遇到输出上限时可调大配置中的 `max_tokens`。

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
