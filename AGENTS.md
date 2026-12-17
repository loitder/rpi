# rpi Agent Guide

`rpi` 是用 Rust（1.94 / Edition 2024）构建的轻量、可扩展 Coding Agent 引擎与统一控制面服务。本文是全仓常驻工程指南；深入设计与线协议以 `docs/` 为唯一真相源。

## 1. 工作区结构与分层红线（9 Crates）

```text
apps/rpi-cli          纯客户端入口（TUI / resume / attach / run / serve / session / doctor）
  └─ crates/rpi-client   官方 Rust SDK 与双传输抽象（LocalClient / HttpClient）
       └─ crates/rpi-server    唯一控制面宿主（ServerHost / ServerCore / bootstrap / axum HTTP+SSE）
            └─ crates/rpi-harness  多会话 Runtime、JSONL v3 持久化、SessionStore、Skills/MCP/内置工具
                 └─ crates/rpi-agent    内存态 Run → Step 四阶段循环、工具调度、Hooks、队列、提交屏障
                      └─ crates/rpi-ai       OpenAI Chat / Anthropic Messages 流式适配与跨模型转换

横向共享：
- crates/rpi-protocol  全仓领域模型、带前缀 ID、ServerEvent、错误与可选 OpenAPI 派生（零运行时/HTTP 依赖）
- crates/rpi-policy    纯内存权限策略、路径/Shell AST 规范化、OS 沙箱与脱敏诊断内核（零 UI / 零 TOML 依赖）
- crates/rpi-config    唯一配置组件：3 层 config.toml 发现/解析/合并、${ENV_VAR} 展开、脱敏视图、规则写回与 Trust 存储
```

**依赖红线**：
- `apps/rpi-cli` 及所有前端**只能**通过 `rpi-client` + `rpi-protocol` 访问控制面（本地宿主装配仅经 `rpi-server::bootstrap`，配置加载与离线诊断经 `rpi-config`），**禁止**直连 `rpi-harness`、`rpi-agent`、`rpi-ai`。
- **纯注入边界**：全仓只有 `rpi-config` 读写配置文件与环境变量（`$RPI_HOME` / `$RPI_CONFIG` / `${ENV_VAR}`）；`rpi-policy`、`rpi-harness`、`rpi-server` 均不依赖 `toml`、不自动解析配置文件，完全靠注入。
- `rpi-protocol` 保持零运行时与 HTTP 框架依赖；`rpi-policy` 保持零 UI 与零 TOML 依赖。

## 2. 统一领域模型与词汇

全仓代码、JSONL 日志、OpenAPI 3.1、SDK 与文档严格共用同一套概念与带前缀 ID：

- **`Session (ses_*)` → `Run (run_*)` → `Step (1-based stepIndex)` → `Item (itm_*)`**：
  - `Session`：长期对话容器与唯一真相源日志（区分 Persisted / Loaded / Subscribed）。
  - `Run`：一次用户输入触发的异步任务（含 1..N 个 `Step`，有独立 `maxSteps`、取消与审批挂起）。
  - `Step`：一次「模型推理（含步内瞬态重试）→ 工具批次」迭代。
  - `Item`：`user_message` / `assistant_message` / `reasoning` / `tool_call` / `compaction` / `custom`。
- **`Approval (apr_*)` & 3 档权限模型**：
  - 全仓统一且仅保留 3 个权限模式：`read_only` / `auto`（默认，联动 OS 沙箱 `workspace-write`） / `full_access`（显式 `Deny` 仍不可绕过）。
  - 规则优先级严格为 **`Deny > Ask > Allow`**；无交互通道时所有 `Ask` 一律 **Fail-Closed 拒绝**（无头模式不伪装成额外权限档位）。
- **`ServerEvent`**：顶层平铺 `type` / `eventId` / `timestamp` / `sessionId` / `eventSeq` / `recordSeq`，同时用于 SSE、`LocalClient` 与 `rpi run --json`。
- **禁用旧概念**：不使用二义性的 `Turn`、不对外暴露裸 `u64` ID、不恢复已移除的 `PromptTemplate` / `REPL` / `rpi expose` 或历史权限模式别名。

## 3. 核心系统不变量

1. **日志即单一真相源**：消息、步骤统计、审批请求/裁决与 Run 结算必须先经 Session Owner 落盘确认（`sync_data`），再推进依赖该事实的副作用；流式 delta 永不作为持久化依据。
2. **只读查询无锁解耦**：`SessionStore` 列举、查询、分页与 `fork` 绝不抢占 `.jsonl` 写锁、不触发尾部修复、不启动 Session Owner。
3. **双游标隔离**：`recordSeq`（持久化提交序号）≠ `eventSeq`（单次加载内存广播序号）。
4. **严格任务边界**：同一 Session 同时最多一个活跃 Run；忙时新的提交严格返回 `409 session_busy`，绝不隐式转为 `steer`。
5. **双 Transport 语义等价**：`LocalClient`、TCP `HttpClient` 与 Unix Socket `HttpClient` 必须产出一致的领域状态、错误码与事件流。
6. **慢消费者不阻塞执行**：展示与 SSE 使用有界队列，慢连接触发 `stream.resync_required` 全量重同步。
7. **安全底线**：`unsafe_code = "forbid"`；凭证支持 `${ENV_VAR}` 展开并在日志与 API 中严格脱敏。

## 4. 核心工程铁律

- **零历史包袱**：项目处于主动演进期，追求最干净、清爽、真实生效的实现；不留向后兼容 alias、死代码、空壳抽象或摆设模块。
- **对齐行业标准**：设计新子系统前先调研主流 Harness（Codex / Claude Code / OpenCode / Pi / Rig / ACP / MCP），对齐概念与交互标准，但剥离其历史包袱。
- **先设计后编码**：当用户要求调研或出方案时，只产出设计与 Plan，**未经明确批准禁止直接改代码**。
- **Commit 规范**：严格遵守 Conventional Commits：`<type>(<scope>)[!]: <subject>`（如 `refactor(permissions)!: ...`、`feat(cli): ...`）。允许 `type`：`feat` / `fix` / `refactor` / `docs` / `test` / `chore` / `ci` / `perf` / `build` / `style`。
- **提交前脱敏**：严禁提交真实 API Key、Token、私钥或本地私有文件（`agent.local.json`、`rpi.json`、`.env*`、`.rpi/config.local.toml`、`.rpi/policy.local.toml`、`.rpi/sessions/`）。

## 5. 开发门禁与 Git Hooks

首次拉取仓库后启用受版本控制的本地 Git Hooks：

```sh
git config core.hooksPath .githooks
```

与 `.github/workflows/rust.yml` 一致的全量校验门禁：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo test -p rpi-agent --example agent --locked
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
```

## 6. 真相源文档与按需 Skill

- 架构与核心接口：`docs/architecture.md`
- 控制面 API 与线协议：`docs/api.md`
- 权限与审批体系：`docs/permission-approval/README.md`
- Rust 代码风格与 API 约定：`.agents/skills/rpi-rust-style/SKILL.md`（写/改/审 Rust 代码时加载）
- 设计、多阶段协同、TUI 交互与提交清单：`.agents/skills/rpi-workflow/SKILL.md`（架构设计、重构、TUI 调整、文档收敛与提交时加载）
