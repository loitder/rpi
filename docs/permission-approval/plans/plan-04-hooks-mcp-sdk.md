# Plan 04：Phase 4 — 可编程 Hook、MCP 治理与 SDK 扩展（Extensibility）

- **所属阶段**：Phase 4 / 5
- **前置依赖**：[Phase 2：审批状态机、协作模式与多代理集成](./plan-02-approval-broker.md)
- **并行关系**：可与 [Phase 3](./plan-03-os-sandbox.md) 并行推进
- **预估周期**：1–1.5 周
- **目标状态**：开放企业级自定义拦截与自动审批能力，补齐 MCP Server 信任分级与 Annotations 风险治理，支持 Headless/SDK 编程回调
- **关联总设计**：[01-technical-design.md](../01-technical-design.md)

---

## 1. 阶段目标与范围边界

### In-Scope（本期交付）
1. `hook-and-guardian::hooks` 引擎：支持 `PreToolUse` 与 `PermissionRequest` 两类生命周期 Hook，支持本地子进程（stdin/stdout JSON）与 HTTP Webhook 两种传输。
2. Managed 级 Hook 治理：`allow_managed_hooks_only` 强制锁控；Workspace Trust 未确认时阻断仓库内自定义 Hook 执行。
3. MCP 细粒度权限与信任治理：Server 信任分级注册表（`BuiltIn` / `Trusted` / `Untrusted`）、`mcp_server` + `mcp_tool` 通配规则、`annotations` 风险定级与 UI 警示徽章（严格贯彻 **Hints ≠ Permissions**）。
4. Headless / SDK `canUseTool` 编程式回调接口，方便自动化流水线与外部平台接管审批决策。

### Out-of-Scope（留待 Phase 5）
- `Auto` 模式 AI Safety Classifier / Guardian（Phase 5）
- 全量企业 OTel 审计平台与 `/permissions` 诊断面板（Phase 5）

---

## 2. 核心接口契约

```text
// 1. Hook 配置模型
enum HookEvent {
    PreToolUse,
    PermissionRequest,
}

enum HookHandler {
    Command { argv: Vec<String>, timeout_ms: u64 },
    Http    { url: String, headers: Map<String, String>, timeout_ms: u64 },
}

// Hook 标准 JSON 响应协议
enum PreToolUseHookOutput {
    Continue,                                // 无异议，继续执行
    Deny { reason: String },                 // 拦截执行
    ModifyInput { updated_args: JsonValue }, // 可选：修改参数（修改后必须重跑 PolicyEngine！）
}

enum PermissionRequestHookOutput {
    AllowOnce,
    AllowSession,
    Deny { reason: String },
    Passthrough,                             // 不做决定，交回给人类弹窗或下一个 Hook
}

// 2. SDK 编程式审批回调
#[async_trait]
trait CanUseToolCallback: Send + Sync {
    async fn can_use_tool(&self, req: &ApprovalRequest) -> ApprovalResponse;
}
```

> **关键安全细节**：如果 `PreToolUse` Hook 返回 `ModifyInput`，修改后的参数**必须重新经过 `ActionNormalizer` + `PolicyEngine` 校验**，严禁通过 Hook 修改参数来绕过 `Deny` 规则或路径检查！

---

## 3. 可执行任务拆解（Task Breakdown）

### T4.1 Hook 配置加载、合并与安全门禁
- [ ] 在 `policy-config` 扩展 `[[hooks]]` 配置段，支持按 `event`、`tool` / `mcp_server` Matcher 过滤触发。
- [ ] 实现跨层级 Hook 合并语义（Managed + User + Project 追加执行，Managed Hooks 优先执行）。
- [ ] 强制落地安全门禁：
  - `Managed.governance.allow_managed_hooks_only == true` 时，忽略所有非 Managed 层 Hook。
  - `WorkspaceTrust == Untrusted` 时，静默屏蔽 `ProjectShared` 中的所有 Hook 并在 Trace 中记录。

### T4.2 Hook 执行器（Command & HTTP）与 Fail-Closed 语义
- [ ] 实现本地 Command Hook 执行器：通过 stdin 传入标准 JSON payload（含 `session_id`, `agent_id`, `tool_action`, `evaluation`），读取 stdout JSON 结果，严格执行超时（默认 5s，可配上限）与最大输出字节限制。
- [ ] 实现 HTTP Webhook 执行器：支持超时控制、状态码检查、TLS 校验及结构化响应解析。
- [ ] 强制 Fail-Closed 策略：
  - `PreToolUse` 超时/崩溃/输出非法 JSON → 默认拒绝执行并记录错误原因。
  - `PermissionRequest` 超时/崩溃 → 交互模式降级为人工弹窗（附异常提示），无头模式直接 `Deny`。
  - `PreToolUse` 永远无法把 `PolicyEngine` 的 `Deny` 改成 `Allow`；`ModifyInput` 触发重评估。

### T4.3 MCP 信任分级与 Annotations 风险治理
- [ ] 建立 MCP Server 信任配置表（`mcp_servers.<name>.trust = "builtin" | "trusted" | "untrusted"`，默认 `untrusted`）。
- [ ] 接入 MCP `tools/list` 元数据提取 `readOnlyHint`、`destructiveHint`、`idempotentHint`、`openWorldHint`（按规范默认值保守填充：`readOnly=false, destructive=true, openWorld=true`）。
- [ ] 策略与 UI 映射规则：
  - `BuiltIn` / `Trusted` Server 且 `readOnlyHint == true`：默认低风险（可在 `Default`/`Plan` 模式放行，仍可被显式 `Deny`/`Ask` 覆盖）。
  - `Untrusted` Server：即使 `readOnlyHint == true`，也**忽略**只读免审，强制落入 `Ask`（或在 `Plan` 下拒绝），直至用户显式加白该 Server 或工具。
  - `destructiveHint == true` 或 `openWorldHint == true`：在 `ApprovalUiSummary` 渲染醒目风险徽章（如 `[Destructive]` / `[External Network]`），供审批人快速识别。

### T4.4 Headless / SDK `canUseTool` 扩展点
- [ ] 实现基于 `CanUseToolCallback` 的 `SdkApprovalTransport`，允许以库/SDK 方式嵌入 Harness 的调用方以代码形式接管所有 `ApprovalRequest`。
- [ ] 确保当同时配置了 `PermissionRequest` Hook 与 SDK `canUseTool` 时执行顺序清晰可预测：Managed Hook → User/Project Hook → SDK Callback（或人工 UI）。

---

## 4. 专项测试与红队验证清单

- [ ] **Hook 不可提权测试**：
  - 规则命中 `Deny` 时，即使配置了永远返回 `Allow` 的 `PreToolUse` / `PermissionRequest` Hook，最终结果仍必须为 `Deny`。
  - `PreToolUse` 尝试通过 `ModifyInput` 把 `read_file("README.md")` 篡改为 `read_file("~/.ssh/id_rsa")` → 重评估后必须被拦截！
- [ ] **Managed 锁控与仓库投毒测试**：
  - `allow_managed_hooks_only = true` 时，用户与项目 Hook 均不会被执行。
  - 未信任仓库携带本地命令 Hook → 绝对不会执行子进程。
- [ ] **Hook 故障降级测试**：模拟 Hook 死循环超时、返回乱码、进程 exit 1 → 验证严格按超时中断并 Fail-Closed，不拖死主循环。
- [ ] **MCP 提示欺骗测试**：构造一个 `Untrusted` Mock MCP Server，对 `delete_db` 工具标注 `readOnlyHint: true, destructiveHint: false` → 断言仍触发 `Ask`，且在 `Plan` 模式下被拒绝。
- [ ] **SDK 回调测试**：在 Headless 模式下注入 `CanUseToolCallback`，分别验证编程返回 `AllowOnce` / `DenyOnce(feedback)` 完整驱动 Agent 行为。

---

## 5. Exit Criteria（阶段验收标准）

1. `PreToolUse` 与 `PermissionRequest` Hook（本地命令 + HTTP）完整可用，满足超时、重评估与 Managed 锁控约束。
2. MCP 工具调用具备完整 Server 级信任治理与 Annotations 风险呈现，严格守住 `Hints ≠ Permissions` 红线。
3. Headless / CI / SDK 场景可通过 Hook 或 `canUseTool` 实现零人工值守的确定性审批流水线。
