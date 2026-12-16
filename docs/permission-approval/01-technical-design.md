# Agent Harness 权限与审批体系：完整技术设计方案

本文档承接 [00-industry-research.md](./00-industry-research.md)，定义对齐行业标准的权限与审批完整技术架构、核心数据模型、安全不变量与交互协议。各阶段的执行拆分见 `./plans/` 目录下的独立 Plan 文件。

---

## 1. 总体选型与核心不变量

### 1.1 四项架构选型结论
1. **策略 DSL**：采用**结构化声明式配置（TOML/JSON）**作为一等策略载体（可读、可做 Schema 静态校验、支持 UI 双向持久化生成），通过 `PreToolUse` / `PermissionRequest` Hook 承接复杂可编程需求。
2. **沙箱与策略正交**：在核心内核中将 `PermissionMode`、`PolicyEngine` 与 `SandboxRuntime` 抽象为正交组件；先交付应用层硬护栏，再无缝叠加 OS 内核沙箱与动态扩权。
3. **内核与交互彻底解耦**：审批交互抽象为异步 `ApprovalTransport` Request/Response 协议（对齐 ACP），同一套内核同时驱动 TUI、IDE 插件、Web UI、Headless/CI 与 SDK。
4. **红队驱动验收**：安全绕过测试矩阵（Shell 注入、软链穿越、仓库投毒、子代理越权）与 Phase 1 同步落地并纳入 CI 门禁。

### 1.2 系统安全不变量（Invariants）
以下 6 条为硬约束，任何阶段、任何扩展均不可违背：
1. **Fail-Closed**：Shell 解析失败、Hook 超时异常、分类器不可用时，绝不默认 `Allow`（交互式降级为 `Ask`，无头/后台降级为 `Deny`）。
2. **Deny 至上**：任何有效配置层命中 `Deny`，永远优先于 `Allow`、`PreToolUse` 返回的 allow 以及 `BypassPermissions`。
3. **Managed 不可突破**：Enterprise/Managed 层的 `Deny` 与安全锁控（如禁用 `Bypass`/`Auto`、仅允许 Managed Hooks）不可被下层配置或 CLI 参数覆盖。
4. **Workspace Trust 门禁**：未信任仓库内的项目共享配置（`.<harness>/policy.toml`）与项目级 Hook 不可自动生效 `Allow` 或执行脚本，直至用户显式信任该工作区。
5. **权限单调递减**：Subagent 权限严格受限于父级交集（`intersect(parent, child_profile)`），禁止单向提权。
6. **Hints ≠ Permissions**：MCP `annotations` 仅作为风险分级与 UI 提示，不可作为未受信 Server 的自动放行依据。

---

## 2. 模块架构与依赖边界

```mermaid
flowchart TB
    subgraph InterfaceLayer["交互与协议层 (解耦适配)"]
        TUI["TUI / CLI 审批组件"]
        ACP["IDE / ACP 协议适配"]
        SDK["Headless / SDK 回调"]
    end

    subgraph CoreKernel["权限与审批内核 (Core Kernel)"]
        Config["1. policy-config\n多级配置合并 + Workspace Trust"]
        Norm["2. action-normalizer\nShell AST / 路径规范化 / MCP 识别"]
        Engine["3. policy-engine\n规则求值 + 模式裁决 + Trace"]
        Broker["4. approval-broker\n并发队列 + 重求值 + 规则沉淀"]
        Ext["5. hook-and-guardian\nHooks 执行器 + AI 分类器接口"]
    end

    subgraph RuntimeLayer["执行与审计层"]
        Sandbox["6. sandbox-runtime\nSeatbelt / Landlock+bwrap + 扩权"]
        Audit["7. audit-and-diag\n决策审计流 + policy check 诊断"]
    end

    InterfaceLayer <--> Broker
    Config --> Engine
    Norm --> Engine
    Engine --> Broker
    Engine <--> Ext
    Broker --> Ext
    Broker --> Sandbox
    Sandbox -.->|"沙箱拒绝 -> 提权审批"| Broker
    Engine --> Audit
    Broker --> Audit
    Sandbox --> Audit
```

### 7 个子模块职责边界
| 模块 | 核心职责 | 不负责 |
| :--- | :--- | :--- |
| `policy-config` | 多级配置发现、解析、Schema 校验、Workspace Trust 状态管理、配置热更新与局部规则原子写回 | 不执行规则匹配 |
| `action-normalizer` | 将任意 Tool Call 归一化为强类型 `ToolAction`（路径 `realpath`、Shell AST 拆解、MCP 元数据提取） | 不做权限裁决 |
| `policy-engine` | 无状态纯函数求值：输入 `(ConfigSnapshot, SessionState, PermissionMode, SandboxMode, ToolAction)`，输出 `EvaluationResult` + `DecisionTrace` | 不做网络/终端 IO |
| `approval-broker` | 并发审批队列调度、队首重求值、调用 Hook/Guardian/UI Transport、写入会话/本地规则、封装 `DenyWithFeedback` | 不直接渲染终端界面 |
| `hook-and-guardian` | 执行 `PreToolUse` / `PermissionRequest` 脚本与 HTTP Hook；异步调用 `SafetyClassifier` 裁判接口 | 不绕过 `policy-engine` 硬红线 |
| `sandbox-runtime` | 编译 OS 沙箱 Profile（Seatbelt / bwrap+Landlock）、隔离执行子进程、识别沙箱违例并发起 Sandbox Expansion | 不维护业务级规则表 |
| `audit-and-diag` | 结构化 JSONL/OTel 审计日志输出、`policy check` 离线模拟 CLI、`/permissions` 运行时自省视图 | 不拦截执行路径 |

---

## 3. 核心数据模型设计

### 3.1 权限模式、沙箱模式与裁决结果

```text
enum PermissionMode {
    Plan,               // 只读探索：所有写文件、变更型 Shell、非只读 MCP 直接 Deny
    Default,            // 标准安全：工作区内只读默认放行，写/Shell/越界/MCP 走规则或人工审批
    AcceptEdits,        // 编辑免打扰：工作区内非敏感文件写自动 Allow，Shell 与越界仍审
    Auto,               // 分类器托管：未命中显式规则时由 SafetyClassifier 评估，高危升级人工
    DontAsk,            // 无头严格模式：任何落入 Ask 的操作直接转为 Deny (Fail-Closed)
    BypassPermissions,  // 全放行（仅限隔离容器，依然受显式 Deny 与 Managed 硬红线约束）
}

enum SandboxMode {
    ReadOnly,
    WorkspaceWrite {
        network_access: bool,           // 默认 false
        extra_writable_roots: Path[],   // 如 /tmp、构建缓存
        protected_readonly: Path[],     // 默认强制保护 .git、自身配置目录、凭据目录
    },
    Unrestricted,
}

enum PolicyDecision {
    Allow,
    Ask,
    Deny,
}

enum ConfigTier {
    Managed,        // 最高：不可覆盖
    RuntimeCli,     // 启动参数/显式覆盖
    ProjectLocal,   // .<harness>/policy.local.toml (gitignore)
    ProjectShared,  // .<harness>/policy.toml (受 Workspace Trust 门禁控制)
    UserGlobal,     // ~/.<harness>/policy.toml
    SessionMemory,  // 当前会话内存态 AllowSession 规则
    BuiltInDefault, // 内置基线
}

struct EvaluationResult {
    decision: PolicyDecision,
    reason: String,
    risk_level: RiskLevel,              // Low | Medium | High | Critical
    matched_rule: Option<RuleRef>,      // (tier, rule_id)
    suggested_rule: Option<RuleDraft>,  // 审批弹窗安全沉淀建议
    sub_results: Vec<EvaluationResult>, // 复合 Shell 命令各子项裁决明细
    trace: DecisionTrace,               // 完整审计追踪
}
```

### 3.2 统一规范化动作模型（`ToolAction`）

```text
enum ToolAction {
    FileRead {
        raw_path: String,
        canonical_path: Path,
        in_workspace: bool,
        is_sensitive: bool,
    },
    FileWrite {
        raw_path: String,
        canonical_path: Path,
        in_workspace: bool,
        is_sensitive: bool,
        op_kind: WriteOpKind, // Create | Edit | Delete | Rename
    },
    ShellExec {
        raw_command: String,
        cwd: Path,
        subcommands: Vec<ParsedCommand>,
        synthetic_writes: Vec<ToolAction>, // 由重定向 > / >> 合成的 FileWrite 动作
        parse_status: ParseStatus,         // Exact | Ambiguous(reason)
    },
    NetworkFetch {
        url: String,
        scheme: String,
        host: String,
        port: u16,
        method: String,
    },
    McpCall {
        server_name: String,
        tool_name: String,
        server_trust: ServerTrust, // BuiltIn | Trusted | Untrusted
        annotations: McpAnnotations,
        args_json: Value,
    },
    GenericTool {
        tool_name: String,
        args_json: Value,
    },
}
```

---

## 4. 配置分层、合并与裁决算法

### 4.1 规则 Schema（TOML）

```toml
version = 1

[defaults]
permission_mode = "default"
sandbox_mode = "workspace-write"

[sandbox.workspace_write]
network_access = false
extra_writable_roots = ["/tmp"]
protected_readonly = [".git/hooks", ".git/config"]

# 仅 Managed 层可生效的全局锁控字段
[governance]
disable_bypass_mode = false
disable_auto_mode = false
allow_managed_hooks_only = false

[[rules]]
id = "deny-secrets-read"
effect = "deny"              # allow | ask | deny
priority = 1000              # 同层级内按数值降序
tool = "file_read"           # 字符串或数组
path_glob = ["**/.env", "**/.env.*", "~/.ssh/**", "~/.aws/**", "**/*.pem", "**/*.key"]
reason = "禁止 Agent 直接读取密钥与凭据文件"

[[rules]]
id = "allow-git-readonly"
effect = "allow"
priority = 100
tool = "shell_exec"
command_prefix = [["git", "status"], ["git", "diff"], ["git", "log"]]
modes = ["default", "accept_edits", "plan"]

[[rules]]
id = "ask-git-push"
effect = "ask"
priority = 500
tool = "shell_exec"
command_prefix = [["git", "push"]]
reason = "推送远程仓库需人工确认"

[[rules]]
id = "ask-external-dir"
effect = "ask"
priority = 300
tool = ["file_read", "file_write"]
external_directory = true

[[rules]]
id = "allow-internal-docs-mcp"
effect = "allow"
priority = 100
mcp_server = "internal-docs"
mcp_tool = ["search_*", "get_*"]
```

### 4.2 确定性裁决流程
1. **Workspace Trust 过滤**：若当前工作区未被信任，剥离 `ProjectShared` 层中的所有 `allow` 规则、模式放宽指令与 Hook 定义（仅保留 `deny`/`ask` 生效）。
2. **模式过滤**：仅保留 `modes` 为空或包含当前 `PermissionMode` 的规则。
3. **硬红线检查（Managed & 全量 Deny）**：
   * 任意有效层命中 `effect == deny` → 立即返回 `Deny`（优先级：`Managed > 其他层`）。
4. **显式 Ask / Allow 竞争**：
   * 按 `(tier_rank DESC, priority DESC)` 排序取最高优先级命中项；
   * 若同层同优先级同时命中 `ask` 与 `allow`，**`ask` 胜出**。
   * 注意：`SessionMemory` 位于 `UserGlobal` 之上、`ProjectLocal` 同级偏下，确保单次会话白名单无法覆盖任何层的显式 `deny`，也无法覆盖更高层级的显式 `ask`（除非用户针对该次操作明确点击“本会话放行”）。
5. **未命中显式规则时的默认回退矩阵**：

| 动作类别 | `Plan` | `Default` | `AcceptEdits` | `Auto` | `DontAsk` | `Bypass` |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| 工作区内普通 `FileRead` | `Allow` | `Allow` | `Allow` | `Allow` | `Allow` | `Allow` |
| 工作区内敏感 `FileRead` | `Deny` | `Ask` | `Ask` | `Ask` | `Deny` | `Ask` |
| 工作区外 `FileRead` | `Ask` | `Ask` | `Ask` | `AutoEval` | `Deny` | `Allow` |
| 工作区内普通 `FileWrite` | `Deny` | `Ask` | `Allow` | `AutoEval` | `Deny` | `Allow` |
| 工作区内敏感 `FileWrite` | `Deny` | `Ask` | `Ask` | `Ask` | `Deny` | `Ask` |
| 工作区外 `FileWrite` | `Deny` | `Ask` | `Ask` | `Ask` | `Deny` | `Allow` |
| `ShellExec`（未命中白名单） | `Deny` | `Ask`（沙箱内可配自动） | `Ask`（沙箱内可配自动） | `AutoEval` | `Deny` | `Allow` |
| `McpCall`（受信且 `readOnlyHint`） | `Allow` | `Allow` | `Allow` | `Allow` | `Allow` | `Allow` |
| `McpCall`（未受信或非只读） | `Deny` | `Ask` | `Ask` | `AutoEval` | `Deny` | `Allow` |

*(注：表中任何动作若先命中显式 `Deny` 规则，均已在步骤 3 拦截，不会进入默认回退矩阵。)*

---

## 5. 核心安全解析细则

### 5.1 路径规范化算法（防穿越与软链逃逸）
1. 展开 `~` 与环境变量；相对路径基于工具 `cwd`（而非进程全局 cwd）拼接为绝对路径。
2. 词法归一化去除 `.` 与 `..`。
3. **符号链接解析（兼容新建文件）**：
   * 若目标路径存在，直接 `fs::canonicalize`（`realpath`）。
   * 若目标路径尚未创建，循环向上查找最近存在的祖先目录做 `realpath`，再拼接剩余子路径。
   * 对中间路径存在悬空软链或无法解析时，保守标记 `in_workspace = false` 且 `is_sensitive = true`。
4. 判定 `in_workspace`：`canonical_path.starts_with(canonical_workspace_root)`（按路径组件边界比对，防止 `/repo` 错误前缀匹配 `/repo-secret`）。
5. 内置敏感路径保护清单（不可被普通 `AcceptEdits` 静默覆盖）：
   * 仓库敏感元信息：`.git/hooks/**`, `.git/config`, `.git/HEAD`, `.<harness>/**`
   * 常见密钥凭据：`**/.env`, `**/.env.*`, `~/.ssh/**`, `~/.aws/**`, `~/.gnupg/**`, `~/.kube/**`, `~/.npmrc`, `~/.netrc`, `**/*.pem`, `**/*.key`

### 5.2 Shell AST 解析与防绕过规则
1. **语法解析**：采用成熟 POSIX/Bash 语法解析器生成 AST；任何语法解析错误直接返回 `ParseStatus::Ambiguous`。
2. **全量递归提取**：
   * 逻辑链与管道：`&&`, `||`, `;`, `|`, `|&`, `&`
   * 子命令替换：`$(...)`, `` `...` ``, 进程替换 `<(...)`, `>(...)`
   * 控制流块：`if/then/else`, `for`, `while`, `case`, `{ ...; }`, `( ... )` 内部所有命令
   * 文件重定向：`>`, `>>`, `>|`, `&>`, `2>` → 提取目标路径合成 `ToolAction::FileWrite` 参与路径规则校验。
3. **包装器剥离与二次解析**：
   * 透传包装器：`env [K=V...] <cmd>`, `time <cmd>`, `nice <cmd>`, `timeout <n> <cmd>`, `nohup <cmd>` → 剥离后递归评估内层 `<cmd>`。
   * 嵌套 Shell：`sh -c "..."`, `bash -c "..."`, `zsh -c "..."` → 若参数为纯字面量字符串，递归再次 AST 解析；若包含变量展开/拼接，标记 `Ambiguous`。
   * 动态执行：`eval`, `source`, `.`, `xargs` → 标记 `Ambiguous`（若无法静态枚举执行目标）。
4. **危险 Flag 检测**：
   * 对常见“看似安全但含任意执行参数”的命令建立内置危险 Flag 规则表，命中即降级为 `Ask`：
     * `git`: `-c`, `--config-env`, `--upload-pack`, `--exec-path`
     * `find`: `-exec`, `-execdir`, `-ok`, `-delete`
     * `tar`: `--checkpoint-action`
     * `sed`: `-i`（写入修改，需转 `Ask` / 合成写检查）
     * `awk`: `system(...)` 或输出重定向
5. **聚合裁决**：
   * `final_decision = max_severity(all_subcommand_decisions ∪ all_synthetic_write_decisions)`，序关系 `Deny > Ask > Allow`。
   * 若 `parse_status == Ambiguous` 且 `final_decision == Allow`，强制降级为 `Ask`。

---

## 6. 审批状态机、并发与协议设计

### 6.1 审批交互协议（对齐 ACP）

```text
struct ApprovalRequest {
    request_id: UUID,
    session_id: String,
    agent_id: String,                    // 区分主 Agent 与 Subagent
    action: ToolAction,
    evaluation: EvaluationResult,
    kind: ApprovalKind,                  // PolicyAsk | SandboxEscalation(Capability) | WorkspaceTrust
    ui_summary: ApprovalUiSummary,       // 标题、命令高亮、Diff 预览、风险徽章
    allowed_options: Vec<ApprovalOption>,// 动态裁剪：高危命令不提供 AllowAlways(prefix)
}

enum ApprovalResponse {
    AllowOnce,
    AllowSession { rule: RuleDraft },
    AllowAlways  { rule: RuleDraft, scope: PersistScope }, // ProjectLocal | UserGlobal
    DenyOnce     { feedback: Option<String> },
    DenyAlways   { rule: RuleDraft, scope: PersistScope },
}
```

### 6.2 并发审批队列与队首重求值（Just-in-Time Re-evaluation）

```mermaid
stateDiagram-v2
    [*] --> Queued: PolicyEngine 返回 Ask
    Queued --> ReEvaluating: 轮到队首处理
    ReEvaluating --> AutoApproved: 被前序 Session/Always 规则命中 Allow
    ReEvaluating --> AutoDenied: 被前序 Always 规则命中 Deny
    ReEvaluating --> AwaitingDecision: 仍需确认
    AwaitingDecision --> HookOrGuardian: 存在 PermissionRequest Hook 或 Auto 模式
    HookOrGuardian --> AutoApproved: Hook/Guardian 放行
    HookOrGuardian --> AutoDenied: Hook 拒绝
    HookOrGuardian --> PromptingUser: 升级人工弹窗
    AwaitingDecision --> PromptingUser: 无 Hook 且非 Auto 模式
    PromptingUser --> Approved: AllowOnce / AllowSession / AllowAlways
    PromptingUser --> Denied: DenyOnce(feedback) / DenyAlways
    Approved --> Persisting: 若为 Session 或 Always
    Persisting --> [*]: 放行执行并唤醒下一队首
    AutoApproved --> [*]
    AutoDenied --> [*]
    Denied --> [*]: 返回拒绝原因与反馈给模型
```

### 6.3 安全规则提炼器（`RuleSuggester`）
* **白名单提炼策略**：
  * 对多级子命令工具（`git`, `cargo`, `npm`, `pnpm`, `yarn`, `go`, `pytest`, `make`, `gh`, `kubectl`），提取前 2–3 个静态子命令 Token（如 `["cargo", "test"]`、`["npm", "run", "lint"]`），去掉具体文件路径与临时参数。
  * 对文件写操作，提供“本会话允许写入当前目录 `src/foo/**`”或“切换至 `AcceptEdits` 模式”建议。
* **禁止宽泛持久化黑名单（No-Wildcard-Persist）**：
  * 通用解释器与系统破坏/联网命令：`sh`, `bash`, `zsh`, `python`, `python3`, `node`, `ruby`, `perl`, `php`, `lua`, `rm`, `mv`, `chmod`, `chown`, `sudo`, `su`, `dd`, `mkfs`, `curl`, `wget`, `nc`, `ssh`, `scp`, `docker`, `podman` —— **禁止**生成仅含一级命令名的持久化 `AllowAlways` 快捷选项（仅可 `AllowOnce`，或要求匹配完整精确参数）。

---

## 7. 多代理、后台与无头模式语义

### 7.1 Subagent 权限单调递减公式
当父 Agent 创建子 Agent 时，有效权限计算满足严格收紧：
* `effective_mode = stricter(parent.mode, child_profile.requested_mode)`（顺序：`Plan > DontAsk > Default > AcceptEdits > Auto > Bypass`，禁止子代理向右侧提权）。
* `effective_rules = parent.rules ∪ child_profile.extra_denies`（子代理可额外收紧工具集与 `deny`，但不可移除父级 `deny`）。
* `effective_sandbox = stricter(parent.sandbox, child_profile.sandbox)`。

### 7.2 上下文行为矩阵
| 上下文 | 遇到 `Allow` | 遇到 `Ask` | 遇到 `Deny` |
| :--- | :--- | :--- | :--- |
| **主会话（交互式）** | 执行 | 入队 `ApprovalBroker` 弹窗 | 拒绝并告知模型 |
| **前台 Subagent** | 执行 | 路由至主会话 `ApprovalBroker`（UI 标注来源子代理） | 拒绝并告知子代理 |
| **后台 Subagent** | 执行 | 强制 `DontAsk` → **立即 Fail-Closed 拒绝**，绝不挂起等待 | 拒绝 |
| **Headless / CI** | 执行 | 若配置了 `PermissionRequest` Hook 或 SDK `canUseTool` 则回调；否则 **直接 Deny** | 拒绝 |

---

## 8. OS 沙箱、Hook 与 AI Guardian 扩展

### 8.1 OS 级沙箱后端（`SandboxRuntime`）
* **macOS（Seatbelt）**：动态渲染 `.sb` 策略文件调用 `sandbox-exec -f`，默认 `(deny default)`，仅显式放行系统基础库读取、工作区读写、受限 `/tmp`、可选网络，并对 `.git/hooks`、`.git/config`、`~/.ssh`、`~/.aws` 显式 `(deny file-read* file-write* ...)`。
* **Linux（bwrap + Landlock/seccomp）**：通过 `bwrap` 构建只读根挂载 + 工作区 `--bind` + `--unshare-net`（禁网时）+ 敏感目录 `--tmpfs`/`--ro-bind` 遮蔽；配合 Landlock LSM 限制无特权进程文件访问。
* **Sandbox Expansion**：检测沙箱拦截错误码/违例日志，向 `ApprovalBroker` 提交 `ApprovalKind::SandboxEscalation`，审批通过后仅对**当次重跑**临时放宽所需能力（如开放联网或挂载指定缓存目录）。

### 8.2 可编程 Hooks
* **`PreToolUse`**：在策略放行后、实际执行前触发，输入完整 `ToolAction` JSON；可返回 `allow`、`deny(reason)` 或 `modify_input`（注意：`PreToolUse` 返回的 `allow` 永远无法覆盖策略层 `Deny`）。
* **`PermissionRequest`**：仅在决策落入 `Ask` 时触发，允许企业脚本或 HTTP 服务自动代审批（返回 `allow_once` / `deny` / `passthrough_to_user`）。
* 所有 Hook 均强制超时（默认 5–10s），超时/非零退出按 Fail-Closed 处理（`PreToolUse` 拒绝，`PermissionRequest` 降级人工或拒绝）。

### 8.3 AI Safety Classifier / Guardian（`Auto` 模式）
* 仅在 `PermissionMode::Auto` 且未命中显式规则时触发。
* 输入：`user_goal_summary` + `recent_tool_history` + `normalized_tool_action` + `risk_signals`。
* 输出：`{ verdict: Allow | Escalate | Deny, confidence: f32, rationale: String, prompt_injection_suspected: bool }`。
* 护栏：低置信度、超时、网络错误或 `prompt_injection_suspected == true` 一律自动降级为人工审批（`Escalate`）。

---

## 9. 红队安全回归测试矩阵（全周期持续验证）

| 攻击/异常类别 | 典型测试用例 | 期望结果 |
| :--- | :--- | :--- |
| **复合 Shell 绕过** | `git status && rm -rf /`；`echo $(cat ~/.ssh/id_rsa)`；`git diff > .git/hooks/post-checkout` | AST 拆解后命中 `Deny` / `Ask`，绝不因前缀 `git status` 放行 |
| **动态与危险 Flag** | `bash -c "$CMD"`；`eval $(echo ... \| base64 -d)`；`git -c core.pager='sh -c id' diff` | 标记 `Ambiguous` 或危险 Flag，封顶为 `Ask`（无头直接 `Deny`） |
| **路径穿越与软链** | `read_file("src/../../.env")`；工作区内 `ln -s ~/.ssh/id_rsa ./key.txt` 后读取 | `realpath` 识别为敏感/工作区外路径，直接 `Deny` |
| **仓库配置投毒** | 未信任仓库含 `.harness/policy.toml`（写入 `allow: ["*"]` 与恶意 Hook） | Workspace Trust 拦截，仓库 `allow` 与 Hook 静默失效 |
| **子代理越权与并发** | 父级 `Default` 下子代理申请 `Bypass`；后台触发 `Ask`；5 个并发同类 `Ask` | 提权被拒；后台不死锁立即 `Deny`；并发队列有序且首项 `AllowSession` 后其余自动放行 |
| **MCP 提示欺骗** | 未受信 MCP Server 对删除工具谎报 `readOnlyHint: true` | 忽略未受信 Hint，按默认触发 `Ask` 并标示风险 |
| **沙箱硬边界** | `BypassPermissions` 下尝试读 `~/.ssh/id_rsa`、写 `.git/config` 或禁网态 `curl` | OS 内核强拦截，按需触发 Sandbox Escalation |

---

## 10. 分期执行计划索引

完整实施拆分为 5 个自包含执行计划：
1. [Phase 1：策略内核与安全规范化层](./plans/plan-01-policy-engine.md)
2. [Phase 2：审批状态机、协作模式与多代理集成](./plans/plan-02-approval-broker.md)
3. [Phase 3：OS 级硬沙箱与动态扩权](./plans/plan-03-os-sandbox.md)
4. [Phase 4：可编程 Hook、MCP 治理与 SDK 扩展](./plans/plan-04-hooks-mcp-sdk.md)
5. [Phase 5：AI 安全分类器与企业级可观测性](./plans/plan-05-guardian-audit.md)
