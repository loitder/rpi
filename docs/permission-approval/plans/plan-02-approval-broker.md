# Plan 02：Phase 2 — 审批状态机、协作模式与多代理集成（HITL Core）

- **所属阶段**：Phase 2 / 5
- **前置依赖**：[Phase 1：策略内核与安全规范化层](./plan-01-policy-engine.md)
- **预估周期**：1–2 周
- **目标状态**：端到端人机审批闭环可用，支持并行工具调用不重复弹窗、规则安全沉淀、Subagent 权限收紧与无头 Fail-Closed
- **关联总设计**：[01-technical-design.md](../01-technical-design.md)

---

## 1. 阶段目标与范围边界

### In-Scope（本期交付）
1. `ApprovalBroker` 核心编排器：并发审批队列、队首 Just-in-Time 重求值、Session 内存白名单、`policy.local.toml` 原子持久化。
2. 审批交互抽象协议 `ApprovalTransport`（解耦内核与前端），同步交付默认 TUI/CLI 交互实现与 **ACP (`session/request_permission`)** 协议适配器。
3. `RuleSuggester`：为常见安全子命令/目录自动提炼“记住规则”草案，内置高危命令禁止宽泛持久化黑名单。
4. `DenyWithFeedback` 闭环：允许用户在拒绝时附带纠偏指令回传给 Agent Loop。
5. 运行时 `PermissionMode` 管理与热切换（`Plan` / `Default` / `AcceptEdits` / `DontAsk` / `BypassPermissions`），受 Managed 锁控约束。
6. Workspace Trust 首次交互确认流与本地信任记录存储。
7. Subagent 权限单调递减继承（`intersect`）、前台子代理审批路由、后台子代理强制 `DontAsk` 与 Headless 模式 Fail-Closed 行为。

### Out-of-Scope（留待后续 Phase）
- OS 级内核沙箱与 Sandbox Expansion（Phase 3）
- 外部脚本/HTTP Hook 与 MCP 深度信任分级（Phase 4）
- `Auto` 模式的 AI 分类器调用（Phase 5，本期 `Auto` 若被选中可暂降级为 `Default` 或明确标记未启用）

---

## 2. 核心接口契约

```text
// 1. 与 UI / IDE / ACP 解耦的审批通道抽象
#[async_trait]
trait ApprovalTransport: Send + Sync {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalResponse, TransportError>;
}

// 2. 审批经纪人（Agent Loop 唯一入口）
struct ToolGuard {
    config: Arc<RwLock<PolicySnapshot>>,
    session_store: Arc<RwLock<SessionRuleStore>>,
    broker: Arc<ApprovalBroker>,
}

impl ToolGuard {
    /// Agent Loop 在每次执行工具前调用
    async fn authorize(&self, call: &ToolCallContext) -> AuthorizeOutcome;
}

enum AuthorizeOutcome {
    Proceed { trace: DecisionTrace },
    Rejected { reason: String, user_feedback: Option<String>, trace: DecisionTrace },
}

// 3. Subagent 权限派生
struct SubagentPolicyScope {
    parent_mode: PermissionMode,
    effective_mode: PermissionMode,       // stricter(parent, requested)
    extra_denies: Vec<CompiledRule>,
    is_background: bool,                  // true 时强制 DontAsk
}
```

---

## 3. 可执行任务拆解（Task Breakdown）

### T2.1 `ApprovalBroker` 并发队列与队首重求值
- [ ] 实现基于异步通道/互斥队列的串行审批调度器，确保多条并发 Tool Call 或多子代理同时触发 `Ask` 时有序展示、绝不竞争终端输入。
- [ ] 实现 **Just-in-Time Re-evaluation**：每个排队请求到达队首时，先使用最新 `PolicySnapshot + SessionRuleStore` 重跑 `PolicyEngine::evaluate`；若已变为 `Allow` 或 `Deny` 直接放行/拒绝，不再弹窗。
- [ ] 支持审批等待被用户取消（`Ctrl+C` / Session Abort）时优雅释放队列并返回取消错误。

### T2.2 `SessionRuleStore` 与 `policy.local.toml` 原子持久化
- [ ] 实现会话级内存规则表（`AllowSession`），仅绑定当前 `session_id`，会话销毁即释放，并支持按规则 ID 实时撤销。
- [ ] 实现 `AllowAlways` / `DenyAlways` 原子写入 `.<harness>/policy.local.toml`（或 `~/.<harness>/policy.toml`）：采用写临时文件 + `fsync` + `rename` 防并发损坏，写入后热重载 `PolicySnapshot` 并保留用户手工注释或格式清晰。
- [ ] 确保 `.local` 文件写入前检测并提示加入 `.gitignore`（或默认忽略路径）。

### T2.3 安全规则提炼器（`RuleSuggester`）
- [ ] 实现多级命令安全前缀提取器（针对 `git`/`cargo`/`npm`/`pnpm`/`go`/`pytest`/`make`/`gh` 等常见 CLI 提取安全子命令前缀）。
- [ ] 实现高危/通用解释器黑名单（`sh`, `bash`, `python*`, `node`, `ruby`, `perl`, `rm`, `chmod`, `chown`, `sudo`, `dd`, `curl`, `wget`, `ssh`, `docker`, `kubectl` 等）：命中黑名单时裁剪掉宽泛 `AllowAlways(prefix)` 选项，仅保留 `AllowOnce` 或全参数精确匹配。
- [ ] 实现文件写入建议：提供“本会话允许写入当前目录”或“切换至 `AcceptEdits`”选项。

### T2.4 审批交互协议、TUI 渲染与 ACP 适配器
- [ ] 定义完整 `ApprovalRequest` / `ApprovalResponse` / `ApprovalUiSummary` 协议类型（包含命令高亮、文件 Diff 预览摘要、风险等级、命中的规则与原因、来源 Agent 标识）。
- [ ] 实现 TUI/CLI 默认交互渲染器，支持快捷键：
  - `AllowOnce` / `AllowSession` / `AllowAlways` / `DenyOnce`（支持输入纠偏反馈文本）/ `DenyAlways`。
- [ ] 实现 **ACP 协议适配器**：将 `ApprovalRequest` 映射为 `session/request_permission`，将 `allow_once` / `allow_always` / `reject_once` / `reject_always` 准确映射回 `ApprovalResponse`。
- [ ] 实现 `HeadlessTransport`：无交互终端或 CI 环境下默认 Fail-Closed 直接返回 `DenyOnce`（附明确无头提示），为 Phase 4 SDK 回调留好注入点。

### T2.5 Agent Loop 接入、`DenyWithFeedback` 与模式热切换
- [ ] 在 Agent 工具调度主循环接入 `ToolGuard::authorize`，所有工具（文件、Shell、网络、MCP）无一例外走统一守卫入口。
- [ ] 规范 `ToolError::UserRejected` 回传格式，将 `user_feedback` 清晰注入模型上下文，避免模型盲目重试同一被拒调用。
- [ ] 实现会话内 `PermissionMode` 切换与 Managed 锁控拦截（如 `disable_bypass_mode = true` 时拒绝切换到 `BypassPermissions`）。
- [ ] 实现 **Workspace Trust 首次确认弹窗**：检测到未信任仓库且存在 `ProjectShared` 配置时，在会话初始化阶段展示仓库内含有的 `allow`/配置摘要，由用户决定信任（持久化至用户级信任清单）或保持受限。

### T2.6 Subagent 权限单调递减与后台任务治理
- [ ] 实现 `derive_subagent_policy(parent, child_profile)`：强制模式单调递减、规则只增 `deny` 不减 `deny`、剥离不允许的工具集。
- [ ] 前台 Subagent 共享父会话 `ApprovalBroker`，弹窗清晰标注 `[Subagent: <role>]`。
- [ ] 后台 Subagent 自动注入 `is_background = true`（强制 `DontAsk`），遇到未预先授权的工具调用立即拒绝并返回结构化提示，绝不阻塞后台协程。

---

## 4. 专项测试与验收用例

- [ ] **并发重求值测试**：同时并发提交 5 个 `cargo test -p mod_1..5` 的 `Ask` 请求；模拟第 1 个返回 `AllowSession(cargo test)`，断言 `ApprovalTransport::request_approval` 仅被调用 **1 次**，其余 4 个自动放行。
- [ ] **高危命令持久化防护测试**：对 `rm -rf ./tmp`、`python3 -c "..."`、`curl https://...` 生成的 `ApprovalRequest`，断言 `allowed_options` 中不包含宽泛前缀的 `AllowAlways`。
- [ ] **反馈闭环测试**：用户拒绝并输入 `"use ripgrep instead"`，断言回传给模型的 Tool Result 准确包含该反馈且目标工具未被执行。
- [ ] **Subagent 防提权测试**：父会话为 `Default` / `Plan`，子代理配置请求 `BypassPermissions` 或 `AcceptEdits`，断言被强制压回父级权限；后台子代理触发 `Ask` 在 50ms 内返回 `Rejected` 不挂起。
- [ ] **持久化回归测试**：点击 `AllowAlways` 后重建 `PolicySnapshot`（模拟重启进程），同一动作直接命中 `ProjectLocal` 规则返回 `Allow`。
- [ ] **ACP 契约测试**：验证 4 种 ACP 决策结果严格遵守“拒绝后绝不执行”的协议约束。

---

## 5. Exit Criteria（阶段验收标准）

1. Agent 主循环所有内置工具全部统一经过 `ToolGuard::authorize`，零绕过路径。
2. 交互式 TUI、ACP 协议与 Headless 三种模式均能端到端跑通。
3. 并发队列、会话白名单、本地规则持久化、Workspace Trust、Subagent 单调收紧与后台 Fail-Closed 全部通过自动化集成测试。
