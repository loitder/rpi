# rpi-agent loop 状态机设计

> 状态：已实现。日期：2026-12-08。执行入口与四阶段状态循环见 [`loop.rs`](../crates/rpi-agent/src/loop.rs)，决策与生命周期回归测试见 [`state_machine.rs`](../crates/rpi-agent/tests/state_machine.rs)。
> 整体职责与数据归属见 [rpi 整体架构](architecture.md)，公开接口见 [Agent 使用说明](../crates/rpi-agent/README.md)。内部由 AgentLoopPhase、AgentLoopPreparation 与 AgentLoopTransition 表达阶段、准备计划和转换。

## 1. 整体结构

Session 管理会话；执行循环推进工作。一次循环调用称为 Run，其中每轮称为 Turn；以下表示执行过程，不是对象嵌套关系。输入消费沿用当前 rpi / Pi 的语义。

```text
Session 投影历史 → 创建本次 Agent → 启动执行循环（Run）

    PreparingTurn → Generating → [ExecutingTools] → FinishingTurn
          ↑                                               │
          └──────────── Next(PreparingTurn(...)) ──────────────────┤
                                                          └─ Terminal(result)
```

- **Session**：维护输入队列和共享历史，同一 Session 同时执行一个 Run。
- **Run**：处理起始输入及 steering / follow-up，直到无后续工作或被终止，再将结果交回 Session。
- **Turn**：一次请求准备、模型生成尝试、可选工具批次及本轮收尾，不等同于一条用户输入。
- **Decision**：决定开始下一轮或结束 Run；终止由 `Terminal` 表达，无需增加 `Finished` 阶段。

## 2. 四个执行阶段

| Phase | 职责 | 正常出口 |
| --- | --- | --- |
| `PreparingTurn` | 根据本轮来源准备输入，执行准备 hook，构造请求 | `Generating` |
| `Generating` | 调用模型、转发流，接收并提交完整 assistant 回复 | 有工具调用进入 `ExecutingTools`，否则进入 `FinishingTurn` |
| `ExecutingTools` | 调度工具批次，处理并提交结果，等待已启动工具收尾 | `FinishingTurn` |
| `FinishingTurn` | 执行本轮收尾、finish hook 和 TurnEnd，决定重试、续轮或结束 | `Next(PreparingTurn(...))` 或 `Terminal(result)` |

hook、流增量、事件发送和提交屏障属于阶段内部操作。工具并发和进度由工具执行层管理，执行前策略由 before_tool_call hook 提供。

## 3. 状态流转

```mermaid
stateDiagram-v2
    state decision <<choice>>
    state "Run 结束" as Terminal

    [*] --> PreparingTurn: 输入校验及运行启动完成
    PreparingTurn --> Generating: 请求就绪
    Generating --> ExecutingTools: 完整回复已接收且有工具调用
    Generating --> FinishingTurn: 无工具调用 / 普通失败 / 取消
    ExecutingTools --> FinishingTurn: 批次及必要收尾完成
    PreparingTurn --> FinishingTurn: 本轮已开始后准备失败或取消
    FinishingTurn --> decision
    decision --> PreparingTurn: Next(PreparingTurn(...))
    decision --> Terminal: Terminal(result)
    Terminal --> [*]
```

上图表示常规路径。入口校验失败不启动 Run；本轮开始前的取消或准备失败直接终止。提交屏障失败在必要工具收尾后直接终止，跳过 finish hook、TurnEnd 和重试。

### Next：开始下一轮

| Reason | 触发条件 | 下一轮准备 |
| --- | --- | --- |
| `Steering` | 当前 Run 收到追加指令 | 追加选中的 steering 输入 |
| `ToolResults` | 工具结果非空，且并非全部 terminate | 使用已提交的工具结果继续 |
| `FollowUp` | 无 steering 和工具自动续轮，且存在排队输入 | 将选中的 follow-up 作为同一 Run 的下一轮输入 |
| `Hook` | hook 明确要求继续，且没有其他续轮原因 | 使用当前上下文继续 |
| `Retry` | 模型流失败，且重试策略允许 | 从已提交历史重新准备请求 |

Next 同时携带所需输入或准备计划，不能只返回原因后丢失已选中的消息。多个续轮条件合并为一次后续请求。

初始轮和 Retry 跳过 `prepare_next_turn`；其余续轮执行该 hook。Retry 不重复追加输入、不消费队列，但仍具有新的 TurnStart / TurnEnd 生命周期。

### Terminal：结束当前 Run

| Reason | 含义 |
| --- | --- |
| `Completed` | 当前任务完成，无续轮条件 |
| `EndedByHook` | finish_turn hook 明确要求结束 |
| `Cancelled` | 已响应取消并完成必要收尾 |
| `Err(error)` | 无法继续，保留具体错误及错误来源 |

Terminal 的载荷为 Result<RunOutcome, AgentError>；前三种结果为 Ok(RunOutcome)，失败为 Err。返回 Terminal 后，完成运行级收尾：附加本次已接收消息、清除运行标记、更新错误、投递 AgentEnd，再把控制权交回 Session。提交错误不能被后续通知错误覆盖。

## 4. 决策顺序

`FinishingTurn` 按以下顺序产生 Decision：

1. 处理本轮错误，优先保留提交失败；普通路径执行 finish hook 和 TurnEnd。
2. 本轮失败时，按既有错误分类处理取消；仅允许符合策略的模型流失败进入 Retry，其他失败终止。
3. 本轮成功时，先处理取消，再处理 hook End。
4. 允许续轮时，按 `Steering → ToolResults → FollowUp → Hook` 选择原因；均不满足则 Completed。

重试 hook 自身失败直接终止；成功返回后先检查取消，再解释重试决定。普通失败不能因 hook 返回 Continue 而变成成功。

## 5. Session 与 Run 的交界

```text
Session
 └─ Run：AgentStart
      ├─ Turn 1：模型 → 工具批次
      ├─ Turn 2：消费 steering，或根据工具结果继续
      ├─ Turn 3：当前工作可结束时，消费 follow-up
      └─ 无后续工作 → Terminal(Completed) → AgentEnd → 返回 Session
```

图中 Turn 数量仅作示例。消费 steering / follow-up 都不新建 RunId，也不提前发送 AgentEnd；每个后续 Turn 仍有自己的 TurnStart / TurnEnd。

| 输入 | 调度方式 |
| --- | --- |
| 新用户任务 | Session 启动一个 Run |
| steering | 当前 Turn 的完整工具批次结束后优先消费，进入同一 Run 的下一 Turn |
| follow-up | 当前 Run 无 steering 和工具自动续轮、原本可以结束时消费，进入同一 Run 的下一 Turn |

两类队列均不抢占正在执行的工具批次，也不因入队自动启动空闲 Run。取消、失败或 hook End 不自动消费后续队列；没有可消费输入时，Run 返回，不驻留等待。

运行入口保持现有规则：prompt 追加 steering，不消费 follow-up；内部从已有上下文启动若以 assistant 结尾，先取 steering，再取 follow-up，均为空时报错。准备后续 Turn 时，已选中非空 steering 则不再补查，否则在准备 hook 完成后补查一次。

这里保留当前 rpi / Pi 的语义：follow-up 表示延后消费，不表示必须创建新 Run。需要独立 RunId 的新任务属于 Session 调度。

**术语口径**：本文 Turn 与 Pi 一致，指一次模型响应及其工具批次；Codex 的 turn 通常覆盖一次用户请求的多次模型 / 工具调用，更接近本文 Run。`Session → Run → Turn` 是 rpi 的明确约定，不是所有 harness 的统一命名。

参考：[Pi 队列语义](https://github.com/badlogic/pi-mono/blob/67ebaa97bd652f58c05c95e925783443cfd284ad/packages/agent/src/types.ts#L282)、[Pi follow-up 循环](https://github.com/badlogic/pi-mono/blob/67ebaa97bd652f58c05c95e925783443cfd284ad/packages/agent/src/agent-loop.ts#L310)。

## 6. 运行数据与关键约束

- **messages**：复用 AgentState 中的工作上下文，Run 借用；接入 Harness 时，会话提交事实以 SessionState 为准。本次已接收消息另作返回记录，不维护第二份可独立修改的历史。
- **step_count**：每启动一次模型调用加一，包含重试；与宿主统计的请求准备次数 model_requests 区分。
- **retry_count**：记录连续模型重试次数，成功回合后清零。
- **phase data**：请求、工具批次和本轮结果放在相应阶段中；取消令牌等独立信息单独保存，避免依赖组合 flags 推断阶段。
- **完整响应**：partial 不提交为正常 assistant，也不执行其中的工具调用。
- **提交与配对**：先通过屏障再写历史或启动依赖工作；assistant 已接收后的普通失败仍需处理其工具结果配对。
- **取消与失败**：等待已启动工具完成必要收尾，不通过立即退出丢弃 future；保留现有工具事件、结果顺序及错误优先级。

实现采用显式异步状态循环，执行器为 AgentLoopDriver，阶段及其数据由 AgentLoopPhase 表达。Harness 的 Runtime 只负责会话注册和任务关闭，Core 私有执行器的名称属于实现细节。恢复依据是 Session 已提交事实，不序列化循环阶段或在途 future。

验证重点是四阶段正常路径、各类 Next / Terminal、重试不重复输入、取消及提交失败的特殊出口，以及 steering / follow-up 在同一 Run 内的消费优先级。
