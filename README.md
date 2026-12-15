# rpi

用 Rust 构建的轻量、可扩展 Coding Agent 引擎与统一控制面服务。

全仓统一遵循 **`Session (ses_*) → Run (run_*) → Step → Item (itm_*)`** 四层领域模型与 **`Approval (apr_*)`** 权限审批契约，既可直接以本地 CLI / TUI 运行，也可通过 `rpi serve` 对外提供标准 HTTP REST + SSE + OpenAPI 3.1 服务（支持 TCP 与 Unix Domain Socket）。

## 工作区结构

| Crate | 核心职责 | 文档 |
| --- | --- | --- |
| `rpi-ai` | OpenAI Chat / Anthropic Messages 协议适配、流式 Thinking / ToolCall / Usage 聚合、跨模型转换 | [使用说明](crates/rpi-ai/README.md) · [设计](docs/rpi-ai-design.md) |
| `rpi-protocol` | 全仓共享领域模型、带前缀 ID、`ServerEvent`、统一错误与可选 `openapi` 派生（零运行时依赖） | [使用说明](crates/rpi-protocol/README.md) · [规范](docs/rpi-server-design.md) |
| `rpi-agent` | 内存态 `Run → Step` 四阶段循环、工具校验与调度、Hooks、steering / follow-up 队列、提交屏障 | [使用说明](crates/rpi-agent/README.md) · [设计](docs/rpi-agent-design.md) |
| `rpi-harness` | `Runtime` 多会话宿主、JSONL Schema v3 持久化与恢复、无锁只读 `SessionStore`（含 `fork`）、审批屏障、内置与 MCP 工具 | [使用说明](crates/rpi-harness/README.md) · [审批](docs/tool-approval-design.md) |
| `rpi-server` | 传输无关 `ServerCore` + `axum` HTTP REST / SSE / Unix Socket / OpenAPI 3.1 控制面 | [使用说明](crates/rpi-server/README.md) · [规范](docs/rpi-server-design.md) |
| `rpi-cli` | 统一命令行入口：`rpi serve`、`rpi serve openapi`、print / REPL / NDJSON / Ratatui TUI | [使用说明](apps/rpi-cli/README.md) |

架构全景、系统不变量与数据归属见 [整体架构](docs/architecture.md)。

## 快速开始

需要 Rust **1.94.0**（已通过 [rust-toolchain.toml](rust-toolchain.toml) 固定）。以下命令均在仓库根目录执行。

### 1. 零配置离线体验

```sh
# 离线工具循环示例（无需 API Key）
cargo run -p rpi-agent --example tool_loop

# 离线 rpi-server + SDK 客户端示例（HTTP REST + SSE 闭环）
cargo run -p rpi-server --example sdk_client

# 离线导出 OpenAPI 3.1 规范
cargo run -p rpi-cli -- serve openapi --out openapi.json
```

### 2. 配置模型

在仓库根目录创建 `agent.local.json`（已被 Git 忽略）：

```json
{
  "api": "openai-chat",
  "base_url": "https://api.example.com/v1",
  "model": "your-model",
  "api_key": "your-api-key",
  "max_tokens": 4096
}
```

`api` 支持 `openai-chat` 与 `anthropic-messages`；无需认证时设 `"api_key": null`。可选配置 `"reasoning": "low"|"medium"|"high"`、`"max_steps"`、`"permissions"`、`"builtin_tools"`、`"mcp_servers"`。

### 3. 启动统一服务（`rpi serve`）

```sh
# 本地 TCP（默认 127.0.0.1:4096）
cargo run -p rpi-cli -- serve

# 本机 Unix Domain Socket（自动 0600 权限）
cargo run -p rpi-cli -- serve --listen unix:///tmp/rpi.sock

# 监听非 loopback 时必须配置 --token（或环境变量 RPI_SERVER_TOKEN）
cargo run -p rpi-cli -- serve --listen 0.0.0.0:4096 --token "$RPI_SERVER_TOKEN" --allowed-roots "$(pwd)"
```

### 4. 本地终端交互（TUI / REPL / Print）

```sh
cargo run -p rpi-cli -- --tui                              # 全屏 TUI
cargo run -p rpi-cli -- --tui --reasoning medium           # 开启思考块展示
cargo run -p rpi-cli --                                    # 交互式 REPL
cargo run -p rpi-cli -- --resume ses_...                   # 恢复已有会话
cargo run -p rpi-cli -- --approval auto-approve -p '检查测试'  # 单次执行
cargo run -p rpi-cli -- --json -p '总结架构'                # NDJSON 事件流
```

> 默认仅自动允许工作区内内置只读工具（`read` / `grep` / `find` / `ls`），其余调用需要审批；print / JSON / 管道无审批通道，会按 fail-closed 拒绝。本地工具以宿主用户权限运行，不提供 OS 沙箱。

安装全局 `rpi` 命令：

```sh
cargo install --path apps/rpi-cli --locked
```

## 开发与验证

本地工具与 TUI 面向 macOS / Linux；搜索工具按需依赖 `rg`（ripgrep）与 `fd`。与 CI 一致的验证门禁：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo test -p rpi-agent --example agent --locked
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
```

## 许可证

[MIT](LICENSE)
