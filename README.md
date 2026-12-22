<div align="center">

# rpi

**Pure-Rust Coding Agent Harness, Unified Control Plane & Embeddable SDK**

用 Rust 构建的轻量、可扩展 Coding Agent 引擎与统一控制面——既是开箱即用的终端编程助手，也是可嵌入、可远程挂载、自带 OS 硬沙箱与确定性策略内核的 Agent 基础设施。

[![CI](https://github.com/loitder/rpi/actions/workflows/rust.yml/badge.svg)](https://github.com/loitder/rpi/actions/workflows/rust.yml)
[![Rust 1.94+](https://img.shields.io/badge/rust-1.94%2B%20%7C%20Edition%202024-orange.svg)](rust-toolchain.toml)
[![Unsafe Forbidden](https://img.shields.io/badge/unsafe__code-forbid-brightgreen.svg)](Cargo.toml)
[![OpenAPI 3.1](https://img.shields.io/badge/OpenAPI-3.1-6BA539.svg)](docs/api.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[核心亮点](#核心亮点) · [60 秒上手](#60-秒快速上手) · [安全与沙箱](#纵深安全与-os-硬沙箱) · [SDK 嵌入](#作为-rust-sdk-嵌入) · [架构与 Crates](#架构与工作区10-crates) · [文档](#深度文档)

</div>

---

## 核心亮点

`rpi` 将交互式终端体验与清晰的控制面架构结合在一起——既可以直接装 CLI 当日常编程助手，也能按需拆解嵌入自己的应用与 CI 流水线：

- **一套内核，全端统一控制面（Daemon-First）**：默认自动拉起并复用本机共享后台 Daemon（`unix://$RPI_HOME/run/rpi.sock`），CLI、桌面端与多终端共享同一 `ServerCore` 无锁冲突；需单进程隔离时传 `--embedded`；也支持 `rpi serve` + `rpi attach` 远程挂载与 `git diff | rpi run --json` 无头管道。
- **纵深安全与可审计策略**：内置递归下降 **Shell AST 解析器**（拆解复合命令、重定向与包装器）+ 符号链接祖先校验 + **macOS Seatbelt / Linux `bwrap` OS 级硬沙箱** + `Deny > Ask > Allow` 确定性策略引擎。无交互通道默认 **Fail-Closed**，并支持离线策略推演与完整决策追踪（`rpi doctor check`）。
- **Git 风格的不可变会话树与四层上下文治理**：基于目录型 Schema v4 持久化（`ses_*/{events.jsonl,meta.json,artifacts/,backups/}`），所有状态先 `sync_data` 落盘再推进副作用，只读查询与 `fork` 零锁解耦；内置缓存前缀锁定的 **四层长上下文引擎**（大输出外置 `ArtifactStore` + `read("artifact://...")` 回读 → 缓存感知批量 `Prune` → Cache-Safe `Split-Run` 5 节锚定 `Compact` → 步内两级 `ContextOverflow` 抢救），随时 `/tree` 查看、`/checkout` 切分支、`/context` 审计窗口预算、`/prune` 裁剪旧输出、`/compact` 压缩历史。
- **模型无关，会话中无缝切换**：流式优先适配 OpenAI Chat（兼容 DeepSeek / vLLM 等，`prompt_cache_key` 路由）与 Anthropic Messages（原生 3 断点 Prompt Caching 与 Thinking 签名回放），支持会话中途 `/model` 原子切换模型并自动做幂等跨协议上下文转换。
- **纯 Rust 分层架构，按需取用**：全仓 10 个职责清晰的 Crate，全局 `#![forbid(unsafe_code)]`，解耦配置、策略、存储、引擎与传输层。你可以只装 CLI / Desktop，也可以按需引入 `rpi-ai` / `rpi-agent` / `rpi-session` / `rpi-harness` / `rpi-client` 构建自己的 Agent 产品。

---

## 三种正交运行形态

| 形态 | 典型命令 | 运行方式 | 适用场景 |
| --- | --- | --- | --- |
| **本机共享 Daemon（默认）** | `rpi` / `rpi resume` / `rpi daemon` | 自动复用或拉起 `unix://$RPI_HOME/run/rpi.sock` 后台服务（`0600` 权限），多终端与桌面端实时同步 | 日常多会话开发，退出客户端 **不中断** 后台 Run |
| **本地嵌入式（`--embedded`）** | `rpi --embedded` / `rpi run --embedded` | 单进程、零监听端口，进程内直调 `ServerCore` | CI 隔离、临时 `-c` 配置或 `--session-dir` 调试 |
| **远程常驻服务 + 瘦客户端** | `rpi serve` + `rpi attach` | HTTP REST + SSE（TCP 或 `unix://` Socket，支持 `Last-Event-ID` 断线重连） | 远程开发机、容器与多端接入 |
| **无头管道 & CI** | `git diff \| rpi run --json` | 单次执行，默认 `read-only` 沙箱与 Fail-Closed 审批，输出原生 `ServerEvent` NDJSON | 代码审查、自动化脚本、CI/CD 流水线 |

---

## 核心能力一览

### 交互体验（Fullscreen TUI）
- 基于 **Ratatui** 构建的高响应全屏终端界面，支持实时 Markdown 渲染、Thinking 思考块、单步 Token 用量统计与可折叠工具输出卡片。
- **安静的默认态（Exception-First）**：安全只读操作零打扰自动放行；仅在异常或高风险态显式告警；`Shift+Tab` 仅在安全档位（`Auto ↔ Read-only`）间切换，杜绝误触进入 `Full Access`。
- **任务运行中可控**：执行期间直接发送文本即可作为 `steer` 实时纠偏，或使用 `/follow-up` 排队后续指令、`/cancel` 协作取消。

### 工具、Skills 与开放协议
- **内置核心工具**：默认配备 `read` / `edit`（精确匹配 + Unified Diff）/ `write` / `bash`（独立进程组回收），按需启用基于 `rg` / `fd` 的 `grep` / `find` / `ls`。
- **层级规范与 Agent Skills**：自动按目录层级发现 `AGENTS.md` 及 `.agents/skills/*/SKILL.md`、`.rpi/skills/*/SKILL.md`，支持模型按需加载与服务端权威展开（`/skills`、`/skill`）。
- **原生 MCP 与 OpenAPI 3.1**：支持 stdio MCP Server 接入（含信任分级与工具黑白名单，Annotations 不越权）；控制面提供标准 HTTP REST + SSE 线协议，可离线一键导出完整 **OpenAPI 3.1** 规范，轻松对接 Web / Desktop / IDE 或多语言 SDK。

---

## 60 秒快速上手

> 环境要求：macOS / Linux，Rust **1.94.0+**（由 [rust-toolchain.toml](rust-toolchain.toml) 固定）；内置搜索工具按需依赖 `rg` 与 `fd`。

### 1. 安装 CLI

```sh
cargo install --path apps/rpi-cli --locked
```

### 2. 配置模型（统一 `config.toml`）

创建 `~/.rpi/config.toml`（可用 `RPI_HOME` 覆盖目录）：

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

> `api` 支持 `anthropic-messages` 与 `openai-chat`（兼容 OpenAI / DeepSeek / vLLM 等）。所有 `api_key`、`headers.*`、`server.token` 与 `mcp_servers.*.env.*` 均支持 `${ENV_VAR}` 展开并在日志与 API 视图中严格脱敏。项目目录可通过可选入 Git 的 `.rpi/config.toml`（未信任仓库整份跳过，仅含安全策略与会话偏好）覆盖行为；本机工作区 Trust 与审批持久化规则统一存于 `$RPI_HOME/workspaces.toml`，零仓库污染。

### 3. 开始使用

```sh
# 交互式全屏 TUI（默认接入本机共享 Daemon；加 `--embedded` 切单进程嵌入式）
rpi                                                # 新建会话
rpi resume                                         # 续接当前目录最近会话
rpi resume ses_... -m anthropic/claude-sonnet-4-5  # 恢复指定会话并切换模型
rpi --embedded -c ./dev.toml                       # 单进程嵌入式 + 显式配置覆盖

# 本机共享 Daemon 生命周期管理
rpi daemon status                                  # 查看本机 Daemon 状态、PID、协议版本与加载会话数
rpi daemon restart                                 # 重启本机 Daemon（修改 ~/.rpi/config.toml 后生效）
rpi daemon stop [--force] && rpi daemon logs -n 50

# 无头模式 & Unix 管道（默认 --mode read-only，fail-closed）
rpi run '总结当前仓库的核心架构'
git diff | rpi run '审查这次变更的潜在风险'
rpi run --json '运行测试并汇报'                      # 输出原生 ServerEvent NDJSON 流

# 常驻控制面 + 远程 / 本机挂载
rpi serve                                          # 默认监听 127.0.0.1:4096
rpi serve --listen unix:///tmp/rpi.sock            # Unix Socket（自动 0600 权限）
rpi attach                                         # 省略 URL 默认挂载本机 Daemon Socket
rpi attach http://127.0.0.1:4096                   # 挂载远程最近会话（无则新建；退出不中断后台 Run）
rpi attach unix:///tmp/rpi.sock ses_...            # 直接挂载远程指定会话

# 会话管理（默认存于 ~/.rpi/sessions；本地或 --attach 远程通用）
rpi session ls                                     # 当前项目会话（-g 跨项目，--all 含归档）
rpi session rename ses_... 'Auth refactor'
rpi session fork ses_... --title 'experiment'
rpi session archive ses_... && rpi session rm ses_...
```

### 4. 无需 API Key，即刻离线体验核心能力

即使尚未配置任何大模型密钥，也可以直接体验 `rpi` 的策略推演、控制面闭环与 OpenAPI 导出：

```sh
# 一次性审计已加载 config.toml、Trust、沙箱可用性与规则遮蔽冲突
cargo run -p rpi-cli -- doctor --trust

# 用 Shell AST 引擎离线模拟权限求值，查看完整 DecisionTrace
cargo run -p rpi-cli -- doctor check --cmd "git status && rm -rf /" --trust

# 离线导出完整 OpenAPI 3.1 规范
cargo run -p rpi-cli -- serve openapi --out openapi.json

# 离线运行工具循环 & Server + SDK 端到端闭环示例
cargo run -p rpi-agent --example tool_loop
cargo run -p rpi-server --example sdk_client
```

---

## 纵深安全与 OS 硬沙箱

`rpi` 借鉴主流 Agent Harness 的安全实践，收敛为清晰的 **3 档权限模式** 与 **4 层防御体系**：

| 权限模式（`--mode`） | OS 沙箱 | 行为契约 |
| --- | --- | --- |
| `read-only` | `read-only` 沙箱 | 仅放行工作区内安全只读工具与只读 Shell，拒绝一切写入与变更（`rpi run` 无头默认） |
| `auto`（默认） | `workspace-write` 沙箱 | 工作区内编辑与沙箱内安全命令低打扰放行；工作区外路径、敏感路径、非沙箱操作与未受信 MCP 触发审批 |
| `full-access` | 关闭沙箱 | 跳过审批，但**绝不越过**显式 `Deny`、强制 `Ask` 规则、扩展拦截或服务端 `PolicyCeiling` |

**不可妥协的安全不变量：**
1. **Deny 至上**：任意有效层级的 `Deny` 严格高于 `Ask > Allow`，`full-access` 亦无法绕过。
2. **Fail-Closed**：Shell 解析遇到歧义语法、或无交互审批通道（如 CI 无头执行）时一律拒绝，永不静默放行。
3. **Workspace Trust 门禁**：打开未信任仓库时直接整份忽略 `.rpi/config.toml`，防止恶意仓库通过配置文件提权或劫持命令。
4. **物理隔离兜底**：`workspace-write` / `read-only` 模式由 **macOS Seatbelt（`sandbox-exec`）** 或 **Linux `bwrap`** 实施内核级文件系统与网络隔离，并在 TUI 内支持 `/permissions` 实时审计与撤销临时授权。

> 完整方案见 [权限与审批体系设计](docs/permission-approval/README.md) 与 [rpi-policy](crates/rpi-policy/README.md)。

---

## 作为 Rust SDK 嵌入

所有前端都只依赖 `rpi-client` + `rpi-protocol`。使用远程 HTTP/SSE（或 Unix Socket）与本地进程内零网络直调（`Client::local`，开启 `embedded` feature）共享**完全一致**的接口：

```rust
use futures::StreamExt;
use rpi_client::Client;
use rpi_protocol::{CreateSessionRequest, Input, ServerEventPayload, StartRunRequest};

async fn run_agent() -> Result<(), Box<dyn std::error::Error>> {
    // 支持 "http://127.0.0.1:4096"、"https://..." 与 "unix:///tmp/rpi.sock"
    // 本地单进程嵌入只需替换为 Client::local(host.core().clone())
    let client = Client::connect("http://127.0.0.1:4096", std::env::var("RPI_SERVER_TOKEN").ok())?;

    let session = client.create_session(CreateSessionRequest::default()).await?;
    let mut events = client.subscribe_session(&session.id, None).await?;

    let run = client
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("Summarize this repository"),
                max_steps: None,
                options: None,
            },
            Some("idempotency-key-1"),
        )
        .await?;

    while let Some(frame) = events.next().await {
        if matches!(frame?.payload, ServerEventPayload::RunCompleted { .. }) {
            break;
        }
    }

    let settled = client.wait_run(&session.id, &run.id, 30_000).await?;
    println!("{}", settled.output_text.as_deref().unwrap_or(""));
    Ok(())
}
```

更多远程与零端口嵌入式用法见 [`crates/rpi-client`](crates/rpi-client/README.md)。

---

## 架构与工作区（10 Crates）

全仓统一遵循 **`Session (ses_*) → Run (run_*) → Step → Item (itm_*) / Artifact (art_*)`** 领域模型与 **`Approval (apr_*)`** 审批契约。依赖方向严格单向，配置与策略完全通过纯依赖注入（DI）进入引擎层：

```mermaid
flowchart LR
    CLI["apps/rpi-cli & rpi-desktop<br/>(TUI / Desktop / attach / run / serve / session / doctor)"] --> Client
    Other["Web / IDE / 多语言 SDK"] -->|HTTP REST + SSE| Server

    subgraph Transport["统一客户端与控制面"]
        Client["rpi-client<br/>(LocalClient / HttpClient / Daemon)"]
        Server["rpi-server<br/>(ServerCore + axum + OpenAPI 3.1)"]
        Client -->|embedded / HTTP / Unix| Server
    end

    subgraph Engine["执行引擎（零 TOML / 纯注入）"]
        Harness["rpi-harness<br/>(Runtime / 四层上下文治理 / Skills / MCP)"]
        Session["rpi-session<br/>(纯同步 Schema v4 / ArtifactStore / SessionStore)"]
        Agent["rpi-agent<br/>(Run → Step 状态机 / Hooks)"]
        AI["rpi-ai<br/>(OpenAI / Anthropic 流式适配 & CacheHints)"]
        Server --> Harness --> Agent --> AI
        Server --> Session
        Harness --> Session
    end

    Protocol["rpi-protocol (领域模型与线协议)"] -.-> Transport
    Protocol -.-> Engine
    Policy["rpi-policy (策略引擎 / Shell AST / OS 沙箱)"] -.-> Harness
    Config["rpi-config (HostConfig / ProjectConfig / workspaces.toml)"] -.-> CLI
```

| Crate | 分层 | 核心职责 | 文档 |
| --- | --- | --- | --- |
| `rpi-cli` | 前端 | 纯客户端命令行入口：`rpi`（全屏 TUI）、`resume`、`attach`、`run`、`serve`、`daemon`、`session`、`doctor` | [README](apps/rpi-cli/README.md) |
| `rpi-client` | SDK | 官方 Rust SDK：`RpiClient` trait、`HttpClient`（TCP / Unix / SSE 自动重连）、`LocalClient`（`embedded`）与本机 Daemon 引擎 | [README](crates/rpi-client/README.md) |
| `rpi-server` | 控制面 | 传输无关 `ServerCore`、`ServerHost` 生命周期装配、`axum` REST/SSE 服务与 OpenAPI 3.1 导出 | [README](crates/rpi-server/README.md) |
| `rpi-harness` | 运行时 | 多会话 `Runtime`、同源 `build_session_context` 与四层长上下文治理、审批屏障、内置工具、Skills 与 stdio MCP | [README](crates/rpi-harness/README.md) |
| `rpi-session` | 存储域 | 纯同步 Schema v4 目录存储（`events.jsonl`、`meta.json`、`ArtifactStore`）、不可变对话树与无锁 `SessionStore` | [README](crates/rpi-session/README.md) |
| `rpi-agent` | 核心循环 | 内存态 `Run → Step` 四阶段状态机、工具校验与批次汇合 Hooks、`steer`/`follow_up` 队列与提交屏障 | [README](crates/rpi-agent/README.md) |
| `rpi-ai` | 模型适配 | 流式优先 LLM SDK（OpenAI Chat / Anthropic Messages）、分段 `SystemBlock` + `CacheHints`、Thinking & Usage 归一化与幂等跨模型转换 | [README](crates/rpi-ai/README.md) |
| `rpi-protocol` | 横向契约 | 全仓共享领域模型、带前缀 ID、`SessionContextView`、`ServerEvent`、统一错误码与可选 `openapi` 派生（零运行时依赖） | [README](crates/rpi-protocol/README.md) |
| `rpi-policy` | 安全内核 | 零 UI / 零 TOML 纯内存策略内核：规则编译、Shell AST 与路径/`artifact://` 防绕过、OS 沙箱与脱敏诊断 | [README](crates/rpi-policy/README.md) |
| `rpi-config` | 配置组件 | 全仓唯一配置与状态组件：`RpiHome` 路径布局、宿主/项目双 Schema（含 `[context]`）、`${ENV_VAR}` 展开与 `workspaces.toml` 原子存储 | [README](crates/rpi-config/README.md) |

---

## 深度文档

- **[整体架构与统一领域模型](docs/architecture.md)**：四层领域模型、核心系统不变量、执行链路、持久化恢复与权限契约。
- **[控制面 API 与线协议规范](docs/api.md)**：完整 HTTP REST 端点、SSE 事件流、错误码、鉴权边界与 `config.toml` 配置参考。
- **[会话管理与 Schema v4 存储规范](docs/session-management/README.md)**：单会话目录布局、无锁 `SessionStore`、`ArtifactStore`、Draft 延迟物化与崩溃恢复细则。
- **[上下文引擎与四层长会话治理方案](docs/context-management/README.md)**：4 块缓存友好拼装、双源预算锚定、两阶段工具输出预算、缓存感知 `Prune`、`Split-Run` 锚定 `Compact` 与同源 `SessionContextView`。
- **[权限与审批体系方案](docs/permission-approval/README.md)**：行业横向调研、四层纵深防御设计、Shell AST 规则与 OS 沙箱细则。
- **[工程协作指南](AGENTS.md)**：依赖红线、领域词汇、代码风格与提交规范。

---

## 开发与校验

首次克隆后启用受版本控制的本地 Git Hooks（自动校验 Conventional Commits、防凭证泄漏与代码格式）：

```sh
git config core.hooksPath .githooks
```

运行与 CI 完全一致的全量验证门禁：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo test -p rpi-agent --example agent --locked
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
```

## 许可证

本项目基于 [MIT License](LICENSE) 开源。
