# rpi

用 Rust 重写 Pi，构建轻量、可扩展的终端编程 Agent。

目前已实现模型接入层 **rpi-ai**、通用 Agent Core **rpi-agent** 和本地 **rpi-harness**：可持久化的会话树、崩溃恢复、Runtime 多会话控制、CLI / REPL / JSON，以及 Skills、模板、扩展 hooks、MCP stdio 工具与上下文压缩。远程接入保留为后续工作。

## 项目结构

| 组件 | 职责 | 文档 |
| --- | --- | --- |
| `rpi-ai` | 模型协议接入、统一消息与流式事件、工具调用解析、跨模型消息转换 | [使用说明](crates/rpi-ai/README.md) · [设计文档](docs/rpi-ai-design.md) |
| `rpi-agent` | Agent 状态、模型与工具循环、工具参数校验与执行、事件、hook 和输入队列 | [使用说明](crates/rpi-agent/README.md) · [设计文档](docs/rpi-agent-design.md) |
| `rpi-protocol` | SessionId / RunId / EntryId、输入、运行结果和展示事件 | [使用说明](crates/rpi-protocol/README.md) |
| `rpi-harness` | Session、历史提交与恢复、上下文投影、资源与工具扩展、多会话管理 | [使用说明](crates/rpi-harness/README.md) · [整体架构](docs/architecture.md) |
| `rpi-cli` | print / REPL / JSON / TUI、本地配置、多会话切换与协作取消 | [使用说明](apps/rpi-cli/README.md) |

组件职责、数据归属和执行链路见[整体架构](docs/architecture.md)，循环阶段与转换见[状态机设计](docs/rpi-agent-state-machine-design.md)。远程交互协议的参考调研见 [Codex App Server 协议](docs/codex-app-server-protocol-research.md)。

当前支持：

- **模型接入**：OpenAI Chat Completions、Anthropic Messages，以及兼容 OpenAI Chat Completions 的服务。
- **流式响应**：统一处理文本、思考、工具调用和 token 用量，支持取消与部分结果保留。
- **工具循环**：校验工具参数，执行工具，再将结果交回模型，支持串行或并行执行。
- **运行时扩展**：通过事件订阅观察执行过程，通过 hook 调整请求、拦截工具和控制回合；通过 steering / follow-up 队列接收后续输入。
- **持久化**：同步 JSONL 提交、独占写锁、损坏尾行备份、Interrupted 恢复；恢复不会自动重放工具。
- **会话控制**：Runtime 独占各 Session，运行中仍能查询、steering、follow-up、取消；树导航与分支保留原始历史。
- **长会话与工具扩展**：具备来源映射的上下文投影、手动及自动摘要、保守字节预算、有限模型重试、Skills / 模板、Rust hooks / tools 和 MCP stdio。

Core 管理内存中的执行流程；Harness 管理提交、恢复和编程会话业务。工具调用现已支持策略和交互审批，默认允许工作区内内置读取，其余需授权；参见[权限审批设计](docs/tool-approval-design.md)。工具以宿主权限执行，cwd 是执行目录；远程 server/client 和执行隔离尚未实现。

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

### 3. 运行 Coding Agent

在仓库根目录创建 `agent.local.json`：

```json
{
  "api": "openai-chat",
  "base_url": "https://api.example.com/v1",
  "model": "your-model",
  "api_key": "your-api-key",
  "max_tokens": 4096
}
```

`api` 支持 `openai-chat` 和 `anthropic-messages`；无需认证时将 `api_key` 设为 `null`。配置文件已被 Git 忽略。

```sh
cargo run -p rpi-cli -- --approval auto-approve -p '检查项目并修复测试失败'
cargo run -p rpi-cli -- --cwd ./demo --config ./agent.local.json -p '修复测试失败'
cargo run -p rpi-cli --                         # REPL
cargo run -p rpi-cli -- --resume SESSION_ID     # 恢复会话
cargo run -p rpi-cli -- --json -p '检查测试'     # NDJSON
cargo run -p rpi-cli -- --tui                   # 全屏终端
```

终端 REPL/TUI 默认提供审批；print/JSON/管道没有审批通道，会拒绝未授权调用。可信自动化可显式使用 `--approval auto-approve`，仍受显式 deny/ask 规则约束。

CLI 默认从 cwd 读取 `agent.local.json`；显式 `--config` 相对启动目录。`read / edit / write / bash` 在会话 cwd 执行，工具路径可访问 cwd 外，未提供沙箱。stdout 输出最终回答，`-v` 将工具进度输出到 stderr；Ctrl+C 取消并等待工具收尾。退出码：完成 `0`、执行失败 `1`、参数错误 `2`、取消 `130`。安装后可直接使用 `rpi -p`：

按需启用搜索工具：`rpi --tools read,grep,find,ls -p '审查 src 的实现'`；`grep / find / ls` 默认关闭，分别提供内容搜索、glob 查找和目录列举。`grep` 需要 ripgrep（`rg`），`find` 需要 fd；`agent.local.json` 可用 `"builtin_tools": ["read", "grep", "find", "ls"]` 配置，`--tools` 优先。SDK 使用 `BuiltinTool::read_only()`，行为及设计取舍见 [工具文档](crates/rpi-harness/README.md#只读探索与-pi-行为对齐)。


```sh
cargo install --path apps/rpi-cli --locked
rpi --help
```

原生多轮调用见 [Session 示例](crates/rpi-harness/examples/session.rs)，多会话控制见 [Runtime 示例](crates/rpi-harness/examples/runtime.rs)。原有只读工具与 hook 教学示例仍可运行：

```sh
cargo run -p rpi-agent --example agent -- '查看 README.md，并介绍这个项目'
```

这个 [Agent 示例](crates/rpi-agent/examples/agent.rs)提供目录浏览、文件读取、文本搜索和数值计算工具，默认将最终回答输出到 stdout。添加 `--verbose`（或 `-v`）可同时将 event / hook 调试日志输出到 stderr：

```sh
cargo run -p rpi-agent --example agent -- --verbose '查看 README.md，并介绍这个项目'
```

## 开发与验证

与 CI 一致的检查命令：

本地工具和 TUI 当前面向 macOS / Linux；集成测试需要 `bash`、`rustc`、Python 3，TUI 还使用系统 `stty`。测试通过本地 HTTP / stdio fixtures 验证协议，不需要模型凭据。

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
