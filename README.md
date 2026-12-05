# rpi

用 Rust 重写 Pi，构建轻量、可扩展的终端编程 Agent。

目前已实现模型接入层 **rpi-ai** 和通用 Agent Core **rpi-agent**，可运行模型对话与工具调用示例。终端应用仍在构建中，当前以可组合的库和示例为主要入口。

## 项目结构

| 组件 | 职责 | 文档 |
| --- | --- | --- |
| `rpi-ai` | 模型协议接入、统一消息与流式事件、工具调用解析、跨模型消息转换 | [使用说明](crates/rpi-ai/README.md) · [设计文档](docs/rpi-ai-design.md) |
| `rpi-agent` | Agent 状态、模型与工具循环、工具参数校验与执行、事件、hook 和输入队列 | [使用说明](crates/rpi-agent/README.md) · [设计文档](docs/rpi-agent-design.md) |

当前支持：

- **模型接入**：OpenAI Chat Completions、Anthropic Messages，以及兼容 OpenAI Chat Completions 的服务。
- **流式响应**：统一处理文本、思考、工具调用和 token 用量，支持取消与部分结果保留。
- **工具循环**：校验工具参数，执行工具，再将结果交回模型，支持串行或并行执行。
- **运行时扩展**：通过事件订阅观察执行过程，通过 hook 调整请求、拦截工具和控制回合；通过 steering / follow-up 队列接收后续输入。

Core 管理内存中的状态与执行流程；会话持久化、权限审批、隔离、MCP、skills、插件和终端 UI 属于上层应用职责。

## 快速开始

需要 Rust **1.94.0**，仓库通过 [rust-toolchain.toml](rust-toolchain.toml) 固定工具链。以下命令均在仓库根目录执行。

### 1. 运行离线 Agent 示例

无需配置模型或 API 凭证，即可体验“模型发起工具调用 → 工具执行 → 模型回复”的完整流程：

```sh
cargo run -p rpi-agent --example tool_loop
```

示例使用预设模型响应，执行过程不访问模型服务；首次构建需要下载 Cargo 依赖。

### 2. 连接模型对话

使用 OpenAI Chat Completions 兼容端点，将模型、地址与凭证替换为实际配置：

```sh
MODEL=my-model BASE_URL=http://localhost:8000/v1 API_KEY=local \
  cargo run -p rpi-ai --example chat -- '你好'
```

将 `chat` 换成 `streaming` 可查看流式输出。使用 Anthropic Messages 时增加 `PROTOCOL=anthropic`，并配置对应的端点与模型；服务无需认证时可省略 `API_KEY`。`MAX_TOKENS` 可设置最大输出 token 数，默认为 `1024`。

### 3. 运行真实模型 Agent

在仓库根目录创建 `agent.local.json`：

```json
{
  "api": "openai-chat",
  "base_url": "https://api.example.com/v1",
  "model": "your-model",
  "api_key": "your-api-key",
  "max_tokens": 1024
}
```

`api` 支持 `openai-chat` 和 `anthropic-messages`；无需认证时将 `api_key` 设为 `null`。配置文件已被 Git 忽略。

```sh
cargo run -p rpi-agent --example agent -- '查看 README.md，并介绍这个项目'
```

这个 [Agent 示例](crates/rpi-agent/examples/agent.rs)提供目录浏览、文件读取、文本搜索和数值计算工具，默认将最终回答输出到 stdout。添加 `--verbose`（或 `-v`）可同时将 event / hook 调试日志输出到 stderr：

```sh
cargo run -p rpi-agent --example agent -- --verbose '查看 README.md，并介绍这个项目'
```

## 开发与验证

与 CI 一致的检查命令：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo test -p rpi-agent --example agent --locked
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
```

更多可运行用法见 [rpi-ai 示例](crates/rpi-ai/examples)和 [rpi-agent 示例](crates/rpi-agent/examples)。接口用法从各组件的使用说明开始，架构与执行语义见对应设计文档。

## 许可证

[MIT](LICENSE)
