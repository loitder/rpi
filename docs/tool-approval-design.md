# 工具权限与审批设计

工具调用由模型提出，执行权完全归属于宿主。实现分为三层：`rpi-harness::permissions` 负责规则求值与资源解析，Session Owner 负责权威持久化与审批屏障，`rpi-server`（`PolicyCeiling` + `/v1/approvals`）与 `rpi-cli`（TUI / REPL）负责对外策略上限与交互应答。**审批机制与 OS 沙箱正交，不提供文件系统/进程隔离。**

## 1. 策略模型与求值顺序

`WorkspaceOptions.permissions`、`agent.local.json` 与 HTTP `PermissionsConfigDto` 共享同一语义：

```json
{
  "permissions": {
    "mode": "ask",
    "rules": [
      {
        "id": "deny-env",
        "tool": { "kind": "any" },
        "resource": { "kind": "path", "path": ".env" },
        "effect": "deny"
      },
      {
        "id": "allow-git-status",
        "tool": { "kind": "builtin", "name": "bash" },
        "resource": { "kind": "command", "command": "git status --short" },
        "effect": "allow"
      }
    ]
  }
}
```

- **默认策略**：自动允许工作区（`cwd`）内的内置只读工具（`read` / `grep` / `find` / `ls`）；编辑、写入、`bash`、工作区外路径、扩展、MCP 与动态工具默认需要审批。
- **模式（`mode`）**：
  - `ask`（默认）：走显式启用的审批通道；无审批通道或超时一律 **fail-closed 拒绝**。
  - `never`：直接拒绝未命中的调用（显式 `allow`、默认工作区读取与已有会话授权仍生效）。
  - `auto_approve`（CLI 参数 `--approval auto-approve`）：自动放行默认 `ask`，**绝不越过**显式 `deny`、强制 `ask` 规则或扩展拦截。
- **求值优先级（与规则书写顺序无关）**：扩展 `before_tool_call` 拦截 → 显式规则（`deny > ask > allow`）→ 内存会话授权（grant）→ 默认策略与 `mode`。
- **服务端策略上限（`PolicyCeiling`）**：在 `rpi-server` 中，客户端传入的 `permissions` 只能收紧，不能放宽；若服务端未开启 `allow_auto_approve`，客户端请求 `auto_approve` 返回 `403 policy_ceiling_exceeded`；服务端 `deny` 与强制 `ask` 规则始终保留。

## 2. 审批契约与授权范围

审批单使用 `rpi_protocol::ApprovalRequest`（ID 为 `apr_*`），携带 `sessionId`、`runId`、`stepIndex`、`itemId`、`callId`、`kind`（`command_execution` / `file_change` / `file_read` / `mcp_tool` / `tool_execution`）、`origin`、`arguments`、`cwd`、`targetPath`、`reason`、`ruleId`、`sessionScope`、`allowedDecisions`、`status`、`createdAt`、`expiresAt`。

- **四种决策（`ApprovalDecision`）**：
  - `allow_once`：仅授权本次不可变调用（绑定原工具注册身份、完整参数、cwd 与解析目标）。
  - `allow_session`：在当前 Session Owner 内存内复用精确 `sessionScope`（文件工具限精确路径/搜索根，bash 限完整命令字符串，MCP/未知工具限完整参数对象）。**命中强制 `ask` 规则或无 `sessionScope` 时，`allowedDecisions` 自动排除 `allow_session`**，强行提交返回 `422 invalid_approval_decision`。
  - `deny`：拒绝本次调用并把可选 `reason` 作为工具错误交回模型调整。
  - `cancel_run`：协作取消整个所属 Run。
- **身份与路径防伪**：
  - 通过 `RegisteredTool::same_registration` 比对底层实现身份，同名替换不会继承内置身份或旧 grant；MCP 来源来自私有连接元数据，不信任工具名或注释。
  - 文件路径按 `cwd` 解析符号链接后再求值并在执行前复核，防止符号链接穿越。

## 3. 异步屏障、多端并发与持久审计（Schema v3）

```text
提交 assistant → Core 校验 → 扩展 before_tool_call → Owner 策略求值
  ├─ Allow → 落盘 PermissionDecided → 创建一次性 permit
  ├─ Deny  → 落盘 PermissionDecided → 返回工具拒绝
  └─ Ask   → 落盘 ApprovalRequested → Session/Run 进入 requires_action → 广播 approval.requested
             → 任意授权端应答 → 落盘 PermissionDecided → 广播 approval.resolved → 创建 permit/grant
→ Core 提交 ToolStarted（携带 authorization_seq 校验）→ 落盘确认 → 执行工具
```

- **不阻塞控制面**：等待审批期间查询、取消、关闭均保持响应；决策不可篡改参数或扩大 `sessionScope`。
- **多端幂等与冲突**：`rpi-server` 通过 `ApprovalIndex` 提供扁平接口 `POST /v1/approvals/{approvalId}/reply`；任一授权端应答后广播 `approval.resolved`；重复提交相同决策幂等返回 `200`，冲突决策返回 `409 approval_conflict`。
- **断连、超时与恢复**：单个 SSE 断开不撤销审批或取消 Run，由 `approvalTimeoutMs` 兜底（超时按拒绝结算）；JSONL Schema v3 同步记录 `ApprovalRequested` 与 `PermissionDecided`，重启恢复时未决审批一律标记 `expired`、不恢复内存 grant、不重放工具。
- **客户端形态**：
  - **TUI / REPL**：默认启用交互审批（支持编号选择、拒绝反馈及 `/approvals`、`/approve <apr_id> <decision> [reason]`）。
  - **print / `--json` / 管道 / 未配置通道的嵌入式 SDK**：无审批通道，待审调用直接 fail-closed 拒绝。
