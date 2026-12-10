# 工具权限审批

工具调用由模型提出，Harness 决定是否执行。实现分为三部分：`permissions/` 求值策略并识别工具与资源；Session owner 持有 pending、会话 grants 与一次性执行 permits；SDK/CLI 展示快照并应答。OS 执行隔离不在本阶段范围内。

## 默认与配置

默认允许工作区内实际内置 `read / grep / find / ls` 的读取。内置编辑、bash、工作区外路径、MCP、扩展和 hook 新注册的工具默认需要审批。`BuiltinTool::read_only()` 仍只是工具选择，不构成沙箱。

`WorkspaceOptions.permissions` 与 CLI `agent.local.json` 的 `permissions` 配置共享如下结构：

```json
{
  "permissions": {
    "mode": "ask",
    "rules": [
      {
        "id": "deny-private-file",
        "tool": {"kind": "any"},
        "resource": {"kind": "path", "path": ".env"},
        "effect": "deny"
      },
      {
        "id": "allow-status",
        "tool": {"kind": "builtin", "name": "bash"},
        "resource": {"kind": "command", "command": "git status --short"},
        "effect": "allow"
      }
    ]
  }
}
```

此例路径规则约束已知内置文件工具；bash 与未知工具没有可验证的文件访问清单，所以不会匹配路径规则。允许 shell 执行意味着允许该命令的实际宿主能力。

模式：

- `ask`：使用显式启用的审批通道；没有通道就拒绝。
- `never`：拒绝仍需询问的调用。适用的 allow 规则、工作区读取和已有会话授权仍有效。
- `auto-approve`：显式允许默认 Ask；不能越过 deny、显式 ask 或扩展拦截。

CLI `--approval ask|never|auto-approve` 覆盖文件中的 mode。规则在同一 Session 内不可热更新；规则 ID 必须非空且唯一。工具选择器支持 `any`、`builtin {name}`、`extension {extension,name}`、`mcp {server,tool}`、`dynamic {name}`。资源条件可省略，或使用 `workspace`、`external`、`path {path}`、`command {command}`。

顺序为：扩展 Block → 显式规则（deny > ask > allow）→ 会话 grant → 默认策略/模式。规则条件取交集，与配置顺序无关。显式 ask 必须每次确认，不提供 session 决策。路径和命令都不支持 glob、前缀或正则。

## 审批范围和注册身份

- `once` 绑定原始 entry/call、最终完整参数、实际工具注册、cwd 与解析目标。
- 文件工具 `session` 仅允许同一工具的同一精确文件/搜索根，不扩大到目录或其他工具；后续内容、页码等参数可以变化。
- bash `session` 匹配完整命令字符串与 cwd；复合命令不会拆出安全前缀。
- MCP/未知工具 `session` 匹配完整参数，JSON 对象键顺序不影响匹配。
- grant 仅存在于当前 owner 内存，跨该 Session 的 Run/分支有效，进程恢复或关闭后不继承。

`RegisteredTool::same_registration` 比较共享实现身份。替换成同名同 schema 的新实现不会继承内置身份或旧 grant。MCP 来源从私有元数据读取，包含 server、原始 tool 名和连接身份，不信任名称前缀或 annotations。

内置路径按 Session cwd 解析符号链接，新文件解析最近存在的父目录；`..` 在符号链接解析后处理。无法可靠解析时不自动放行。执行前再次解析目标，变化则拒绝启动。最终检查与 OS 实际访问之间仍可能存在竞态，本机制不提供 OS 文件系统/网络隔离。

## 异步协议与执行屏障

```text
提交 assistant → Core 注册/schema 校验 → 扩展 before_tool_call
→ RunPort::authorize → owner 求值
  Allow：提交 PermissionDecided，创建一次性 permit
  Deny：提交 PermissionDecided，返回 Block
  Ask：提交 ApprovalRequested，登记 waiter，发布 pending 快照，返回事件循环
      → respond_approval → 提交 PermissionDecided → 创建 permit/grant → 解除等待
→ Core 提交 ToolStarted → owner 核对调用、注册、目标、取消状态与 permit
→ 提交包含 authorization_seq 的 ToolStarted → 确认 → 实际执行
```

审批等待不会占住 owner；查询、steering、取消、应答、关闭继续可用。pending 快照是客户端恢复依据，广播仅通知。`AwaitingApproval` 优先级低于 Faulted/Cancelling/Closed。

SDK：设置 `SessionOptions.approval.channel = ApprovalChannel::Handle` 后，订阅 `SessionHandle::watch()`，读取 `pending_approvals`，再调用 `respond_approval(ApprovalResponse)`。默认通道 Disabled，避免无 UI 嵌入时永久等待。默认无限等，可通过 `ApprovalOptions.timeout` 设置正数时限。宿主负责在外部客户端断连时取消 Run。

响应仅包含 request ID、`once / session / deny / cancel` 和可选 reason，不能修改调用参数或扩大 scope。相同请求相同响应幂等；冲突、过期、未知及跨会话响应返回类型化错误。拒绝仅影响当前调用，取消停止整个 Run。

REPL 展示动作、实际内容与编号选项，数字回答只作用于已显示的当前请求；其他普通输入仍是 steering。保留 `/approvals`、`/approve ID once|session|deny|cancel [reason]`。

TUI 使用聊天底部的审批卡片，保留会话头、聊天上下文和未发送草稿。主视图展示实际 shell 命令、write 文件内容或 edit 的红删绿增替换片段；未知工具展示完整参数。编号选项默认选中单次允许，方向键选择、Enter 确认，数字直接选择。会话授权明确标注同一工具的精确路径、完整命令或完整参数，强制 ask 时隐藏该项。`e` 输入拒绝反馈；Esc 关闭反馈输入，选项界面的 Esc 取消整个运行。原始请求、策略原因、来源和完整 scope 放在 `Ctrl+O` 详情中。翻页和滚轮滚动预览，方向键不承担滚动职责；Tab 切换会话。提交期间阻止重复应答，按键重复事件不能批准新请求；不可读的小窗口禁止批准。

交互参考 [Claude Code 官方审批截图与权限文档](https://code.claude.com/docs/en/permissions)：采用动作预览、默认 Yes、编号选择和可选反馈的结构；rpi 会话授权仍遵循现有的精确范围，不引入持久命令规则或自动模式切换。

print、JSON、管道输入不建立审批通道，不等待客户端输入；Ask 作为工具拒绝返回。JSON 仍输出决策事件。

## 审计、故障与恢复

JSONL 只读写 schema v2，旧版直接拒绝，无迁移与兼容逻辑。

- `ApprovalRequested` 保存请求及 committed entry/call 引用；不重复保存参数，重放时从 assistant 重建参数。
- `PermissionDecided` 保存自动/人工来源、规则、范围、结果与理由；`ToolStarted.authorization_seq` 引用允许记录。
- 记录先同步、再改变执行权限；请求写入失败、批准写入失败、启动同步失败均不能执行工具。
- 审批事实不投影为模型消息。工具拒绝结果供模型调整，终端与 JSON 可查看决策。
- 恢复时 pending 过期，不重建 permit/grant、不重放工具。未启动的调用补“未执行”结果；已启动但无可靠结果时标记副作用未知。
- 取消/关闭/超时会解除 waiter；存储失败时也解除等待。超时拒绝当前调用，存储故障使 Session faulted，其他审批内部故障使 Run failed。

SDK 和 CLI 客户端属于可信调用方，首版不加入远程认证。扩展直接 I/O、MCP server 初始化以及 Harness 自身的日志与临时输出不属于模型工具调用审批范围。
