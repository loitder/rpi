# Phase 6：TUI 权限与审批核心交互体验升级

## 1. 背景与目标

Phases 1–5 完成了策略内核、审批 Broker、OS 沙箱、Hooks/MCP/SDK 与 Guardian/Audit 后端能力；本阶段对标 Claude Code、OpenAI Codex CLI (`codex-rs`)、Gemini CLI 与 OpenCode，在不破坏现有 `rpi-protocol` 契约的前提下重构 `apps/rpi-cli` 的 TUI 权限与审批核心交互。

## 2. 交付内容

### 2.1 常驻状态感知与 `Shift+Tab` 模式热切换
- 状态栏（`apps/rpi-cli/src/tui/view.rs`）常驻渲染彩色权限模式胶囊（`Plan` / `Default` / `Accept Edits` / `Auto` / `Dont Ask` / `Bypass`）、`workspace_trust` / `sandbox_mode` 标识以及活跃 `session_grants` 数量，窄屏自适应压缩。
- `Shift+Tab`（`KeyCode::BackTab`）在安全模式间热切换（`Default → Accept Edits → Plan → Auto → Default`），自动跳过受 Managed 锁定的 `Auto`，且绝不将 `Bypass` / `AutoApprove` 纳入循环。
- 模式变更与 Grant 变更改用底部轻量瞬态提示（Toast），移除 `Approval {id} resolved.` 对对话流的污染。

### 2.2 高信噪比审批卡片、内联纠偏与防误触
- 风险等级（`Low` / `Medium` / `High` / `Critical`）联动卡片边框色与风险芯片；显著呈现 `SandboxEscalation` / `WorkspaceTrust` 横幅及策略拦截 `reason`（含 `rule_id`）。
- 选项文案动态渲染 `ApprovalScope` 精确范围（命令前缀、路径、目录、参数）与落盘目标（`.rpi/policy.local.toml`）。
- 主列表精简至最多 4 项，第 4 项支持选中后直接打字进入内联纠偏（Inline Type-to-Steer）；任意选项支持按 `Tab` 附带说明；`DenyAlways` 通过 `x` + `Enter` 二次确认防误触。
- 修正 `Esc` 为温和拒绝本次调用（`Deny`），`Ctrl+C` 为终止整个 Run（`CancelRun`）。
- 引入 Typing Guard：输入框 800ms 内刚有打字活动时，新到达的审批进入 600ms 防误触保护态，屏蔽误按 `1–4` / `Enter`（方向键显式接管焦点或到期自动解锁）。
- 审阅期间支持按鼠标所在区域分发滚轮（上方滚对话流、下方滚审批预览），并支持 `Shift+PgUp/PgDn` 与 `Alt+↑/↓` 键盘滚动对话上下文。

### 2.3 Unified Diff 与全屏审阅
- 新增 `apps/rpi-cli/src/tui/diff.rs`：零外部依赖行级 Unified Diff 渲染器（带前后上下文、双行号、`+N -M` 统计与大文件降级），覆盖 `edit` 与 `write`（自动对比本地已有文件或展示新建预览）。
- 支持 `f` / `Ctrl+A` 切换全屏审阅视图（`↑/↓`/`j/k`/`PgUp/PgDn`/`g/G` 滚动 + 滚动条 + 底部快速决策），`Ctrl+O` 保留为原始协议 JSON 调试视图。

### 2.4 交互式 `/permissions` 管理台
- 新增 `apps/rpi-cli/src/tui/permissions.rs`：居中 4 Tab 弹窗（`Mode & Sandbox` / `Grants` / `Rules` / `Activity`），支持方向键热切模式（遵循 Managed 锁控）、`d` / `Backspace` 一键撤销单条 Grant、`C` 清空 Grants、`/` 原地过滤生效规则以及倒序查看最近决策轨迹。

### 2.5 多审批队列、跨会话角标与失焦提醒
- 并发多个待审批请求时支持 `←/→` 切换审阅；顶部 Session Tab 对存在待审批的后台会话展示醒目黄色 `⚠N` 角标。
- `apps/rpi-cli/src/tui/terminal.rs` 启用 `EnableFocusChange` / `DisableFocusChange`（含 panic/正常退出 PTY 恢复测试）；新增 `apps/rpi-cli/src/tui/notify.rs`，在终端失焦收到新审批时自动按环境发射 OSC 9 桌面通知或降级 BEL（支持 `RPI_TUI_NOTIFY=auto|osc9|bel|off`，严格剥离控制字符防止终端序列注入）。

## 3. 验证项
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test -p rpi-cli`（含 PTY 焦点报告恢复、Typing Guard、Unified Diff、`/permissions` 4 Tab、多队列切换与 OSC 9 防注入测试）
