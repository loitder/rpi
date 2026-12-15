# rpi 整体架构

本文描述当前代码的组件职责与数据归属。使用方式见各 crate 的 README，循环细节见[Agent 状态机](rpi-agent-state-machine-design.md)。

## 1. 组件与生命周期

```mermaid
flowchart TD
    App[CLI / SDK] --> Runtime[Runtime]
    Runtime --> Session[Session]
    Session --> History[历史、分支与存储]
    Session --> Execution[本次 Run 的执行接入]
    Execution --> Agent[Agent]
    Agent --> Loop[AgentLoopDriver::agent_loop]
    Loop --> Model[模型 Client]
    Loop --> Tools[工具]
```

Runtime 注册并持有多个 Session 任务，协调创建、恢复和关闭。应用通过 SessionHandle 提交任务、查询状态和接收结果。同一 Session 同时执行一个 Run，不同 Session 可以独立运行。

当前 Harness 在每次 Run 开始时，从会话的历史投影、模型配置和工具创建临时 Agent；取消令牌、hook、观察者和提交端点通过 AgentLoopRequest 绑定。Run 结束后释放该 Agent，后续 Run 的历史仍由 Session 重建。实现见 [`execution.rs`](../crates/rpi-harness/src/execution.rs)。

独立使用 rpi-agent 时，调用方可以保留同一个 Agent，多次 prompt 自动复用其内存历史。每次 await prompt 是一个 Run；一个 Run 包含若干 Step，每个 Step 是一次模型生成尝试（含步内瞬态重试）及其可选工具批次。

## 2. crate 分工

| crate | 职责 |
| --- | --- |
| rpi-ai | 模型协议、HTTP / SSE、消息转换和流聚合 |
| rpi-agent | 内存状态、通用执行循环、工具调度、输入队列、hooks 和执行事件 |
| rpi-protocol | SessionId / RunId / EntryId、输入、结果和展示事件的数据契约 |
| rpi-harness | Session、历史提交与恢复、上下文压缩、资源、内置工具和 MCP 接入 |
| rpi-cli | 配置加载、print / REPL / TUI、会话切换和结果展示 |

依赖方向：Agent 使用 AI；Harness 组合 Agent、AI 与 Protocol；CLI 调用 Harness。Protocol 不依赖执行组件。内置、扩展和 MCP 工具共用 Core 的工具接口与执行屏障。

## 3. 一次执行怎么推进

```text
Session 接受输入并返回 RunId
  → 从当前分支构造工作投影
  → 创建 Agent，绑定本次执行依赖
  → PreparingStep → Generating → [ExecutingTools] → FinishingStep
          ↑                                              │
          └──────── Next(PreparingStep(...)) ─────────────┤
                                                         └─ Terminal(result)
  → Session 记录最终结算
  → wait 返回结果
```

执行提交贯穿循环，不等到运行结束才统一存盘。完整消息、工具开始和 raw/final 结果都先由 Session 确认，之后才能推进依赖这些事实的操作。Terminal 结束 Core 循环；Session 完成最终结算后，wait 才返回。提交失败通过错误通道返回，不能伪造成功结果。

## 4. 数据归属与恢复

| 数据与操作 | 所有者 |
| --- | --- |
| 完整历史、分支、当前游标、摘要、已接受输入 | Session |
| 模型、参数、system prompt、工具和资源配置 | Session 的执行环境 |
| 存储写锁、JSONL 提交、尾部修复和恢复 | Session |
| 当前 Run 的取消、待消费输入和完成结果 | Session 与本次执行接入 |
| 工作历史、待执行工具、当前阶段与重试计数 | 本次 Agent 和循环 |

Session 的可靠记录是恢复依据。Agent 的工作上下文是当前分支投影；模型输入是转换后的临时副本。输入接受、模型草稿、文本增量和工具进度都不等同于历史提交。

存储失败后停止新副作用，并等待已启动工具收尾。崩溃恢复会检查工具开始与结果的配对，保留 Interrupted 状态，不自动重放工具。分支与压缩改变活动上下文，保留原始日志，不回滚文件修改。

## 5. 运行中控制与展示

Session 所有者通过 select 交替处理应用命令、Core future 和提交请求，因此等待模型或工具期间仍可响应输入、取消和查询，不会整体借用 Session 等待 Core 返回。

| 操作 | 行为 |
| --- | --- |
| submit | 空闲时启动新 Run；忙时拒绝 |
| steering | 在安全边界优先进入当前 Run 的后续 Step |
| follow-up | 没有 steering 和工具自动续步时进入当前 Run 的后续 Step |
| cancel | 请求停止，等待已启动工作完成必要收尾 |
| wait | 等待指定 Run 的最终结算 |

两类输入队列都不抢占正在执行的工具批次，也不因空闲入队自动启动执行。CLI 在空闲时把普通文本作为 submit，运行中则作为 steering。

执行提交与展示是两条路径：ExecutionSink 必须等待确认，失败阻止后续工作；Harness 的展示事件使用有界广播，消费者可能滞后，可通过快照和最终结果重新同步。Core 的 EventSink 仍按顺序 await，CLI 的显示速度不决定存储提交是否成功。

## 6. 源码入口

| 文件 | 作用 |
| --- | --- |
| [`session/owner.rs`](../crates/rpi-harness/src/session/owner.rs) | 会话命令、运行推进与提交确认 |
| [`session/state.rs`](../crates/rpi-harness/src/session/state.rs) | 会话事实、分支与状态约束 |
| [`session/persistence.rs`](../crates/rpi-harness/src/session/persistence.rs) | JSONL、写锁、同步和尾部修复 |
| [`projection.rs`](../crates/rpi-harness/src/projection.rs) | 历史投影与摘要边界 |
| [`execution.rs`](../crates/rpi-harness/src/execution.rs) | 单次 Agent 装配、执行端点与 RunReport |
| [`runtime.rs`](../crates/rpi-harness/src/runtime.rs) | 多会话注册与关闭 |
| [`loop.rs`](../crates/rpi-agent/src/loop.rs) | AgentLoopRequest、四阶段执行与工具收尾 |
