# `rpi-desktop` 分阶段执行计划（Stage 1）

> **对应架构设计**：[design.md](./design.md)  
> **执行原则**：按 Phase 顺序推进，每个 Phase 具备明确改动范围、独立验收标准与全量回归门禁；**Phase 0 独立收敛提交后再进入前端工程**。

---

## 阶段总览

| Phase | 主题 | 涉及模块 | 前置依赖 | 状态 |
| --- | --- | --- | --- | --- |
| **Phase 0** | Daemon-First 基础设施与 `rpi-cli` 统一改造 | `crates/rpi-client`、`apps/rpi-cli`、`docs/` | 无 | `[x]` 已完成 |
| **Phase 1** | `apps/rpi-desktop` 骨架与单会话对话/审批闭环（MVP） | `apps/rpi-desktop/` | Phase 0 | `[x]` 已完成 |
| **Phase 2** | 多工作区控制台、全生命周期管理与托盘/通知 | `apps/rpi-desktop/` | Phase 1 | `[x]` 已完成 |
| **Phase 3** | 差异化能力（Inspector、对话树、Skills、多模态） | `apps/rpi-desktop/` | Phase 2 | `[x]` 已完成 |
| **Phase 4** | 多连接 Profile、可视化设置页与分发打包 | `apps/rpi-desktop/` | Phase 3 | `[x]` 已完成 |

---

## Phase 0：Daemon-First 控制面基础设施（`rpi-client::daemon` + `rpi-cli`）

### 目标
建立 CLI 与 Desktop 共用的本机 Daemon（`unix://$RPI_HOME/run/rpi.sock`）Attach-or-Spawn 引擎，将 `rpi-cli` 默认运行模式切换为 Daemon-First（嵌入式显式 `--embedded`），补齐 `rpi daemon` 生命周期管理命令。

### 改动范围
> `crates/rpi-config` 已具备 `RpiHome`（`run/rpi.sock`、`daemon.{lock,pid,log}`、`desktop.json`）与 `HostConfig`，**无需改动**。

1. **`crates/rpi-client`**
   - 新增 `src/daemon.rs`（导出 `DaemonSpec`、`DaemonStatus`、`DaemonError`、`StopDaemonOutcome`、`connect_or_spawn`、`daemon_status`、`stop_daemon`）：
     - 无锁 `/readyz` 快路径探测 + `/v1/info` 协议版本校验（不匹配返回结构化 `VersionMismatch`）；
     - 创建 `run/`（Unix `0o700`）并使用 Rust 1.94 标准库 `File::lock()` 独占 `daemon.lock` 防并发双起 + 获锁二次探活；
     - 拉起 detached 后台 `rpi serve --listen unix://<socket> --allow-full-access --idle-unload-seconds <N> --pid-file <pid>`，stderr 重定向至 `daemon.log`；
     - 短退避轮询 `/readyz`（上限 5s）+ `try_wait()` 检测早退并回传 `daemon.log` 尾部错误；
     - `stop_daemon` 检查活跃 Run（非 `force` 拒绝）并发送 `SIGTERM` 等待 Socket/PID 清理。
   - 新增单元与集成测试（基于 `tempfile` 独立目录，覆盖首次拉起、二次复用、并发多客户端防双起、异常早退日志提取、优雅停止与强停）。

2. **`apps/rpi-cli`**
   - `src/args.rs`：
     - `LocalHostArgs` 新增 `--embedded`；移除 `-c/--config` 上隐式与 Daemon 冲突的歧义逻辑；
     - `TargetArgs` 确保 `--embedded` 与 `--attach` 互斥；
     - `AttachArgs::target` 改为可选（缺省默认 `RpiHome::daemon_socket_endpoint()`）；
     - `ServeArgs` 新增 `--pid-file <PATH>`；
     - 新增 `SubCommand::Daemon(DaemonArgs)`（`status` / `start` / `stop [--force]` / `restart [--force]` / `logs [-n 50]`）。
   - `src/serve.rs`：支持 `--pid-file`（写入 PID + 版本 JSON，使用 `Drop` 守卫在退出时清理）。
   - `src/connect.rs`：
     - 默认路径走 `RpiHome::discover()` → `rpi_client::daemon::connect_or_spawn`；
     - 显式 `--embedded` 走进程内 `ServerHost` + `LocalClient`；
     - 未传 `--embedded` 却传 `-c/--config` 或 `--session-dir` 时 Fail-Closed 返回明确 `CliError::invalid_arg`。
   - 新增 `src/daemon_cmd.rs` 实现 `rpi daemon` 全部子命令。
   - 更新 `tests/cli.rs` 覆盖 Daemon-First 默认路径、显式 `--embedded`、参数 Fail-Closed 校验与 `rpi daemon` 全流程。

3. **文档同步**
   - 更新 `docs/architecture.md`、`docs/api.md`、`README.md`、`apps/rpi-cli/README.md`、`crates/rpi-client/README.md`。

### 验收标准
- 直接执行 `rpi` / `rpi run` / `rpi session ls` 自动拉起并复用 `$RPI_HOME/run/rpi.sock`；并发启动多个 CLI 不产生重复 Daemon。
- `rpi --embedded` 不拉起 Daemon、完全进程内运行；未带 `--embedded` 传 `-c` 或 `--session-dir` 立即报错。
- `rpi daemon status / start / stop / restart / logs` 行为正确且有活跃 Run 保护。
- 全量门禁通过：
  ```sh
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
  cargo test --workspace --all-features --locked
  cargo test -p rpi-agent --example agent --locked
  RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
  ```

---

## Phase 1：`apps/rpi-desktop` 骨架与单会话完整闭环（MVP）

### 目标
搭建纯瘦客户端桌面工程，接入同一本机 Daemon，跑通单会话「浏览 → 延迟加载 → 流式对话/工具块 → 权限审批 → 运行控制」端到端闭环。

### 改动范围
1. **工程骨架（`apps/rpi-desktop/`）**
   - 前端：`ui/`（Vite + React 19 + TypeScript + Tailwind CSS v4 + Zustand + `@tanstack/react-virtual`）。
   - Tauri 宿主：`src-tauri/`（独立 `Cargo.toml`，仅依赖 `rpi-client`、`rpi-protocol`、`rpi-config`、`tauri` 等，零 `rpi-server`/`harness` 依赖）。
   - 协议代码生成脚本：`scripts/gen-protocol.sh`（调用 `rpi serve openapi` → `openapi-typescript` 输出 `ui/src/protocol/schema.d.ts`）。
2. **Rust Host 桥接层**
   - 启动时通过 `RpiHome::discover()` + `rpi_client::daemon::connect_or_spawn` 接入本机 Daemon（开发期支持指向 `target/debug/rpi` 或 `PATH` 中的 `rpi`）。
   - 暴露核心 Tauri Commands（映射 `RpiClient` 全部会话/Run/审批/模型方法）与 `ServerEvent` Channel 订阅桥接。
3. **前端传输与状态引擎**
   - `RpiTransport` 接口 + `TauriIpcTransport` 实现。
   - Zustand Store：Session Slice、双游标（`eventSeq`/`recordSeq`）去重、`item.delta` 30ms rAF 合帧缓冲、`stream.resync_required` 自动重同步。
   - 实现「点开历史会话只读加载 → 发起写操作时延迟 `open`」与 `423 session_locked` 只读降级横幅。
4. **核心对话与审批 UI**
   - `ItemRendererRegistry` + 虚拟滚动时间线：`user_message`、`reasoning`（折叠流式思考）、`assistant_message`（`commentary`/`final` Markdown + 语法高亮）、紧凑折叠 `tool_call`（流式输出 + `edit` 轻量 unified diff）、`compaction`。
   - Inline 审批卡片（风险等级、工具来源、命令/路径、倒计时、按 `allowedDecisions` 渲染 4 决策按钮）。
   - Composer：文本提交（带 `Idempotency-Key`）、运行中切换 `Steer` / `Follow-up` / `Cancel`、空闲切模型与思考等级。

### 验收标准
- 启动桌面端自动复用/拉起 `$RPI_HOME/run/rpi.sock`，列出已有会话与模型。
- 选定一个工作区跑通多步工具调用与审批闭环；同时在终端运行 `rpi resume <ses_id>` 接入同一会话，两边实时同步流式输出与审批结果。
- 桌面端 Rust 侧 `cargo clippy` / `cargo test` 与前端 `tsc --noEmit` / `build` 全部通过。

---

## Phase 2：多工作区控制台、全生命周期管理与托盘通知

### 目标
升级为真正的多工作区并发控制台，补齐完整会话生命周期、全局审批中心、静音安全体验与托盘/通知能力。

### 改动范围
1. **左栏工作区与会话导航**
   - 自动按 `GET /v1/sessions` 的 `cwd` 聚合成工作区分组，合并 `$RPI_HOME/desktop.json` 中手动固定的空工作区（原生目录选择器）。
   - `Cmd/Ctrl+K` 全局命令面板（快速搜索/切换会话、新建会话）。
   - 完整会话生命周期操作：自动标题实时同步、内联重命名（离线/在线 `PATCH`）、Fork、归档/恢复、手动卸载写锁（`close`）、永久删除（`DELETE` 含运行中 `force` 二次确认）。
2. **多会话并发与原生通知**
   - 单条全局 `subscribe_events(None)` 驱动左侧栏全部会话状态徽章（`busy` / `requires_action` / `faulted`）。
   - 全局待审批角标 + 滑出式审批抽屉（跨会话集中处理审批）。
   - 后台会话需要审批或 Run 完成时发送 OS 原生通知（点击聚焦窗口并直达目标会话）。
   - 系统托盘（关闭主窗口隐藏到托盘，托盘菜单展示活跃会话/待审批计数与退出选项；退出默认不强杀 Daemon）。
3. **Exception-First 安全交互**
   - 底栏 3 档权限切换器（`auto` 柔和静音、`read_only` 蓝标、`full_access` / `No sandbox` 醒目橙红警示；`Shift+Tab` 仅在 `auto ↔ read_only` 间切换防误触）。
   - 未信任仓库且存在 `.rpi/config.toml` 时显示轻量 Trust 横幅（`Trust` / `Trust Parent` / `Keep Ignored`），无 `.rpi/config.toml` 目录零弹窗。

### 验收标准
- 同时在 2 个不同工作区并发跑 2 个会话无状态串扰；后台会话触发审批时弹出系统通知、侧边栏高亮且点击直达。
- 关闭桌面窗口后，后台 Run 在 `rpi-server` 中继续执行直至完成。

---

## Phase 3：差异化能力（Inspector、对话树、Skills 与多模态）

### 目标
建立右侧可插拔 Surface 框架，将 `rpi` 引擎独有的对话树、权限诊断、资源自省、Skills 与多模态输入完整呈现到桌面端。

### 改动范围
1. **右侧可折叠 Surface 注册表（默认收起）**
   - **Inspector Tab**：当前会话 3 档权限与沙箱诊断、生效规则来源、Session Grants 列表与一键撤销、生效资源（`AGENTS.md` / Skills / Tools）、按 `StepSummary` 拆解的 Token Usage 与一键 `Compact`。
   - **Tree Tab**：可视化 `SessionTreeView`，支持节点内容预览、空闲 `Checkout` 切分支与任意节点 `Fork`。
2. **Composer 增强**
   - 图片粘贴 / 拖拽上传（`ContentPart::Image` + 缩略图预览与移除，遵循模型 `image_input` 能力提示）。
   - `/` 触发工作区 & 全局 Skill 自动补全，选中提交调用 `POST /.../skills/{name}/expand`。

### 验收标准
- 任意历史节点执行 `Checkout` 与 `Fork` 后时间线和树指针收敛一致。
- 粘贴截图在支持视觉的模型中正常推理；`/` Skill 正确展开执行。

---

## Phase 4：多连接管理、设置页与分发打包

### 目标
打通本机 Daemon 与远程 `rpi serve` 多环境无缝切换，提供基础可视化配置与独立安装包分发。

### 改动范围
1. **连接 Profile 管理**
   - 支持切换：本机默认 Daemon（含状态弹窗、日志查看与一键重启）、自定义 `unix://`、远程 `https://` `rpi serve`。
   - 远程 Bearer Token 存入 OS Keychain（macOS Keychain / Linux Secret Service），不落明文文件。
2. **设置页（复用 `rpi-config::HostConfig`）**
   - 读取脱敏视图展示与编辑 `$RPI_HOME/config.toml`（Provider / 模型列表 / 默认权限与沙箱 / Daemon 空闲卸载时间）。
   - 保存后自动检测变更并提示一键触发本机 Daemon 重启生效。
3. **打包分发**
   - 配置 Tauri `externalBin` Sidecar 内置打包 `rpi` 二进制。
   - 应用图标、Bundle 标识与 macOS `.app` / `.dmg` 构建脚本（兼容 Linux / Windows 配置结构）。

### 验收标准
- 本机 Daemon 与远程 `rpi serve` 切换后全部核心流程（会话、流式、审批、对话树）语义完全一致。
- 产出的 macOS 应用包在无预先运行 `rpi serve` 的环境下双击启动即可自动拉起内置 Sidecar 并正常工作。
