# rpi

用 Rust 构建的轻量、可扩展 Coding Agent 引擎与统一控制面服务。

全仓统一遵循 **`Session (ses_*) → Run (run_*) → Step → Item (itm_*)`** 四层领域模型与 **`Approval (apr_*)`** 权限审批契约。所有前端通过统一的 `rpi-client`（`LocalClient` / `HttpClient`）接入单一 `ServerCore` 控制面，支持 **本地 Embedded（零端口单进程）**、**常驻控制面（`rpi serve`）** 与 **瘦客户端挂载（`rpi attach` / `--server`）** 三种正交运行形态。

## 核心文档与工作区结构（7 Crates）

- **[整体架构与统一领域模型](docs/architecture.md)**：四层领域模型、统一词汇、分层与核心接口、系统不变量、权限审批契约与持久化恢复。
- **[控制面 API 与线协议规范](docs/api.md)**：`rpi-protocol` 线格式、统一配置 `rpi.json`、安全鉴权边界、HTTP REST 端点、错误码与 SSE 事件流。

| Crate | 核心职责 | 使用说明 |
| --- | --- | --- |
| `rpi-ai` | OpenAI Chat / Anthropic Messages 协议适配、流式 Thinking / ToolCall / Usage 聚合、跨模型转换 | [crates/rpi-ai](crates/rpi-ai/README.md) |
| `rpi-protocol` | 全仓共享领域模型、带前缀 ID、`ServerEvent`、统一错误与可选 `openapi` 派生（零运行时依赖） | [crates/rpi-protocol](crates/rpi-protocol/README.md) |
| `rpi-agent` | 内存态 `Run → Step` 四阶段循环、工具校验与调度、Hooks、`steer`/`follow_up` 队列、提交屏障 | [crates/rpi-agent](crates/rpi-agent/README.md) |
| `rpi-harness` | `Runtime` 多会话宿主、JSONL Schema v3 持久化与恢复、无锁只读 `SessionStore`（含 `fork`）、审批屏障、`AGENTS.md` + `Skill`、内置与 MCP 工具 | [crates/rpi-harness](crates/rpi-harness/README.md) |
| `rpi-server` | 传输无关 `ServerCore` + `bootstrap`（唯一 `rpi.json` 加载与 `ServerHost`）+ `axum` HTTP REST / SSE / Unix Socket / OpenAPI 3.1 控制面 | [crates/rpi-server](crates/rpi-server/README.md) |
| `rpi-client` | 官方 Rust SDK 与双传输客户端：`RpiClient` trait、`Client` 句柄、`HttpClient`（TCP / Unix Socket / SSE 自动重连）与 `LocalClient`（`embedded`） | [crates/rpi-client](crates/rpi-client/README.md) |
| `rpi-cli` | 极简纯客户端命令行入口：`rpi`（默认全屏 TUI）、`rpi run`、`rpi attach`、`rpi serve`（含 `openapi`）、`rpi session` | [apps/rpi-cli](apps/rpi-cli/README.md) |

## 快速开始

需要 Rust **1.94.0**（已通过 [rust-toolchain.toml](rust-toolchain.toml) 固定）。以下命令均在仓库根目录执行。

### 1. 零配置离线体验

```sh
# 离线工具循环示例（无需 API Key）
cargo run -p rpi-agent --example tool_loop

# 离线 rpi-server + rpi-client SDK 端到端闭环（HTTP REST + SSE）
cargo run -p rpi-server --example sdk_client

# 离线导出 OpenAPI 3.1 规范
cargo run -p rpi-cli -- serve openapi --out openapi.json
```

### 2. 配置模型（统一 `rpi.json`）

在项目根目录创建 `rpi.json`（或全局 `~/.config/rpi/config.json`，支持 `--config` 与 `RPI_CONFIG` 覆盖）：

```json
{
  "defaultModel": "claude-sonnet",
  "models": [
    {
      "id": "claude-sonnet",
      "provider": "anthropic",
      "api": "anthropic-messages",
      "baseUrl": "https://api.anthropic.com",
      "model": "claude-sonnet-4-5",
      "apiKey": "${ANTHROPIC_API_KEY}",
      "maxTokens": 8192,
      "reasoning": "medium"
    }
  ],
  "defaults": {
    "maxSteps": 32,
    "permissions": { "mode": "ask", "rules": [] }
  }
}
```

`api` 支持 `openai-chat` 与 `anthropic-messages`；无需认证时设 `"apiKey": null`。`apiKey` 与 `server.token` 支持 `${ENV_VAR}` 占位符展开并在日志与 API 中严格脱敏。完整配置项见 [API 与配置规范](docs/api.md#2-统一配置rpijson)。

### 3. 本地交互 TUI 与无头执行（Embedded）

```sh
cargo run -p rpi-cli --                                    # 默认全屏 TUI
cargo run -p rpi-cli -- -c                                 # 续接当前目录最近会话
cargo run -p rpi-cli -- -r ses_... --reasoning medium      # 恢复已有会话并设置思考等级
cargo run -p rpi-cli -- run '总结架构'                      # 无头单次执行（默认 never 审批）
cargo run -p rpi-cli -- run --json '总结架构'               # 原生 ServerEvent NDJSON 流
cargo run -p rpi-cli -- run --approval auto-approve '检查测试'
```

### 4. 常驻服务、远程挂载与会话管理

```sh
# 启动控制面服务（默认 127.0.0.1:4096；也支持 unix:///tmp/rpi.sock）
cargo run -p rpi-cli -- serve
cargo run -p rpi-cli -- serve --listen 0.0.0.0:4096 --token "$RPI_SERVER_TOKEN" --allowed-roots "$(pwd)"

# 以全屏 TUI 挂载到已有服务
cargo run -p rpi-cli -- attach http://127.0.0.1:4096

# 管理本地或远程（加 --server）会话
cargo run -p rpi-cli -- session ls
cargo run -p rpi-cli -- session show ses_...
cargo run -p rpi-cli -- session fork ses_... --title 'experiment'
cargo run -p rpi-cli -- session close ses_...
```

> 默认仅自动允许工作区内内置只读工具（`read` / `grep` / `find` / `ls`），其余调用需要审批；无头 `rpi run` 默认以 `permissions.mode = "never"` 按 fail-closed 拒绝需审工具。本地工具以宿主用户权限运行，不提供 OS 沙箱。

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
