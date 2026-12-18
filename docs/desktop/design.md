# `rpi-desktop` 整体架构与交互设计

> **定位**：基于全仓 **Daemon-First 统一控制面**，Stage 1 构建**轻量多会话 Agent 控制台**；架构底座同步为 Stage 2+「代码浏览 + Git Diff + 内置浏览器 + Computer Use」预留不返工的扩展边界，Stage 1 保持**零空壳、零摆设**。  
> **分期执行计划**：见 [plan.md](./plan.md)。

---

## 1. 产品定位与设计准则

对标 **OpenAI Codex App（`codex-app-server-daemon`）、Claude Code / Desktop、OpenCode Desktop（`opencode serve`）**，确立四条核心准则：

1. **全端唯一控制面（Daemon-First）**：`rpi-desktop`、`rpi-cli` 及未来 IDE/Web 全部默认接入同一个本机 `rpi-server`（`unix://$RPI_HOME/run/rpi.sock`），零写锁冲突、跨端实时同步；UI 崩溃或关闭窗口不中断后台运行的 Agent 与 MCP 服务。单进程嵌入式仅在 CLI 显式指定 `--embedded` 时启用。
2. **轻量聚焦的多会话工作台**：以工作区（`cwd`）自动聚合分组，并行驱动多个会话，提供跨会话审批汇聚与 OS 原生通知，不做重型 IDE。
3. **Exception-First 静音原则**：默认安全态（`auto` + OS 沙箱正常）界面安静克制；仅在异常/高危态（`full_access`、`No sandbox`、`Repo config ignored`、`requires_action`、`423 session_locked`、Daemon 版本不匹配）显眼提示。
4. **极致瘦客户端红线**：`apps/rpi-desktop` 只消费 `rpi-client`（`HttpClient` + `daemon`）+ `rpi-protocol`（及路径/设置工具 `rpi-config`），**严禁链接** `rpi-server`、`rpi-harness`、`rpi-agent`、`rpi-ai`。

---

## 2. 底座就绪度（基于当前 `RpiHome` 与双 Schema 架构）

现有 9 个 Crate 已提供桌面端所需的全部底层原语：

- **统一路径布局（`rpi-config::RpiHome`）**：集中管理 `$RPI_HOME/config.toml`、`workspaces.toml`、`sessions/`、`run/{rpi.sock, daemon.lock, daemon.pid, daemon.log}`、`desktop.json`、`AGENTS.md`、`skills/`，内置 `is_same_config_dir` 防止 `$HOME` 目录配置重入。
- **宿主 / 项目配置双 Schema**：`HostConfig` 启动 100% 与 `cwd` 无关（`rpi serve` 原生即宿主页模式）；`<cwd>/.rpi/config.toml`（`ProjectConfigFile`）与 `$RPI_HOME/workspaces.toml`（`WorkspaceStore`，存 Trust 与持久化审批规则、零仓库污染）均由 `ServerCore` 按会话 `cwd` 动态解析生效。
- **全局会话与完整生命周期**：`$RPI_HOME/sessions/` 持久化（Unix `0o700`/`0o600`）、自动标题派生、离线 `PATCH`（重命名/归档）、锁校验 `DELETE`、`(mtime, len)` 摘要缓存与坏文件隔离。
- **控制面线协议**：HTTP REST + 全局/单会话 SSE + Unix Domain Socket（`0600`）+ OpenAPI 3.1 + 3 档权限/沙箱（`read_only` / `auto` / `full_access`）+ 对话树（`tree` / `checkout` / `fork`）+ 运行中 `steer` / `follow_up`。

---

## 3. 总体架构

### 3.1 拓扑与依赖边界

```mermaid
flowchart TB
    subgraph Clients["纯客户端层（共用 rpi-client::daemon + HttpClient）"]
        Desktop["apps/rpi-desktop (Tauri v2 + React/TS)<br/>仅依赖 rpi-client + rpi-protocol + rpi-config"]
        CLI["apps/rpi-cli<br/>默认 Daemon-First · 显式 --embedded · rpi daemon 管理生命周期"]
        Future["未来扩展：IDE 插件 / Web UI"]
    end

    subgraph ControlPlane["全机唯一控制面：rpi serve"]
        Socket["本机端点：unix://$RPI_HOME/run/rpi.sock (0600)<br/>远程端点：https://host:4096 (Bearer Token)"]
        Server["rpi-server (ServerHost + ServerCore + WorkspaceConfig)"]
        Engine["rpi-harness → rpi-agent → rpi-ai + rpi-policy"]
    end

    Home["$RPI_HOME/<br/>config.toml · workspaces.toml · sessions/*.jsonl<br/>run/{rpi.sock, daemon.lock, daemon.pid, daemon.log} · desktop.json"]

    Desktop -->|HttpClient (Unix/TCP)| Socket
    CLI -->|HttpClient (Unix/TCP)| Socket
    Future -->|HTTP/SSE| Socket
    Socket --> Server --> Engine
    Server <--> Home
```

### 3.2 技术栈与工程隔离

| 层级 | 选型 | 理由 |
| --- | --- | --- |
| **桌面宿主（Rust）** | **Tauri v2** (`apps/rpi-desktop/src-tauri`) | 轻量原生壳、Sidecar 托管、OS Keychain、托盘与通知；**原生支持 Multiwebview（子 WebView）与系统权限 API**，承接 Stage 3/4 内置浏览器与 Computer Use；不链接后端引擎 crate，增量编译极快。 |
| **UI 层** | **React 19 + TypeScript + Tailwind CSS v4 + Zustand** | Markdown / 代码高亮 / 虚拟滚动 / 对话树与后续 Diff 查看器生态成熟。 |
| **协议类型** | **`rpi serve openapi` → `openapi-typescript`** | 从 `rpi-protocol` 单一真相源自动生成 `schema.d.ts`，杜绝手写 DTO 漂移。 |

**Cargo 工程隔离**：`apps/rpi-desktop/src-tauri` 保持独立 `Cargo.toml`（相对路径依赖 `../../../crates/rpi-client`、`rpi-protocol`、`rpi-config`，不加入根目录 `[workspace].members`），避免主仓库 `cargo test --workspace` 与 CI 受 WebView / Node 工具链阻断；桌面端单独维护 CI 门禁。

---

## 4. 共享 Daemon 引擎与 `rpi-cli` 统一改造

### 4.1 `rpi-client::daemon`（纯注入 Attach-or-Spawn 引擎）

在 `crates/rpi-client` 新增 `daemon` 模块，**严格不读环境变量、不依赖 `rpi-config`**，全部路径由调用方从 `RpiHome` 注入。`rpi-cli`（传入 `std::env::current_exe()`）与 `rpi-desktop`（传入内置 `rpi` Sidecar 路径）调用完全同一套实现：

```rust
pub struct DaemonSpec {
    pub binary: PathBuf,              // `rpi` 可执行文件路径
    pub socket: PathBuf,              // RpiHome::daemon_socket()
    pub lock: PathBuf,                // RpiHome::daemon_lock()
    pub pid: PathBuf,                 // RpiHome::daemon_pid()
    pub log: PathBuf,                 // RpiHome::daemon_log()
    pub idle_unload_seconds: Option<u64>, // 默认 600s
    pub allow_full_access: bool,      // 本机 Unix Socket 默认 true
}
```

**`connect_or_spawn(spec)` 执行状态机**：
1. **无锁快路径**：探测 `unix://<socket>`（`GET /readyz`，超时 500ms）→ 200 OK 时拉取 `GET /v1/info` 校验协议主版本 → 兼容则直接返回 `Client`（~2ms）。
2. **排他启动锁**：确保 `run/` 目录存在（Unix `0o700`），以 Rust 1.94 标准库 `std::fs::File::lock()` 独占锁定 `daemon.lock`，防止 CLI 与桌面端并发双起。
3. **二次探活**：获锁后再次探测 `/readyz`（可能已被并行进程拉起）。
4. **后台拉起（Detached）**：启动独立会话进程组（Unix `setsid` / 忽略 `SIGHUP`），stderr 重定向至 `run/daemon.log`：
   ```sh
   <rpi> serve \
     --listen unix://<socket> \
     --allow-full-access \
     --idle-unload-seconds 600 \
     --pid-file <pid>
   ```
5. **就绪等待与错误诊断**：短退避轮询 `/readyz`（20ms → 100ms，上限 5s），同步 `try_wait()` 检测子进程是否提前退出；若提前退出，截取 `daemon.log` 尾部错误行（如未配置 `config.toml`、缺失 `${ENV_VAR}`）返回清晰诊断。
6. **版本不兼容处理**：若探活到旧协议主版本的 Daemon，返回结构化 `DaemonError::VersionMismatch { running, expected }`：CLI 提示 `rpi daemon restart`；Desktop 顶栏弹出横幅提供一键重启。

**同时提供配套辅助函数**：
- `daemon_status(spec) -> DaemonStatus`（运行态、PID、Socket、版本、协议版本、已加载会话数）
- `stop_daemon(spec, force: bool) -> StopDaemonOutcome`（非 `force` 时通过 `GET /v1/sessions?scope=loaded` 检查活跃 Run；无冲突时向 PID 发送 `SIGTERM` 并等待 Socket 与 PID 文件清理）

### 4.2 `rpi-cli` Daemon-First 规范

| 命令 / 参数组合 | 行为 |
| --- | --- |
| `rpi` / `rpi resume` / `rpi run` / `rpi session ...` | **默认 Daemon-First**：`RpiHome::discover()` → `connect_or_spawn`，接入 `unix://$RPI_HOME/run/rpi.sock` |
| 上述命令 + `--embedded` | **显式单进程嵌入式**：启动进程内 `ServerHost` + `LocalClient`（适用于 CI 隔离、临时配置调试） |
| 未带 `--embedded` 却传 `-c/--config` 或 `--session-dir` | **Fail-Closed 拒绝**：明确报错要求显式 `--embedded`（或 `rpi daemon restart`），绝不静默忽略或暗中回退 |
| `--attach <URL>` / `RPI_SERVER` | 显式连指定端点（与 `--embedded` 互斥） |
| `rpi attach [URL] [SESSION_ID]` | 省略 `URL` 时默认附着 `unix://$RPI_HOME/run/rpi.sock` |
| `rpi serve [--pid-file <PATH>]` | 前台服务；新增 `--pid-file`（启动写入 JSON/TOML PID+版本元数据，优雅退出自动删除） |
| `rpi daemon {status\|start\|stop\|restart\|logs}` | 本机 Daemon 生命周期管理：`status`、`start`（幂等预热）、`stop [--force]`、`restart [--force]`、`logs [-n 50]` |

---

## 5. Stage 1 桌面端核心设计（轻量多会话 Agent 控制台）

### 5.1 前后端桥接：`RpiTransport` 抽象

- **Rust Host**：内部本机（`unix://`）与远程（`https://`，Bearer Token 存 OS Keychain）**100% 共用 `rpi_client::Client` (`HttpClient`)**，零分支差异。
- **前端 `RpiTransport`**：前端业务代码只依赖极薄 TS 接口 `RpiTransport`（方法一一映射 `RpiClient` + `subscribeEvents`），不直接依赖 `@tauri-apps/api`。
  - Stage 1 实现 `TauriIpcTransport`（Tauri Command 请求 + Tauri Channel 推送 `ServerEvent`），密钥与 Unix Socket 严格隔离在 Rust 侧。
  - 未来若扩展纯浏览器 Web UI，只需新增一个 `HttpSseTransport` 实现即可复用全部 UI。

### 5.2 状态同步与加载策略（严守双游标不变量）

- **单条全局流驱动全应用**：连接建立后订阅全局 `subscribe_events(None)`：
  - 实时更新左侧栏所有会话的状态（`idle` / `busy` / `requires_action` / `faulted`）与首条消息自动派生的 `title`（`session.updated`）。
  - 维护跨会话 **Pending Approvals 队列**，后台会话进入 `requires_action` 或 `run.completed` 时触发 OS 原生通知（点击直达）。
- **只读浏览 + 延迟加载（Browse Lock-Free，Act Lazy-Open）**：
  - 点击未加载的历史会话（`loaded: false`）只调 `GET /v1/sessions/{id}`、`items`、`tree`（不占 Daemon 内存与 MCP）；离线重命名/归档走 `PATCH`，分叉走 `fork`。
  - 仅在发送消息、切模型、改权限、执行 `compact` / `checkout` 时调用 `POST /.../open`。
  - 若遇独立 `rpi --embedded` 进程占用同一 `.jsonl` 返回 `423 session_locked`，顶栏平滑提示只读模式。
- **高频流式性能与收敛**：
  - `item.delta` 经前端 30ms rAF 缓冲合帧批量提交 Zustand Store，配合 `@tanstack/react-virtual` 虚拟滚动。
  - 按 `eventSeq` 去重；收到 `stream.resync_required` 或断线重连后全量拉取 `session + items + approvals` 收敛。
- **纯 UI 态存储**：仅将手动固定的空工作区路径、侧边栏折叠态、远程连接别名与窗口几何写入 `RpiHome::desktop_state_file()`（`$RPI_HOME/desktop.json`），绝不混入 `config.toml` 或 `workspaces.toml`。

### 5.3 三段式可插拔工作台

- **左栏（Workspaces & Sessions）**
  - 顶部：全局快捷面板（`Cmd/Ctrl+K` 搜索/切会话）+ 「+ 添加工作区」（系统目录选择器）。
  - 工作区自动发现 = `GET /v1/sessions` 历史 `cwd` 自动聚合 ∪ `desktop.json` 手动固定目录；每组支持一键「+ 新建会话」。
  - 完整会话生命周期操作：内联重命名（`PATCH`）、Fork、归档/恢复（`PATCH`）、卸载释放（`close`，仅 loaded）、永久删除（`DELETE`，运行中二次确认 `force=true`）。
  - 底部：待审批聚合角标（无待审批时隐藏；有待审批时常驻高亮计数，点击滑出全局审批抽屉）。
- **中栏（主舞台：对话流 + Composer）**
  - **顶栏**：连接胶囊（`Local Daemon` / 远程 Profile，点击查看状态/重启/切换连接）、会话标题（可编辑）、`cwd`、右侧 Surface 开关；异常横幅（仅在 `repoPolicy` 未信任被忽略、`423` 只读或 Daemon 版本不匹配时显示）。
  - **结构化时间线（`Run → Step → Item`）**：
    - `user_message`（文本 + 多模态图片缩略图）
    - `reasoning`（流式折叠思考块）
    - `assistant_message`（`commentary` 柔和灰字过程说明；`final` 完整 Markdown + 代码高亮与复制）
    - `tool_call`（紧凑单行摘要：工具名 + 关键参数 + 状态图标；点击展开完整输入、流式 `tool_output_delta` 与 `edit` 轻量 Diff）
    - `compaction`（上下文压缩分割线 + 折叠摘要）
  - **审批卡片（Inline 置底）**：展示 `kind`、来源（Builtin / MCP）、命令/路径、`RiskLevelDto`、命中规则与 `expiresAt` 倒计时；按 `allowedDecisions` 渲染 4 决策按钮（`Allow Once` / `Allow for Session`（展示精确 `sessionScope`）/ `Deny`（可附原因）/ `Cancel Run`），支持持久化规则落盘到 `$RPI_HOME/workspaces.toml`（零仓库污染）。
  - **Composer 输入区**：
    - 支持图片粘贴/拖拽（`ContentPart::Image`）、`/` 触发 Skill 补全（调用 `POST /.../skills/{name}/expand`）。
    - **底栏（Exception-First）**：模型 & 思考等级（空闲 `PATCH`）；3 档权限切换（`auto` 静音柔和、`read_only` 蓝标、`full_access` 或 `No sandbox` 橙红警示；`Shift+Tab` 仅在 `auto ↔ read_only` 间切换，防误触 `full_access`）。
    - **运行态切换**：活跃 Run 期间切换为 `Steer`（步边界纠偏）/ `Follow-up`（排队追加）/ `Cancel`。
- **右栏（可折叠 Surface，默认收起）**
  - Stage 1 仅注册 2 个真实模块：
    - **Inspector**：3 档权限与沙箱实态、Session Grants 列表与一键撤销、生效资源（`AGENTS.md` / Skills / Tools）、分步 `Usage` 统计与一键 `Compact`。
    - **Tree**：可视化 `SessionTreeView`，支持节点预览、空闲 `Checkout` 切分支与任意节点 `Fork`。

### 5.4 窗口与系统托盘生命周期

- 关闭窗口默认隐藏到系统托盘，持续接收全局 SSE 并推送 OS 原生通知。
- 完全退出桌面端时，默认**不强杀本机 Daemon**（后台 Run 与 CLI 会话完全不受影响）；设置中可选「退出时自动停止闲置本机 Daemon」。

---

## 6. Stage 2+ 演进底座（无空壳、零返工）

1. **Workspace Surface 注册表**：右栏已抽象为可调宽度的多 Tab Surface：
   - **Stage 2（代码浏览 + Git Diff）**：挂入 `Files` + `Git Diff`（点击对话中 `tool_call` 修改的文件路径直接滑出 Diff；在 `rpi-server` 补充受 `allowed_roots` 保护的只读工作区文件/Git 端点，保证本地/远程一致；Composer 增加 `@file` 补全）。
   - **Stage 3（内置浏览器）**：挂入 `Browser`，利用 Tauri v2 原生 **Child Webview** 贴合右栏容器坐标，无 `iframe` 跨域限制，人类可随时点击接管登录/双因素/验证码。
   - **Stage 4（Computer Use）**：挂入 `Computer`，提供实时桌面画面流、GUI 操作坐标叠加与全局紧急急停快捷键（Kill Switch）。
2. **执行归 `rpi-server`，观测与接管归桌面端**：未来浏览器自动化（Playwright/CDP）与 Computer Use 工具全部作为 Tool / MCP / Extension 注册在 `rpi-harness` + `rpi-policy` 下，共享 3 档权限与审批流；桌面端只负责画面呈现、审批与人机接管。
3. **前向兼容 `ItemRendererRegistry`**：依托 `rpi-protocol` 的 `#[non_exhaustive]` 与 `Item::custom` / `ContentPart::custom`，未来截图与 GUI 动作卡片直接作为标准 `Item` 渲染。
