# rpi

用 Rust 构建的轻量、可扩展 Coding Agent 引擎与统一控制面服务。

全仓统一遵循 **`Session (ses_*) → Run (run_*) → Step → Item (itm_*)`** 四层领域模型与 **`Approval (apr_*)`** 权限审批契约。所有前端通过统一的 `rpi-client`（`LocalClient` / `HttpClient`）接入单一 `ServerCore` 控制面，支持 **本地 Embedded（零端口单进程）**、**常驻控制面（`rpi serve`）** 与 **瘦客户端挂载（`rpi attach` / `--server`）** 三种正交运行形态。

## 核心文档与工作区结构（9 Crates）

- **[整体架构与统一领域模型](docs/architecture.md)**：四层领域模型、统一词汇、分层与核心接口、系统不变量、权限审批契约与持久化恢复。
- **[控制面 API 与线协议规范](docs/api.md)**：`rpi-protocol` 线格式、统一配置 `config.toml`、安全鉴权边界、HTTP REST 端点、错误码与 SSE 事件流。
- **[权限与审批体系方案](docs/permission-approval/README.md)**：行业调研、四层纵深防御架构、统一 TOML 策略与 Workspace Trust、Shell AST 防绕过、审批队列、OS 沙箱与脱敏诊断。

| Crate | 核心职责 | 使用说明 |
| --- | --- | --- |
| `rpi-ai` | OpenAI Chat / Anthropic Messages 协议适配、流式 Thinking / ToolCall / Usage 聚合、跨模型转换 | [crates/rpi-ai](crates/rpi-ai/README.md) |
| `rpi-protocol` | 全仓共享领域模型、带前缀 ID、`ServerEvent`、统一错误与可选 `openapi` 派生（零运行时依赖） | [crates/rpi-protocol](crates/rpi-protocol/README.md) |
| `rpi-policy` | 零 UI / 零 TOML 依赖的纯内存权限与安全内核：规则编译、路径/Shell AST 安全规范化、Workspace Trust 门禁、OS 硬沙箱（macOS Seatbelt / Linux `bwrap`）与脱敏诊断 | [crates/rpi-policy](crates/rpi-policy/README.md) |
| `rpi-config` | 全仓唯一配置组件：3 层 `config.toml` 发现/解析/合并、`${ENV_VAR}` 展开、脱敏视图、规则原子写回与 Workspace Trust 存储 | [crates/rpi-config](crates/rpi-config/README.md) |
| `rpi-agent` | 内存态 `Run → Step` 四阶段循环、工具校验与调度、Hooks、`steer`/`follow_up` 队列、提交屏障 | [crates/rpi-agent](crates/rpi-agent/README.md) |
| `rpi-harness` | 纯注入 `Runtime` 多会话宿主、JSONL Schema v3 持久化与恢复、无锁只读 `SessionStore`（含 `fork`）、审批屏障与沙箱执行、`AGENTS.md` + `Skill`、内置与 MCP 工具 | [crates/rpi-harness](crates/rpi-harness/README.md) |
| `rpi-server` | 纯注入传输无关 `ServerCore` + `bootstrap`（`LoadedConfig` → `ServerHost` 薄装配）+ `axum` HTTP REST / SSE / Unix Socket / OpenAPI 3.1 控制面 | [crates/rpi-server](crates/rpi-server/README.md) |
| `rpi-client` | 官方 Rust SDK 与双传输客户端：`RpiClient` trait、`Client` 句柄、`HttpClient`（TCP / Unix Socket / SSE 自动重连）、`LocalClient`（`embedded`）与 SDK `canUseTool` 审批回调 | [crates/rpi-client](crates/rpi-client/README.md) |
| `rpi-cli` | 极简纯客户端命令行入口：`rpi`（默认全屏 TUI）、`rpi run`、`rpi attach`、`rpi serve`（含 `openapi`）、`rpi session`、`rpi config`、`rpi policy`（`check` / `inspect`） | [apps/rpi-cli](apps/rpi-cli/README.md) |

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

# 离线查看已加载配置与策略诊断（无需 API Key）
cargo run -p rpi-cli -- config
cargo run -p rpi-cli -- policy check --cmd "git status && rm -rf /" --trust
cargo run -p rpi-cli -- policy inspect --trust
```

### 2. 配置模型与策略（统一 `config.toml`）

创建用户全局配置 `~/.rpi/config.toml`（环境变量 `RPI_HOME` 可覆盖目录），项目级可按需在 `<workspace>/.rpi/config.toml`（入 Git，未信任仓库整份跳过）与 `<workspace>/.rpi/config.local.toml`（不入 Git）做增量覆盖：

```toml
model = "anthropic/claude-sonnet-4-5"
reasoning = "medium"

[providers.anthropic]
api = "anthropic-messages"
base_url = "https://api.anthropic.com"
api_key = "${ANTHROPIC_API_KEY}"
models = ["claude-sonnet-4-5", "claude-opus-4-1"]

[permissions]
mode = "auto"
```

`api` 支持 `openai-chat` 与 `anthropic-messages`；无需认证时省略 `api_key`。`api_key`、`headers.*`、`server.token` 与 `mcp_servers.*.env.*` 均支持 `${ENV_VAR}` 占位符展开并在日志与 API 中严格脱敏。完整配置项见 [API 与配置规范](docs/api.md#2-统一配置configtoml)。

### 3. 本地交互 TUI 与无头执行（Embedded）

```sh
cargo run -p rpi-cli --                                    # 默认全屏 TUI
cargo run -p rpi-cli -- -c                                 # 续接当前目录最近会话
cargo run -p rpi-cli -- -r ses_... --reasoning medium      # 恢复已有会话并设置思考等级
cargo run -p rpi-cli -- run '总结架构'                      # 无头单次执行（默认 read_only）
cargo run -p rpi-cli -- run --json '总结架构'               # 原生 ServerEvent NDJSON 流
cargo run -p rpi-cli -- run --approval full-access '检查测试'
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

### 5. 权限策略、审批与沙箱

`rpi` 提供对齐行业标准的权限与沙箱体系（详见 [权限与审批体系方案](docs/permission-approval/README.md) 与 [rpi-policy](crates/rpi-policy/README.md)）：

- **3 层统一 TOML 配置**：`~/.rpi/config.toml`（`$RPI_HOME`）→ `.rpi/config.toml`（项目共享，未信任仓库整份忽略）→ `.rpi/config.local.toml`（个人覆盖与审批持久化）→ CLI 参数；`Deny > Ask > Allow`。
- **3 档权限模式（`--approval`）**：`read-only`（只读沙箱）、`auto`（默认，联动 OS `workspace-write` 沙箱，工作区内低打扰、外部/敏感/非沙箱操作审批）、`full-access`（无沙箱免审批，显式 `Deny` 仍不可绕过）；无交互通道时所有 `Ask` 一律 fail-closed 拒绝。
- **离线诊断与运行时控制**：
  - 生效配置查看：`rpi config [--trust|--untrusted] [--json]`
  - 离线策略模拟：`rpi policy check --cmd "..." [--mode ...] [--sandbox ...] [--sandbox-active] [--config FILE] [--json]`
  - 策略与遮蔽冲突审计：`rpi policy inspect [--trust|--untrusted] [--json]`
  - TUI 会话内命令：`/permissions`、`/permissions mode <mode>`、`/permissions revoke <grant_id>`、`/permissions clear`
  - 控制面 REST 端点：`GET/PATCH /v1/sessions/{sessionId}/permissions`、`DELETE /v1/sessions/{sessionId}/permissions/grants[/{grantId}]`
- **OS 级硬沙箱与 MCP 治理**：支持 macOS Seatbelt（`sandbox-exec`）与 Linux `bwrap` 物理隔离（可在 `[sandbox.workspace_write]` 细配）、MCP Server 信任分级与工具白/黑名单（在 `[mcp_servers.<name>]` 一并配置）。

> 默认仅自动允许工作区内非敏感只读工具（`read` / `grep` / `find` / `ls`），其余调用按模式与规则审批或 fail-closed 拒绝；开启 `SandboxMode::WorkspaceWrite` / `ReadOnly` 后由 OS 内核提供物理文件系统与网络隔离。

安装全局 `rpi` 命令：

```sh
cargo install --path apps/rpi-cli --locked
```

## 开发与验证

本地工具与 TUI 面向 macOS / Linux；搜索工具按需依赖 `rg`（ripgrep）与 `fd`。

首次克隆仓库后建议启用本地 Git Hooks（自动校验 Conventional Commits、防误提交凭证/私钥、快速 `rustfmt` 检查及推送前全量门禁），工程规范详见 [AGENTS.md](AGENTS.md)：

```sh
git config core.hooksPath .githooks
```

与 CI 一致的验证门禁：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo test -p rpi-agent --example agent --locked
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
```

## 许可证

[MIT](LICENSE)
