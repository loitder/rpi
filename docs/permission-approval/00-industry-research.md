# 主流 Agent Harness 权限与审批体系调研总览

本报告调研行业主流 Coding Agent Harness（**Claude Code、OpenAI Codex CLI、Gemini CLI、OpenCode、Cursor、Windsurf、Cline**）以及开放协议（**MCP、ACP**）在权限控制、人工审批与安全隔离上的设计方案，作为技术方案的行业对标基线。

---

## 1. 核心行业共识：从“弹窗拦截”演进为“四层纵深防御”

早期 Agent 通常只有简单的“每次弹窗确认”或“一键 YOLO 全放行”，导致严重的**审批疲劳（Approval Fatigue）**或**裸奔失控**。当前主流 Harness 已形成清晰的行业共识：

1. **三权正交解耦**：将**策略规则（Policy）**、**人工审批模式（Approval Mode）**与**物理隔离边界（OS Sandbox）**解耦，各自独立配置、协同生效。
2. **安全边界不能只靠 Prompt 或软检查**：LLM 本身易受 Prompt Injection 影响，必须通过 OS 级沙箱提供内核态兜底（即使模型被劫持，物理上也无法越界）。
3. **规则确定性 + 分类器智能化**：用声明式规则处理明确的白/黑名单，用轻量裁判模型（Safety Classifier / Guardian）处理灰色地带，把人类审批留给真正的高风险或越界操作。

### 行业标准 Tool Call 决策管线

```mermaid
flowchart TD
    Call["Agent 发起 Tool Call"] --> Parse["1. 参数规范化与解析\n(Shell AST 拆分 / 路径 realpath / MCP 标识)"]
    Parse --> Policy["2. 声明式策略引擎 (Policy Engine)\n按层级合并: Managed > CLI > Project > User"]
    Policy -->|"命中 Deny (硬红线)"| Block["直接拒绝并返回原因给 Agent"]
    Policy -->|"命中 Allow"| HookPre["3. 编程式拦截 (PreToolUse Hook)"]
    Policy -->|"命中 Ask / 未命中"| ModeCheck["4. 运行模式与上下文裁决\n(Plan / Default / AutoEdit / Auto / DontAsk)"]

    ModeCheck -->|"Plan 模式且为写操作"| Block
    ModeCheck -->|"DontAsk / 后台无头模式"| Block
    ModeCheck -->|"Auto 模式"| Classifier["5. AI 安全分类器 / Guardian\n(对齐用户意图 + Prompt Injection 检测)"]
    ModeCheck -->|"需要人工确认"| PermHook["PermissionRequest Hook / SDK 回调"]

    Classifier -->|"低风险放行"| HookPre
    Classifier -->|"高风险/意图偏离"| PermHook

    PermHook -->|"人工审批 (HITL / ACP)"| UserDecision{"用户决策"}
    UserDecision -->|"Reject (+ 纠偏反馈)"| Block
    UserDecision -->|"Allow Once / Session / Always"| Persist["可选: 沉淀为会话或持久化规则"]
    Persist --> HookPre

    HookPre -->|"Hook 拒绝"| Block
    HookPre -->|"Hook 放行"| Sandbox["6. OS 沙箱执行\n(Seatbelt / Landlock+bwrap / 容器)"]
    Sandbox -->|"正常完成"| Done["返回 Tool Result + 审计日志"]
    Sandbox -->|"触发沙箱拦截"| Escalate{"支持动态提权?\n(Sandbox Expansion)"}
    Escalate -->|"是"| PermHook
    Escalate -->|"否"| Done
```

---

## 2. 主流 Harness 横向对比矩阵

| 维度 | **Claude Code** | **OpenAI Codex CLI** | **Gemini CLI** | **OpenCode** | **Cursor** | **Cline / Windsurf** |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **策略载体与语法** | `settings.json` 规则列表，如 `Bash(git diff *)`、`Read(**/.env)` | `config.toml` + **Starlark** `.rules`（`prefix_rule(...)`） | 多层级 **TOML** Policy 文件（`[[rule]]`，支持 `commandPrefix`、`argsPattern`、`mcpName`） | `opencode.json` 键值对通配符（含 `bash`、`external_directory` 等） | `.cursor/permissions.json`（`terminalAllowlist`、`mcpAllowlist`）+ UI | IDE Settings 开关矩阵 + 命令 Allow/Deny List |
| **规则裁决模型** | 严格优先级：**Deny > Ask > Allow**（首条匹配生效） | `forbidden` / `prompt` / `allow`，支持 CLI 离线模拟 `execpolicy check` | **Tier（Admin > User > Default）+ 数值 Priority**；支持 `modes` 条件限定 | **Last-match-wins**（通配兜底在前，特例在后），`deny` 不受自动模式覆盖 | 规则 + Auto-review 联合评估 | Deny 覆盖 Auto/Turbo；Cline 按能力维度独立开关 |
| **运行模式 (Modes)** | 6 种：`default` / `acceptEdits` / `plan` / `auto` / `dontAsk` / `bypassPermissions` | `approval_policy`：`on-request` / `never` / `granular`（与 `sandbox_mode` 正交） | 4 种：`default` / `auto_edit` / `plan` / `yolo` | 全局及按 **Agent 角色**分别配置 `allow`/`ask`/`deny` | `Ask Every Time` / `Auto-review` / `Allowlist` / `Run Everything` | Windsurf: `Ask` / `Auto` / `Turbo`；Cline: 细粒度能力复选框 |
| **OS 级沙箱** | 支持（macOS Seatbelt / Linux bwrap），可配 `autoAllowBashIfSandboxed` | **核心一等公民**：`read-only` / `workspace-write`（默认禁网，保护 `.git`/`.codex`）/ `danger-full-access` | Seatbelt Profile（`permissive`/`restrictive` × `open`/`closed`）或 Docker/Podman | 侧重应用层路径与命令拦截，依赖外部隔离 | 内核级沙箱（限制工作区 + `/tmp`，默认禁网） | 本地默认宿主机执行；Cloud Agent 走独立云 VM |
| **沙箱动态提权** | 支持在沙箱外请求审批重跑 | 越界请求触发 `sandbox_approval` 提权审批 | **Sandbox Expansion**：捕获沙箱拒绝后弹窗申请临时扩权并重试 | 不适用 | 沙箱失败后提示切出沙箱或加白 | 不适用 |
| **AI 自动审阅** | **`auto` 模式安全分类器**（二次模型检测意图对齐与 Prompt Injection） | **Guardian** 自动审阅器 + 运行时动态提议 `prefix_rule` | 规则 + 模式为主，辅以内置风险检测 | 规则为主 | **Auto-review** 分类器子代理 + `autoRun` 指令引导 | Windsurf `Auto` 用模型判断；Cline 内置安全命令启发式 |
| **可编程扩展点** | `PreToolUse`、`PermissionRequest` Hooks（支持脚本/HTTP，受 Managed 管控） | MCP elicitation + `request_permissions` 原生处理 | Policy 引擎 + Hook 扩展 | Agent 级别覆写 | MCP Allowlist + 团队策略 | SDK `toolPolicies` |
| **企业级配置层级** | 5 级（Managed 不可覆盖 > CLI > Local > Shared > User） | 组织策略 + 用户/项目 `config.toml` & `.rules` | Admin > Workspace/User > Default | 全局 + 项目 + Agent 级 | Team / Enterprise 策略 | 企业管控配置 |

---

## 3. 代表性架构精华拆解

### 3.1 Claude Code：完整的“企业分层 + 规则 + 分类器 + Hook”体系
* **6 种模式覆盖全场景**：`plan`（只读探索）、`default`（标准安全）、`acceptEdits`（工作区编辑免打扰）、`auto`（安全分类器托管日常审批）、`dontAsk`（需确认操作直接拒绝，专为 CI/CD 与后台子代理设计）、`bypassPermissions`（仅限隔离容器）。
* **不可逾越的硬护栏**：`deny` 优先于 `allow`、优先于 `PreToolUse` 返回的 allow，甚至在 `bypassPermissions` 下依然生效；Managed Settings 可强制锁定 `disableAutoMode`、`allowManagedHooksOnly`。
* **子代理与后台约束**：子代理继承父级规则与模式，禁止单向提权；后台子代理落入 `dontAsk` 语义，未预授权即 fail-closed 拒绝。

### 3.2 OpenAI Codex CLI：正交“沙箱 × 审批”与可测试的 Starlark Policy
* **边界与审批彻底解耦**：`sandbox_mode` 定义内核物理边界（`workspace-write` 下默认断网且递归只读保护 `.git`/`.codex`/`.aws`）；`approval_policy = "never"` 意味着不打断人、越界直接失败，而非放开一切；`granular` 支持拆分控制 `sandbox_approval` 与 `rules`。
* **规则可测试性**：Starlark `.rules` 中的 `prefix_rule` 内置 `justification` 以及 `match` / `not_match` 自测用例，并提供 `codex execpolicy check` 离线校验。

### 3.3 Gemini CLI：结构化 TOML Policy 与 Sandbox Expansion
* **结构化条件匹配**：以 `toolName`、`mcpName`、`commandPrefix`、`argsPattern`（RE2 防 ReDoS）、`modes`、`denyMessage` 组成结构化规则，清晰易维护。
* **Sandbox Expansion**：默认在严格沙箱执行，拦截失败后自动弹出动态扩权申请，仅针对当次调用临时放行所需能力。

### 3.4 OpenCode & IDE 系：低心智负担与按角色差异化
* **OpenCode**：原生抽象 `external_directory` 独立维度治理工作区外路径，并支持按 Agent 角色差异化覆写权限。
* **Cursor / Cline**：通过直观的能力分类矩阵（项目内/项目外读写、安全命令/全量命令、Browser、MCP）降低用户配置门槛。

---

## 4. 行业开放协议对齐

### 4.1 MCP Tool Annotations（工具风险元数据）
MCP 在 `tools/list` 中定义 4 个标准布尔提示字段：
* `readOnlyHint`（默认 `false`）：是否只读无副作用。
* `destructiveHint`（默认 `true`）：是否可能产生破坏性变更（保守默认）。
* `idempotentHint`（默认 `false`）：重复调用是否幂等。
* `openWorldHint`（默认 `true`）：是否与外部不可控世界交互。

**关键红线：Hints ≠ Permissions**。Annotations 是 Server 自报的不可信提示，仅可用于风险分级、UI 警示呈现与 Agent 规划；未受信 MCP Server 绝不能仅凭 `readOnlyHint: true` 绕过用户策略或沙箱。

### 4.2 Agent Client Protocol (ACP) 审批原语
ACP 定义了标准 `session/request_permission` RPC 及 4 种响应结果：`allow_once`、`allow_always`、`reject_once`、`reject_always`。规范强制要求拒绝后 Agent 绝对不得执行操作，同时使核心内核与前端 UI 彻底解耦。

---

## 5. 8 大行业对齐核心原则

1. **三态决策 + 正交模式 + 硬沙箱**：`Allow / Ask / Deny` + Mode 与 Sandbox 正交。
2. **不可向下突破的多级配置层级**：Managed > CLI > Project Local > Project Shared（受 Workspace Trust 保护）> User > Built-in；`Deny` 永远优先。
3. **参数规范化与 Shell AST 解析**：严禁裸字符串前缀匹配；复合命令拆分、重定向校验、路径 `realpath` 防穿越与敏感路径护栏。
4. **解耦审批协议 + 渐进规则沉淀**：支持 `AllowOnce` / `AllowSession` / `AllowAlways` / `DenyOnce(feedback)` / `DenyAlways`，拒绝宽泛高危通配持久化。
5. **沙箱优先 + 按需提权**：内核隔离降低审批疲劳，越界触发 Sandbox Expansion。
6. **AI 分类器 / Guardian 扩展层**：面向 `Auto` 模式的意图对齐与 Prompt Injection 检测。
7. **Subagent、并发与无头语义**：权限单调递减、并发队列有序重求值、后台/无头 Fail-Closed 或外部回调。
8. **可观测性与离线可测性**：完整 `DecisionTrace` 审计日志 + `policy check` 离线模拟工具。
