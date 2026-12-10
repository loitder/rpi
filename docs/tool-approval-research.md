# 工具调用权限审批调研

调研日期：2026-12-09。范围：Codex、Claude Code / Agent SDK、Gemini CLI、OpenCode、Pi，以及 Cline 的不同产品接口。结合 rpi 当前提交 `aba635b` 提出接入建议。

本文基于官方文档和开源代码静态核对，未安装各产品逐项执行验证。源码采用下列快照，不代表这些提交均已进入稳定发行版；Claude Code 的内部执行器未作为开源源码核验。事实、文档与源码差异、rpi 设计建议分别说明。

| 项目 | 核对的源码快照 |
| --- | --- |
| Codex | `openai/codex@b87f9efa2681b116e530475615bf783bd6a5f6da` |
| Gemini CLI | `google-gemini/gemini-cli@47337ee168e88a99efc7a3f88fefcb539156d9e6` |
| OpenCode | `anomalyco/opencode@9a82d6927689550918da57d84fcde1e125deba52`，`dev` 分支，V2 |
| Pi | `badlogic/pi-mono@80067c0a3d8a25ed9f67bad4bb0c0e3e14176434`，仓库目前重定向至 `earendil-works/pi` |
| Cline | `cline/cline@6e5075d51d5a4237f11b058e8500a24b58ab5366` |

## 1. 结论

工具审批应建成执行宿主的一套授权协议：模型提出调用，宿主校验与评估策略，必要时暂停等待审批，获得授权后再开始执行。它不应依赖模型遵守 prompt，也不能只有 UI 的确认框。

需要区分四个问题：

| 层次 | 回答的问题 | 典型机制 |
| --- | --- | --- |
| 工具暴露 | 模型能看到哪些工具？ | 工具注册、隐藏整项被禁止的工具 |
| 权限策略 | 这个调用允许、拒绝，还是需要审批？ | 工具、资源、参数、来源、模式匹配 |
| 审批协议 | 谁来决定，授权多久，如何等待与撤销？ | 请求 ID、异步应答、once/session/persistent grant |
| 执行隔离 | 已授权的程序实际上能访问什么？ | 文件系统、网络、进程或容器边界 |

其中最值得 rpi 借鉴的是：Codex 对审批和沙箱的分离，Gemini 的策略引擎与确认总线，OpenCode 的异步待审批集合，以及 Pi 在执行前 hook 接入审批的方式。

## 2. 横向对比

| Harness | 主要策略结构 | 审批与复用 | 无交互行为及边界 |
| --- | --- | --- | --- |
| Codex | approval policy、execpolicy、permission profile / sandbox 分开；命令规则 `forbidden > prompt > allow` | 单次、会话、保存命令或网络规则；用户或 Auto-review 决策 | `never` 不提权询问，但仍受沙箱约束；full access 是另一配置维度 |
| Claude Code | `deny / ask / allow`，permission modes，hooks；SDK 提供 `canUseTool` | 由调用类型决定会话或仓库持久授权；可修改输入后批准 | `dontAsk` 拒绝原本会弹窗的调用；自动允许的调用不会进入 `canUseTool` |
| Gemini CLI | TOML 规则、来源层级和 priority；`allow / deny / ask_user` | 调度器等待确认，确认结果更新内存或持久规则，限定生效模式 | `ask_user` 在无交互场景不能执行；策略与 sandbox manager 独立 |
| OpenCode V2 | `action / resource / effect`；配置规则最后匹配生效；另有强制 policy | `once / always / reject`；always 保存项目级规则；请求有独立 ID | Core 提供异步审批接口；无人值守行为还受客户端策略控制；shell 使用宿主权限 |
| Pi | `tool_call` hook 可阻断；UI 提供 confirm/select | 扩展自行实现审批、记忆和授权范围 | 官方 permission-gate 示例在无 UI 时阻断；Pi 默认不逐项审批，扩展与宿主同权限 |
| Cline | 编辑器端按操作类别 Auto Approve；SDK 另有 per-tool policy | SDK 宿主提供 `requestToolApproval`；不同前端负责交互 | SDK 文档中未配置工具默认自动允许；不能把编辑器、CLI、SDK 当成同一套默认策略 |

“大多数项目都有 allow/ask/deny”只是共同接口；冲突优先级、默认行为、授权持久化的语义明显不同，不能混用。

## 3. 各项目如何实现

### 3.1 Codex：审批编排与执行权限分离

官方文档分别描述沙箱与 approval policy。典型 `workspace-write + on-request` 组合允许在工作区内执行日常操作，需要更大权限时请求审批；`read-only + never` 可以无人值守运行，也保留只读执行边界。[C1]

当前策略包括 `on-request`、`never` 和 granular 配置。不能沿用旧文章把 `on-failure` 当成独立策略：快照中它是 `OnRequest` 的 serde alias。`untrusted` 已不再是可显式配置的 approval policy，但“不可信项目”的内部派生策略仍存在。[C1][C3]

实现上，`ToolOrchestrator::run` 负责审批、选择执行沙箱、运行以及处理沙箱拒绝后的重试；`approvals.rs` 集中处理命令、patch、MCP、网络与追加权限等审批动作。扩大执行权限需要与新权限相符的审批，不能复用较小权限下的审查结论。[C2]

审批不是普通输出事件。App-server 协议有独立请求参数，包含 thread、turn、item、cwd、command、reason、建议保存的规则等；同一 item 下的子审批还可有独立 `approvalId`。应答区分 `accept`、`acceptForSession`、保存规则、`decline` 和 `cancel`。[C4]

会话批准与持久规则是两种机制：`with_cached_approval` 缓存 `ApprovedForSession`，持久命令批准则写入用户层 `.rules`。execpolicy 使用 argv 前缀匹配，多规则命中取最严格决策，并可附带 match/not_match 样例验证规则。[C5][C6]

Shell 规则会在能够安全拆分时检查各子命令。例如 `git add . && rm -rf /` 不能仅凭 `git add` 的批准执行。复杂展开、重定向、控制流等不满足安全拆分条件时，按整个 shell invocation 处理。[C6]

当前还支持 `approvals_reviewer = "auto_review"`：把已经需要审批的动作交给独立 reviewer agent。它改变审批者，不替代沙箱，也不等于给主 agent 任意放行能力。构建、解析等失败按拒绝处理；超时和用户 override 有专门语义，具体依版本配置。[C7]

### 3.2 Claude Code：分层规则与 SDK 回调

常规规则优先级是 `deny → ask → allow`，不是“更具体的规则一定覆盖更宽的规则”。例如宽范围 deny 不能被窄 allow 开例外。当前 SDK 文档把执行顺序写为：hooks、deny、ask、permission mode、allow、`canUseTool`。[A1][A2]

`canUseTool` 是剩余未决调用的审批入口，不是所有调用的强制拦截器。调用如果被 allow rule、`acceptEdits` 或 `bypassPermissions` 提前批准，就不会到该回调。需要检查这些调用时，应放在 `PreToolUse` 或更外层强制边界。[A2]

关键模式包括：

- `default`：大部分编辑、shell、网络操作需要审批。
- `acceptEdits`：自动允许工作目录内的文件编辑及部分常见文件系统操作。
- `plan`：用于探索与规划；当前版本与 auto classifier 有额外交互，不能简单等同 OS 只读沙箱。
- `dontAsk`：把原本需要询问的调用直接拒绝。
- `bypassPermissions`：跳过常规审批，但当前仍有不自动批准的动作及管理规则例外。
- `auto`：由后台 classifier 检查动作与用户请求是否相符。

审批回调能够返回批准或拒绝，并支持更新输入。设计上的含义是：必须对最终执行输入重新校验并绑定授权，不能展示旧参数、执行新参数。[A2][A3]

需限定上述优先级的适用范围：当前文档另有 mods 插件机制，其权限结果在某些未受组织管理的配置中可以覆盖普通规则或 hook。不能把常规规则优先级夸大成所有扩展环境中的绝对保证。[A1]

Claude Code 同样强调 permissions 与 sandboxing 是不同层：文件工具的路径规则不能可靠约束脚本内部任意文件访问；OS 沙箱才负责限制子进程实际能力。[A1]

### 3.3 Gemini CLI：策略引擎、调度器与确认总线

`PolicyEngine` 接收工具名、参数、MCP 来源、annotations 等，产生 `ALLOW / DENY / ASK_USER`。规则可按工具、参数模式、shell 前缀、运行模式等匹配，按 effective priority 从高到低求值。[G1][G2]

来源层级在快照中为 Default、Extension、Workspace、User、Admin；同层再比较 priority。不能把它解释为所有 deny 永远胜过所有 allow：它首先是规则层级与优先级系统。

文档有两处需谨慎：它仍警告 Workspace tier 不生效；其后示例的 tier 数值又与当前表格不一致。源码 `getTierName` 确认为 1=Default、2=Extension、3=Workspace、4=User、5=Admin，但这不证明 workspace policy 已在所有发行版启用。项目策略是否可用应单独验证。[G1][G3]

调度器的 `checkPolicy` 做执行前检查，`updatePolicy` 接收用户确认结果，并通过 MessageBus 更新策略。授权分为本次、内存中的 always，以及保存到未来会话；MCP 可以按工具或整个 server 授权。[G4]

持久授权会记录生效模式，只传播到当前及更宽松的模式。例如 `autoEdit` 下的批准不会自动带入更严格的 `plan`。这避免从宽松模式切换到严格模式时仍带着旧的宽权限。[G1][G4]

Shell 分析比字符串前缀复杂：源码处理复合命令、shell wrapper、重定向、命令替换及解析失败；部分情况会将 allow 降为 ask，存在限制规则却无法安全解析时可直接 deny。[G2]

### 3.4 OpenCode V2：资源规则与异步待审批集合

当前 V2 配置使用 `permissions: [{ action, resource, effect }]`，动作名包括 `shell`、`edit`、`external_directory` 等。V1 的 `permission`、`bash`、`task` 配置不能直接套用。[O1]

同一资源的普通配置规则最后匹配生效；一个操作涉及多个资源时，任何一个 deny 则整体 deny，否则任何 ask 则审批，否则 allow。保存的授权不会覆盖已配置的 deny，另外还有只能收紧权限的强制 policy。[O1][O2]

`permission.ts` 是非常直接的异步审批实现：

1. 求值策略。
2. 需要审批时生成请求并放入 `pending` Map。
3. 发布 Asked 事件，执行协程等待 Deferred。
4. 客户端按 request ID 提交回复。
5. 回复解除等待；取消、关闭与清理移除待审批项。

`always` 把工具提出的授权 pattern 写入项目级数据库，再重新评估其他 pending 请求，允许已经被新规则覆盖的请求继续。[O2][O3]

需要区别“配置最后匹配”与“保存授权”：前者可以被后续配置规则覆盖，后者不会越过已生效的 configured deny。强制 policy 又是单独的收紧层。

当前网站说 reject 拒绝同会话的其他 pending；核对快照源码，其批量拒绝还要求 `source.messageID` 相同。本文按源码将它理解为同一会话、同一消息批次，不能据文档概括成一定取消整个会话所有审批。[O1][O2]

OpenCode 文档明确 shell 使用宿主文件系统、进程和网络权限，目录推断属于 best effort。V2 默认也未要求工作区外目录审批；有此要求必须显式配置 `external_directory`。[O1]

### 3.5 Pi：通过扩展实现审批

Pi 官方定位是最小可扩展 harness，默认不为每次工具调用弹审批框。官方 `permission-gate.ts` 示例在 `tool_call` 中检查危险 bash 模式，通过 `ctx.ui.select` 询问；无 UI 或用户拒绝时返回 `{ block: true, reason }`。[P1][P2]

`ExtensionRunner.emitToolCall` 依次执行 hook，遇到 block 即返回。当前文档还展示基于工具 annotations 的审批，以及 nested tool call 经过参数校验和相同拦截链。[P3][P4]

这种方式接入成本低，适合可定制工作流。但官方危险命令正则只是示例，不是完整的 shell 权限解析器。扩展自己持有宿主系统权限，能够直接执行代码，hook 不能限制恶意扩展自身。[P1][P4]

当前 Pi 另有 project trust，决定是否加载项目提供的配置、扩展等。项目信任、逐次工具审批、OS 隔离是三件不同的事。[P1]

### 3.6 Cline：按操作类别与按工具策略两种接口

编辑器 Auto Approve 文档按读文件、改文件、命令、浏览器和 MCP 分类。其“安全命令”判断包含模型填写的 `requires_approval` 标记，并非固定可信 allowlist，因此不能用它证明命令无副作用。[L1]

当前 SDK 文档则使用 `toolPolicies` 的 `enabled / autoApprove` 和宿主 `requestToolApproval` callback；未显式配置工具默认 enabled 且 auto-approved。拒绝会形成模型可见的拒绝结果，agent 可继续调整。[L2]

快照中的 Desktop approval adapter 还提供一种跨进程实现：写入带 session/call 身份的 request 文件，轮询 decision 文件，缺少 IPC 配置或超时返回未批准。它说明协议可以通过不同 transport 实现；文件轮询并非 rpi 必须采用的机制。[L3]

编辑器文档、兼容旧字段的 AutoApprovalSettings 和新 SDK 的演进不完全同步，本文不推断所有 Cline 前端具有相同默认权限。

## 4. rpi 的接入位置

当前代码已经有合适的执行边界：

- `rpi-agent/src/loop.rs::prepare_tool` 在 schema 校验后调用 `before_tool_call`。
- `ToolCallDecision` 已有 Allow 与 Block，Block 可设置 terminate。
- 真正调用工具之前，`execute_tool` 必须提交 `ExecutionFact::ToolStarted` 并收到确认。
- `SessionPolicy` 已负责包裹扩展 hooks；RunPort 使用有界请求与 oneshot 确认连接 Session owner。
- Session owner 的 select 循环能在 Run 等待时继续处理命令、取消和提交请求。
- 展示广播允许丢消息，恢复日志目前没有审批事实或待审批状态。

因此建议把策略、授权和 pending 请求归入 `rpi-harness`，公共请求/应答数据放入 `rpi-protocol`，CLI 仅负责显示和回复。Core 保留通用 allow/block hook 和执行屏障，无需理解终端、审批 UI、持久规则文件或管理员策略。

初期可以复用 `before_tool_call` 等待审批，不必立即给 Core 增加 Ask 枚举；Ask 是 Harness 内部决策，等待结束后仍转换为现有 Allow/Block。

但强制 gate 必须覆盖所有通过 Core 调度的内置、扩展、MCP 工具，不应只是用户可移除的普通扩展之一。它约束的是经过执行入口的调用；同进程扩展直接发起 I/O 仍属于受信任宿主代码。

## 5. 建议的协议和执行流程

### 5.1 请求与授权分别建模

以下为概念字段建议，并非已实现 API。

| 对象 | 建议字段 |
| --- | --- |
| ApprovalRequest | 独立 request_id；session_id / run_id / entry_id / call_id；工具来源与注册身份；最终参数或摘要；cwd；匹配规则及理由；所需执行权限；policy revision；允许的应答选项 |
| ApprovalResponse | request_id；decision；可选拒绝反馈；响应者身份 |
| Grant | 工具与来源；资源/参数范围；cwd/项目范围；执行权限；once/session/project/user 生命周期；模式限制；授予者与撤销信息 |

`call_id` 来自模型，可能在后续回合重用。沿用 rpi 当前 `(entry_id, call_id)` 调用身份，并增加独立审批 request ID。Session owner 应从权威 assistant 记录解析声明位置，而不是信任客户端传入的关联关系。

审批画面应展示准确的动作、目标资源和授权范围。提供“会话内允许同类操作”时，必须显示实际 pattern；不能把批准一次 `git status` 静默扩展为批准所有 `git` 或 `bash`。

### 5.2 执行流程

```text
完整 assistant 已提交
  → 工具注册检查与 schema 校验
  → 扩展前置检查 / 最终调用确定
  → 强制策略评估
      Deny  → 记录拒绝 → 合成工具错误 / 按语义停止
      Allow → 获得适用授权
      Ask   → 提交 ApprovalRequested → 发布 pending 快照与通知
                  → 等待回复 / 取消 / 超时
                  → 提交 ApprovalResolved 与本次授权依据
  → 再检查取消、策略版本及授权与调用的一致性
  → 提交 ToolStarted 并确认
  → 在配置的执行边界内调用工具
  → 提交 Raw / Final 结果
```

如果策略在等待期间变化，重新求值；不能继续消费旧授权。参数、目标、cwd、server 身份或执行权限发生变化也须重新校验。文件 diff 若作为批准依据，还应核对对应文件版本；路径规范化不能解决 symlink 竞态，需要工具级防护或 OS 执行边界。

### 5.3 等待不能阻塞 Session owner

Run future 可以等待审批 oneshot，但 owner 只登记 pending 和保存 reply sender，然后返回 select 循环。客户端通过新的 `SessionHandle::respond_approval` 类命令应答。

不要在 owner 处理请求的分支里等待用户，否则审批回复、cancel、close 都无法被消费，形成死锁。

可靠性分为三部分：pending Map 是当前权威状态；快照提供重连同步；广播只通知状态变化。日志保存请求和决策事实，用于审计与恢复判断。仅发一个 `ApprovalRequested` 展示事件是不够的。

## 6. 推荐的策略语义

以下是 rpi 建议，不是所有被调研项目的共同实现。

1. 强制限制独立于普通规则。管理员硬拒绝和执行能力上限不能被用户授权、缓存、扩展 Allow 或自动 reviewer 放宽。
2. 普通规则第一版采用明确的 `deny > ask > allow > default`，降低顺序配置导致的意外。若支持可覆盖的规则，应另设显式来源优先级，不隐式混入永久授权。
3. 区分“每次确认”的强制 Ask 和“尚未授权”的默认 Ask。会话 grant 可以解决后者，不能跳过前者。
4. 默认策略按工具来源与能力判断。工作区内已知读取工具可允许；文件写入、shell 和未知 MCP/扩展工具按 profile 询问。MCP annotations 和模型风险判断仅作提示，不能作为可信声明。
5. 无交互且没有外部审批通道时，Ask 明确拒绝；远程机器客户端可以有审批能力，不能简单用 `isatty` 判断。超时、断连与审批系统错误均不得隐式 Allow。
6. 审批模式与执行能力独立。`never` 表示不询问、拒绝未授权动作，不应表示无限权限。`read-only` 也不能只靠工具名称列表声称实现。

第一版应先支持“允许一次 / 本会话同范围允许 / 拒绝 / 取消运行”，以后再加项目或用户持久授权。拒绝当前调用可给模型反馈以便调整；取消运行应停止自动续轮，两者不要压成同一个 bool。

## 7. Shell、MCP 与扩展的边界

`bash` 可以绕过内置 read/edit/write 完成几乎所有文件或网络操作。因此“禁止 write、允许任意 bash”不能实现只读权限。

Shell 不能用 `starts_with("git")` 或一组危险命令正则做完整授权。需要考虑复合命令、管道、重定向、命令替换、环境变量、解释器、可执行文件路径、脚本内容与工作目录。即使 `cargo test` 看起来是测试，也会运行项目代码。允许它体现的是对项目代码执行的授权。

rpi 初期可以对 shell 使用完整命令与 cwd 的精确授权；只有能够保守分析的命令才生成可复用前缀。无法分析时询问完整调用，不自动推导宽泛 grant。此方案减少误批准，不构成 OS 隔离。

MCP 规则应绑定 server 身份和工具，而不只绑定可能冲突的展示名称。MCP 的 `readOnlyHint / destructiveHint` 是来源声明，按信任配置决定能否采用；stdio server 自身启动也具有宿主副作用，逐次 tools/call 审批不能覆盖 server 启动行为。

扩展、hooks 和工具内直接执行的 I/O 是宿主信任边界。若以后要运行不可信扩展，需要隔离扩展宿主或整个 harness，仅拦截模型工具调用不能实现这一点。

## 8. 持久化、取消与恢复

审批不是执行事实：ApprovalResolved(allow) 不能被当作 ToolStarted。批准后尚未开始就崩溃，不应推断工具已经产生副作用；ToolStarted 后无可确认结果，仍沿用现有副作用未知的恢复语义。

建议在 session facts 中增加审批请求/决议审计记录，并建立 pending 投影。当前日志明确只接受 schema v1，新增记录须设计旧日志兼容或版本迁移，不能只增加枚举就宣称格式兼容。

恢复策略沿用 rpi 当前原则：中断 Run 不自动继续或重放工具，未决审批过期，单次批准不因恢复重生；会话授权默认不跨新进程保留。以后如需恢复授权，应另立可验证且可撤销的持久 grant 语义。

取消与关闭需要解除所有等待、移除 pending、结算未启动工具。相同请求的相同回复可幂等处理，过期、冲突或跨会话回复应明确拒绝。新增 grant 后可重新评估相关 pending，但每个原始调用仍须单独检查是否落在范围内。

审计记录保留 actor、规则来源、授权范围和实际执行依据；参数可能含凭据，应定义展示与落盘的脱敏方式。审计字段不应未经选择地全部放入模型上下文。

## 9. 分阶段落地

| 阶段 | 内容 | 完成依据 |
| --- | --- | --- |
| 第一阶段 | Harness 强制 gate、Allow/Deny/Ask、once/session、pending 快照、Handle 应答、CLI 展示与无交互拒绝、审批审计与中断恢复 | 所有经 Core 调度的工具均经过 gate；等待时查询/取消/关闭可用；广播丢失可重同步；未批准无工具执行副作用 |
| 第二阶段 | 持久规则、来源与项目信任、撤销、规则诊断、有限 shell 分析、MCP server 授权范围 | 可解释哪条规则生效；已有 grant 不越过新限制；未知语法不被宽前缀误批准 |
| 第三阶段 | 文件系统/网络执行隔离、按动作请求最小增量权限、可插拔 reviewer | 通过系统访问验证隔离边界；提权重试重新审查；reviewer 不扩大宿主上限 |

建议的关键行为验证包括：拒绝后的文件/进程副作用为零；审批前后存储故障阻止工具启动；取消/断连/超时不会卡住；重复与迟到回复不能误批准其他调用；工具 ID 重用、参数变化和 policy revision 变化使旧授权失效；复合 shell 不能借安全子命令获得整体授权；未知 MCP 注解不能自动变成允许。

本次仅新增调研文档，没有实现上述 API 或修改运行时行为。

## 10. 主要来源

### Codex

- [C1 — 官方 Agent approvals & security](https://learn.chatgpt.com/docs/agent-approvals-security)
- [C2 — 工具审批编排源码](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/core/src/tools/orchestrator.rs)；[集中审批与 reviewer 路由](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/core/src/tools/approvals.rs)
- [C3 — AskForApproval 定义](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/protocol/src/protocol.rs#L1164)
- [C4 — 命令审批请求](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/app-server-protocol/schema/typescript/v2/CommandExecutionRequestApprovalParams.ts)；[应答类型](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/app-server-protocol/schema/typescript/v2/CommandExecutionApprovalDecision.ts)
- [C5 — 会话授权缓存](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/core/src/tools/sandboxing.rs#L80)
- [C6 — 官方 Rules 文档](https://learn.chatgpt.com/docs/agent-configuration/rules)
- [C7 — 官方 Auto-review 文档](https://learn.chatgpt.com/docs/sandboxing/auto-review)

### Claude Code

- [A1 — 官方 Permissions 文档](https://code.claude.com/docs/en/permissions)
- [A2 — Agent SDK 权限求值顺序与模式](https://code.claude.com/docs/en/agent-sdk/permissions)
- [A3 — Agent SDK 审批和用户输入](https://code.claude.com/docs/en/agent-sdk/user-input)

### Gemini CLI

- [G1 — 官方 Policy engine 文档](https://geminicli.com/docs/reference/policy-engine/)
- [G2 — PolicyEngine 源码](https://github.com/google-gemini/gemini-cli/blob/47337ee168e88a99efc7a3f88fefcb539156d9e6/packages/core/src/policy/policy-engine.ts)
- [G3 — TOML loader 与 tier 定义](https://github.com/google-gemini/gemini-cli/blob/47337ee168e88a99efc7a3f88fefcb539156d9e6/packages/core/src/policy/toml-loader.ts#L218)
- [G4 — 调度器策略检查与确认结果更新](https://github.com/google-gemini/gemini-cli/blob/47337ee168e88a99efc7a3f88fefcb539156d9e6/packages/core/src/scheduler/policy.ts)

### OpenCode

- [O1 — 官方 V2 Permissions 文档](https://opencode.ai/docs/permissions/)
- [O2 — Permission 服务、pending、Deferred 和回复](https://github.com/anomalyco/opencode/blob/9a82d6927689550918da57d84fcde1e125deba52/packages/core/src/permission.ts)
- [O3 — 项目级保存授权](https://github.com/anomalyco/opencode/blob/9a82d6927689550918da57d84fcde1e125deba52/packages/core/src/permission/saved.ts)

### Pi

- [P1 — 官方安全文档](https://github.com/earendil-works/pi/blob/80067c0a3d8a25ed9f67bad4bb0c0e3e14176434/packages/coding-agent/docs/security.md)
- [P2 — permission-gate 扩展示例](https://github.com/earendil-works/pi/blob/80067c0a3d8a25ed9f67bad4bb0c0e3e14176434/packages/coding-agent/examples/extensions/permission-gate.ts)
- [P3 — ExtensionRunner](https://github.com/earendil-works/pi/blob/80067c0a3d8a25ed9f67bad4bb0c0e3e14176434/packages/coding-agent/src/core/extensions/runner.ts#L1262)
- [P4 — 扩展、工具 annotations 与嵌套工具调用](https://github.com/earendil-works/pi/blob/80067c0a3d8a25ed9f67bad4bb0c0e3e14176434/packages/coding-agent/docs/extensions.md)

### Cline

- [L1 — 编辑器 Auto Approve 文档](https://docs.cline.bot/features/auto-approve)
- [L2 — SDK 权限处理文档快照](https://github.com/cline/cline/blob/6e5075d51d5a4237f11b058e8500a24b58ab5366/docs/sdk/guides/permission-handling.mdx)
- [L3 — Desktop tool approval adapter](https://github.com/cline/cline/blob/6e5075d51d5a4237f11b058e8500a24b58ab5366/sdk/packages/core/src/runtime/tools/tool-approval.ts)
