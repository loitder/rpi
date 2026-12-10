# 三档权限模型：人工审批、自动审查与完全访问

调研日期：2026-12-09。针对截图中的“请求批准 / 帮我批准 / 完全访问权限”，核对官方文档、公开源码及 rpi 当前工作区。本文只提出设计，不修改运行时。现有工作区包含未提交的审批实现，以下“已具备”指静态阅读该工作区，不代表已发布或经过本轮运行验证。

## 结论与截图对应

可以实现。三个菜单项适合做产品预设，内部应拆开建模：执行边界、规则求值、审批者、授权生命周期。不要只用一个权限高低枚举承担所有语义。

OpenAI 官方说明，“请求批准”与“帮我批准”保留相同的工作区沙箱边界，改变的是审批者；自动 reviewer 可以批准具体的越界动作，但选择该模式本身不扩大沙箱。[1][2]

| 菜单项 | 日常执行边界 | 需要审批时 | 关键区别 |
| --- | --- | --- | --- |
| 请求批准 | 工作区权限配置；网络按单独规则控制 | 用户审批 | 不是每个工具都询问；已有权限的调用直接执行 |
| 帮我批准 | 与上一档相同 | 独立 reviewer 评估具体动作、用户授权与风险 | 不是直接允许全部默认 Ask；已获权限的调用不一定经过 reviewer |
| 完全访问权限 | 移除本地沙箱限制，以宿主用户权限执行 | 一般不再发起常规审批，强制限制仍可存在 | 不会获得操作系统原本未授予的权限，也不覆盖组织强制要求 |

“完全访问”是否允许显式 ask、管理员 deny 等例外，必须由产品明确。rpi 建议强制 deny 和必须人工确认始终有效；不要承诺超出实际实现的“任何操作都不受限”。

## 主流 harness 怎么区分、怎么实现

| 项目 | 模式与规则 | 实现结构与可借鉴点 |
| --- | --- | --- |
| Codex | permission profile / sandbox、approval policy、approvals reviewer 分离。`on-request` 决定触发审批，`auto_review` 决定审批者；`never` 本身不解除沙箱 | `tools/orchestrator.rs` 编排审批、沙箱执行和越界重试；`tools/approvals.rs` 集中路由不同审批类型；`guardian/` 执行独立审查。提权重试需要符合新权限范围的审查。[2][3][4] |
| Claude Code | `default` 人工确认；`acceptEdits` 预先允许编辑；`auto` 使用第二个模型 classifier；`dontAsk` 拒绝本来要询问的调用；`bypassPermissions` 广泛跳过普通审批，但有强制例外 | 权限模式与 Bash sandbox 分离。SDK 的 `canUseTool` 处理未决调用，不能当作每个工具必经的检查；先被模式或规则允许的调用可能不到回调。这里核验的是官方文档，未核验闭源内部执行器。[5][6] |
| Gemini CLI | 策略结果 `allow / deny / ask_user`；模式含 `default / autoEdit / plan / yolo`；规则按来源层级和 priority 求值 | `PolicyEngine` 做调用检查，scheduler 等待确认并更新策略；shell 额外分析复合命令与重定向；sandbox 独立配置，可使用 Seatbelt 或容器等。`autoEdit` 和 `yolo` 不能等同独立风险 reviewer。[7][8][9] |
| OpenCode V2 源码快照 | `action / resource / effect`；普通覆盖规则使用最后匹配；保存授权作为 fallback，只解决未决 ask | `permission.ts` 维护 pending Map 和 Deferred，reply 支持 once、always、reject；`permission/policy.ts` 分开 override 与 fallback。多资源结果取 `deny > ask > allow`，不要与单资源规则的最后匹配语义混淆。[10][11] |
| Pi | 默认依赖宿主用户权限；扩展可以在 `tool_call` 阻断，并调用 UI 询问 | 官方 permission-gate 示例检查少量危险 Bash 模式，无 UI 时阻断匹配调用。这只是扩展示例，不是完整风险分类器或 OS 沙箱。[12][13] |

这些项目都可能提供 Allow / Ask / Deny，但冲突求值并不统一：rpi 当前为 deny 优先；Gemini 主要按层级与 priority；OpenCode 的普通覆盖层是最后匹配。不能把一种求值顺序当成行业通用规则。

源码链接固定到既有调研所用快照，避免分支漂移；不保证对应稳定发行版。Gemini 官方 policy 文档当前对 tier 的文字、表格和示例有不一致，产品配置应以目标版本核验。[7]

## 自动审查如何判断

Codex 的 Auto-review 处理原本需要审批的请求，例如 shell 提权、命中 prompt 规则、受限网络目标、工作区外写入及需要审批的 MCP 调用。reviewer 接收精确动作和精简上下文，也可以进行只读检查。它不使用主 agent 的隐藏推理。[2]

公开实现把 reviewer 放进受限的独立审查 session，固定为只读执行边界和 `approval_policy = never`，关闭非必要能力；没有可用审查组件不能被解释为自动允许。审查 session 还可以复用，以减少重复上下文开销。[4]

rpi 建议把判断输入拆成三类，避免只看工具名：

- **实际作用**：读、写、删除、执行项目代码、联网、向外发送数据、修改权限，影响哪些路径、目的地址和系统。
- **用户授权**：用户是否授权该操作、授权的是目标还是具体副作用、范围是否覆盖这次请求。来自仓库、网页、工具输出的文字是证据，不自动成为授权。
- **损害和可恢复性**：是否涉及凭据、生产环境、不可逆删除、大范围改动、外发私有数据，以及能否验证恢复路径。

例如 `cargo test` 会执行项目和依赖代码，不能因为名字含 test 就认定只读；`curl` 的风险取决于目标、方法、发送的数据和凭据；修改工作区文件也可能影响部署脚本。可以证明的资源边界由执行器保证，无法静态证明的动作由审批策略保守处理。

建议 reviewer 输出受 schema 约束的 `allow / deny / ask_human`、理由和证据引用。风险等级可作为说明，执行器只消费校验后的决策。超时、输出无法解析或模型不可用属于审查失败，不能隐式 Allow，也不要伪装成已证实的危险行为；有人工通道则回退，否则返回明确拒绝。

这是 rpi 建议的协议，不是对各产品 reviewer 输出 schema 的复刻。自动 reviewer 可能误判，不能替代沙箱。

## rpi 已具备什么、还缺什么

| 部分 | 当前工作区 | 三档模式所需增量 |
| --- | --- | --- |
| 强制审批入口 | `session/approval.rs::authorize`；实际启动前消费一次性 permit | 保留现有入口，新增 reviewer 路由 |
| 策略 | `permissions/policy.rs`：显式 deny > ask > allow；默认允许已识别的工作区读取 | 增加预设配置；区分普通 Ask 与必须人工确认 |
| 模式 | `ApprovalMode::{Ask,Never,AutoApprove}` | 独立建模 reviewer、执行边界及未决调用处理 |
| 异步协议 | pending、响应、超时、取消、会话 grant 和审计 | reviewer 在 owner 之外异步运行，通过 owner 验证并提交决议 |
| 授权绑定 | 工具注册身份、完整调用、解析目标、cwd 相关 scope；启动前复核 | 将实际申请的执行权限、策略版本、审查来源纳入授权依据 |
| 本地执行 | Bash 直接 `Command::new("bash")`，继承环境，以宿主用户权限运行 | 引入受限 tool runner，实施文件系统、网络、子进程边界 |
| MCP / 扩展 | 来源与注册身份参与审批；宿主代码直接 I/O 仍受信任 | 独立配置 server 启动权限、远程工具动作权限及不可信扩展隔离 |

代码入口：

- [`permissions/mod.rs`](../crates/rpi-harness/src/permissions/mod.rs)
- [`permissions/policy.rs`](../crates/rpi-harness/src/permissions/policy.rs)
- [`permissions/resource.rs`](../crates/rpi-harness/src/permissions/resource.rs)
- [`session/approval.rs`](../crates/rpi-harness/src/session/approval.rs)
- [`tools/bash.rs`](../crates/rpi-harness/src/tools/bash.rs)
- [`rpi-protocol/src/approval.rs`](../crates/rpi-protocol/src/approval.rs)

现有 `AutoApprove` 是对可解析的默认未决调用放行，不包含独立 reviewer，且不能越过显式 ask / deny；`Never` 则把仍需审批的调用拒绝。二者都不能直接改 UI 名称冒充“帮我批准”或完整的“完全访问”预设。

当前文件路径规则只覆盖可识别的内置文件工具，不约束 Bash 内部访问。只批准某个 `git` 前缀、限制 cwd、隐藏 write 工具，都不能保证进程无法访问工作区外文件。

## 建议的内部模型与执行流程

UI 保留三档，内部配置独立维度。下面仅为概念结构，不是现有 API：

```text
PermissionPreset = AskForApproval | ApproveForMe | FullAccess

ExecutionProfile = WorkspaceRestricted | HostAccess
ApprovalReviewer = Human | AutoReview
UnresolvedAction = Review | Deny | Allow
RuleEffect       = Allow | Ask | Deny
ApprovalTarget   = ConfiguredReviewer | HumanRequired
GrantLifetime    = Once | Session
```

`UnresolvedAction` 表示规则和现有授权仍未解决的调用如何处理；`FullAccess` 可展开为 HostAccess + Allow，仍先应用强制规则。`ApprovalTarget` 避免把现有显式 Ask 静默变成可被自动审查消除的人工检查。管理员能力上限另行检查，不能被用户批准或 reviewer 扩大。

```text
主 agent 提出调用
  → 完成工具身份、参数校验与扩展前置处理
  → 检查强制限制 + 当前权限配置 + 规则 + 适用 grant
      Deny  → 拒绝
      Allow → 记录决议并签发精确 permit
      Ask   → HumanRequired ? 人工 : 当前配置的 reviewer
                 → 异步等待，owner 继续处理查询、取消、关闭
                 → 校验回复与本次调用的一致性，记录审查来源和理由
                 → 记录决议并签发精确 permit
  → 启动前复核参数、注册、目标、权限范围、取消状态
  → 记录 ToolStarted
  → tool runner 在获准的执行边界内运行
```

批准范围扩大、参数改变或提权重试必须重新授权。自动审查第一版只批准本次精确调用，不自动生成宽泛的会话 grant。当前 Session 策略不可变，可先通过新建 Session 应用预设；如果支持运行中切档，需要增加 policy revision、撤销不兼容的 grant/permit 并重新求值 pending，不能仅切换菜单文案。

当前 `prepare_authorization` 在未启用审批通道时直接把 Ask 转为 Deny。接入 reviewer 时要把“具备自动审查能力”和“具备人工 UI 通道”分开判断；无 UI 也可以自动审查，只有需要人工回退却没有通道时才拒绝。reviewer 自身应使用独立的受限上下文，不能继承主 agent 的完全访问执行权限或再次触发递归审批。

审查来源应有独立字段或等价事实：rule、human、reviewer，附配置版本与理由。自动批准也应可审计，审计写入失败仍不得启动工具。

## 沙箱如何落地

建议先针对目标平台实现一个可靠后端，再扩展跨平台。macOS 可以参考 Seatbelt，Linux 可以参考 bubblewrap 加所需的内核限制或使用容器；Windows 需要独立后端。Codex 的平台支持并不意味着 rpi 可以直接复用其全部代码或默认策略。[3][8]

应注意执行范围：

1. **文件工具和 Bash 必须受到一致约束。** rpi 内置读写当前在宿主进程执行；只沙箱 Bash 后，不能声称所有工具都已隔离。可以把本地工具放入受限 runner，宿主保留日志、模型连接和控制通道。
2. **网络限制覆盖子进程。** 只设置 HTTP 代理环境变量不足以阻止直接 socket；要结合执行边界强制限制出网，再按需提供受控代理和目的地址授权。
3. **区分网络出口。** 模型 API、联网搜索、宿主连接器、远程 MCP 和 Bash 的网络不是同一条执行路径。限制 Bash 出网不代表限制远程 MCP 的服务端副作用。[3]
4. **扩展信任独立处理。** 不可信扩展若能在 owner 进程直接 I/O，就可绕开模型工具 gate；应隔离扩展宿主或明确只接受受信任代码。

不要对未知 shell 语法推导宽泛授权。第一版继续使用完整命令与 cwd 的精确审批；后续即使引入 shell AST，也不能靠静态分析证明任意脚本的全部副作用。

## 分阶段实施建议

1. **审批者与预设建模**：保留已有 gate、pending、permit、审计；加入独立 reviewer 与来源记录。可以先提供“自动审查”能力，但必须说明尚无 OS 隔离，不能展示与截图相同的工作区安全承诺。
2. **本地工具执行隔离**：实现文件和进程 runner、默认工作区配置、受控出网、精确提权授权及执行前复核。完成这一阶段后，三档模式才具有截图所体现的执行语义。
3. **授权体验完善**：有限 shell 分析、持久规则、模式切换与撤销、MCP server 信任、规则诊断与跨平台后端。

验收至少覆盖：未经允许写工作区外文件没有副作用；Python/Bash/子进程不能绕过文件或网络限制；复合 shell 不能借安全前缀整体放行；批准后改参数或提权必须重审；取消/超时/审查失败不会放行；显式强制拒绝不可被 reviewer 覆盖；从宽松切到严格模式不能保留宽授权。

## 来源

以下文档和源码在本次调研中实际读取。官方网页会变化，快照源码以链接中的 commit 为准。

1. [OpenAI：Permission modes](https://learn.chatgpt.com/docs/permission-modes)
2. [OpenAI：Auto-review](https://learn.chatgpt.com/docs/sandboxing/auto-review)
3. [OpenAI：Agent approvals & security](https://learn.chatgpt.com/docs/agent-approvals-security)、[Permission profiles](https://learn.chatgpt.com/docs/permissions)、[Sandboxing](https://learn.chatgpt.com/docs/sandboxing)
4. Codex 快照 `b87f9efa2681b116e530475615bf783bd6a5f6da`：[orchestrator.rs](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/core/src/tools/orchestrator.rs)、[approvals.rs](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/core/src/tools/approvals.rs)、[guardian/decision.rs](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/core/src/guardian/decision.rs)、[guardian/review.rs](https://github.com/openai/codex/blob/b87f9efa2681b116e530475615bf783bd6a5f6da/codex-rs/core/src/guardian/review.rs)
5. [Claude Code：选择权限模式（官方繁体中文）](https://code.claude.com/docs/zh-TW/permission-modes)
6. [Claude Agent SDK：Permissions](https://platform.claude.com/docs/en/agent-sdk/permissions)
7. [Gemini CLI：Policy engine](https://geminicli.com/docs/reference/policy-engine/)
8. [Gemini CLI：Sandboxing](https://geminicli.com/docs/cli/sandbox/)
9. [Gemini PolicyEngine 源码快照](https://github.com/google-gemini/gemini-cli/blob/47337ee168e88a99efc7a3f88fefcb539156d9e6/packages/core/src/policy/policy-engine.ts)
10. [OpenCode V2 permission.ts 源码快照](https://github.com/anomalyco/opencode/blob/9a82d6927689550918da57d84fcde1e125deba52/packages/core/src/permission.ts)
11. [OpenCode V2 permission/policy.ts 源码快照](https://github.com/anomalyco/opencode/blob/9a82d6927689550918da57d84fcde1e125deba52/packages/core/src/permission/policy.ts)
12. [Pi Security 文档快照](https://github.com/earendil-works/pi/blob/80067c0a3d8a25ed9f67bad4bb0c0e3e14176434/packages/coding-agent/docs/security.md)
13. [Pi permission-gate 扩展示例快照](https://github.com/earendil-works/pi/blob/80067c0a3d8a25ed9f67bad4bb0c0e3e14176434/packages/coding-agent/examples/extensions/permission-gate.ts)
