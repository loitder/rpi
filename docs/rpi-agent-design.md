# rpi-agent 设计

> 状态：Core 已实现，使用方式见 [`rpi-agent` README](../crates/rpi-agent/README.md)。职责与 `pi-agent-core` 对齐，Rust 接口不要求逐项兼容。
> 整体架构：[会话、执行循环与数据归属](architecture.md)。独立 Core 可复用同一个 Agent；Harness 当前每次 Run 从会话投影创建 Agent。
> 参考：Pi 提交 [`800bd82733d8`][pi-agent]；以下类型是结构示意，省略构造器、派生和回调的 Future 包装。
> 执行循环：[Agent Loop 状态机](rpi-agent-state-machine-design.md)，定义 Session / Run 边界、四个执行阶段与 Next / Terminal 转换。

## 1. 定位与边界

`rpi-agent` 是基于 `rpi-ai` 的通用 Agent Core：管理内存状态，执行模型与工具循环，提供事件、交互队列和扩展回调。

| 所属层 | 职责 |
| --- | --- |
| `rpi-ai` | 模型协议、请求校验、流式聚合、跨模型消息兼容 |
| `rpi-agent` | Agent 状态、Agent Loop、工具参数校验与执行、事件、steering/follow-up、取消、回调调用时机 |
| 上层 harness | Session/分支/持久化、崩溃恢复、上下文压缩与检索、重试/路由/预算策略、权限审批与隔离、内置工具、MCP/skills/插件、UI |

Core 提供机制和回调，harness 实现策略。例如 `before_tool_call` 属于 core；判断是否需要审批、展示审批界面属于 harness。

| Pi 设计思想 | rpi-agent 对应设计 |
| --- | --- |
| 小内核、按需组合 | `Agent` 封装状态，私有 `AgentLoopDriver::agent_loop` 执行通用闭环 |
| 应用历史与模型输入分离 | `AgentMessage → transform_context → convert_to_llm → Message` |
| 执行过程可观察 | Run、step、message、tool 四层事件 |
| 工具结果面向两类消费者 | `content` 给模型，`details` 给应用 |
| 用户可以介入执行 | steering、follow-up、取消分别定义 |

依据：[作者设计文章][philosophy]、[Core 类型][pi-types]、[循环源码][pi-loop]与[行为测试][pi-tests]。

## 2. 结构

```text
┌────────────────────────────────────────────────────────────────────────┐
│ 上层 harness：tools / hooks / Session / UI                             │
└────────────┬───────────────────────────────────────────────▲───────────┘
             │ prompt / steer / follow_up          │ events
┌────────────▼───────────────────────────────────────────────┴───────────┐
│ rpi-agent / Agent                                                      │
│ ┌────────────────────┐  ┌────────────────────┐  ┌────────────────────┐ │
│ │ AgentState         │  │ PendingMessages    │  │ Event dispatch     │ │
│ │ 内存历史与运行状态 │  │ steer / follow-up  │  │ 先更新状态，再通知 │ │
│ └────────────────────┘  └────────────────────┘  └────────────────────┘ │
│            ▲                       │                       ▲           │
│ ┌──────────┴───────────────────────▼───────────────────────┴─────────┐ │
│ │ agent_loop: prepare → model → tools → finish                      │ │
│ └──────────┬───────────────────────────────────────────────┬─────────┘ │
└────────────┼───────────────────────────────────────────────┼───────────┘
┌────────────▼───────────┐                      ┌────────────▼───────────┐
│ rpi-ai::Client         │                      │ Tool / RegisteredTool  │
│ AssistantStream        │                      │ 声明 + execute         │
└────────────────────────┘                      └────────────────────────┘
```

`Agent::new(options)` 校验统一的 AgentOptions 并构造有状态 Agent；`prompt` 返回借用 Agent 的 AgentLoopRequest，配置本次依赖后 await，进入唯一的私有 `AgentLoopDriver::agent_loop`。同一个 Agent 的多次 prompt 复用历史。一次 **Run** 可含多个 **Step**；一个 Step 是一次模型生成（含步内瞬态重试）及其整批工具结果。

## 3. 核心数据结构

### 3.1 消息与上下文

```rust
enum AgentMessage {
    Model(rpi_ai::Message),
    Custom { kind: String, data: serde_json::Value },
}

struct AgentContext {
    system_prompt: Option<String>,
    messages: Vec<AgentMessage>,
    tools: Vec<RegisteredTool>,
}

struct AgentState {
    context: AgentContext,
    model: rpi_ai::Model,
    options: rpi_ai::RequestOptions,
    is_running: bool,
    pending_tool_calls: BTreeSet<String>,
    error: Option<AgentError>,
}
```

| 类型/字段 | 作用 |
| --- | --- |
| `AgentMessage` | Core 保存的消息；Custom 的含义由应用定义，默认不发给模型 |
| `AgentContext` | 循环使用的系统提示词、消息与可执行工具；不包含 Session 或存储对象 |
| `AgentState` | Agent 对外只读的内存状态；由循环推进，在事件发出前更新 |
| `model / options` | 当前模型与生成参数，复用 SDK 类型 |
| `pending_tool_calls` | 尚未结算的调用 ID，用于状态观察与批次收尾 |
| `error` | 最近一次运行错误；不伪装成完整 assistant 消息 |

生成中的消息由 `AssistantStream` 聚合；Core 转发增量，失败时保留 SDK 的 `PartialAssistantMessage`。不另建聚合器，也不引入持久化 MessageId、历史版本或恢复日志。

### 3.2 工具

```rust
trait Tool: Send + Sync + Debug {
    type Params: DeserializeOwned + JsonSchema + Send;
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn execution_mode(&self) -> Option<ToolExecutionMode>;
    fn execute(&self, params: Self::Params, cx: ToolContext)
        -> BoxFuture<'_, Result<AgentToolResult, ToolError>>;
}

struct ToolContext {
    cancellation: CancellationToken,
    on_update: ToolUpdateSink,
}

struct AgentToolResult {
    content: String,
    details: Option<serde_json::Value>,
    is_error: bool,
    terminate: bool,
}

enum ToolExecutionMode { Sequential, Parallel }
```

| 类型/字段 | 作用 |
| --- | --- |
| `Tool / RegisteredTool` | Tool 描述类型化参数与执行；RegisteredTool 统一擦除类型并绑定声明，构建时校验名称唯一和 Schema 有效 |
| `ToolContext` | 当前调用的取消与进度出口；进度只用于事件，不追加历史 |
| `content / is_error` | 转为 SDK 的文本 `ToolResultMessage`；执行返回 `ToolError` 时生成错误结果 |
| `details` | 保留给应用和事件，不隐式传给模型 |
| `terminate` | 本批所有最终结果均为 true 时，跳过工具结果触发的自动续轮；不写入模型消息 |
| `execution_mode` | 覆盖全局模式；任一工具要求串行，则整批串行 |

默认模式与 Pi 对齐为 Parallel；完成事件按实际完成顺序发出，工具结果消息按 assistant 调用顺序写入。工具进度出口在调用结束后失效。

### 3.3 Agent 构造、运行请求与回调

```rust
// 初始配置只有 AgentOptions 一个入口。
let options = AgentOptions {
    system_prompt,
    messages,
    tools,
    request_options: model_options,
    hooks: default_hooks,
    ..AgentOptions::new(client, model)
};
let mut agent = Agent::new(options)?;

// AgentLoopRequest 只绑定本次依赖，await 时开始执行。
let result = agent.prompt(input)
    .cancellation(token)
    .events(&observer)
    .execution_sink(owner)
    .hooks(run_hooks)
    .await?;

struct StepContext {
    step_index: usize,
    context: AgentContext,
    outcome: StepOutcome,
    new_messages: Vec<AgentMessage>,
}

enum StepDecision { Default, Continue, End }
```

`AgentOptions` 统一配置模型、工具、调度方式和默认 hook；`AgentState` 保存当前工作上下文、模型与选项。`AgentLoopRequest` 持有本次取消令牌、观察者、提交端点和 hook，不复制历史。运行 hook 替换本次默认 hook；回调明确返回的设置与上下文更新仍同步到 state，并持久影响后续运行。

`AgentHooks` 中的回调均可异步执行，接收取消令牌并返回 `Result`；未注册时采用默认行为。

| 回调 | 输入 → 输出 | 作用/默认行为 |
| --- | --- | --- |
| `transform_context` | `AgentMessage[] → AgentMessage[]` | 生成临时上下文视图；默认保持原样 |
| `convert_to_llm` | `AgentMessage[] → Message[]` | 转为 SDK 消息；默认仅保留 Model |
| `before_tool_call` | `ToolCallContext → Allow / Block { reason, terminate }` | 参数校验后、execute 前拦截；默认 Allow |
| `after_tool_call` | `ToolCallContext + AgentToolResult → AgentToolResult` | 修改最终工具结果；默认保持原样 |
| `prepare_request` | `RequestContext → RequestUpdate` | 每次请求前更新上下文/模型/参数；默认无更新 |
| `finish_step` | `StepContext → StepDecision` | 本步结果结算后决定调度；默认自然调度 |
| `prepare_next_step` | `StepContext → NextStepUpdate` | 已确定继续时准备下一步；默认无更新 |

辅助结构的字段与作用：

| 类型 | 字段/含义 |
| --- | --- |
| `ToolCallContext` | 发起调用的 assistant、原始 call、校验后 args、当前 AgentContext |
| `RequestContext` | 当前 AgentContext、model、options |
| `RequestUpdate` | 可选替换的 context、model、options |
| `NextStepUpdate` | RequestUpdate，以及待追加的 AgentMessage 列表 |
| `StepOutcome` | 完整 assistant + 工具结果，或错误 + 可选失败草稿 |
| `StepContext` | 1-based `step_index`、已完成步骤及本次 run 新增消息；供步骤回调判断下一步 |

这些回调只定义接入时机。Core 不内置压缩、检索、审批、重试、模型路由或步数预算。

### 3.4 队列与运行结果

```rust
enum QueueMode { OneAtATime, All }

struct PendingMessages {
    steering: VecDeque<AgentMessage>,
    follow_up: VecDeque<AgentMessage>,
    steering_mode: QueueMode,
    follow_up_mode: QueueMode,
}

struct RunResult {
    new_messages: Vec<AgentMessage>,
    outcome: LoopOutcome, // Completed / Cancelled / EndedByHook
    step_count: usize,
    usage: rpi_ai::Usage,
}
```

两个队列独立 FIFO，默认每次取一条；`All` 取当前已排队的一批。低层循环通过 `QueueSource` 的两个异步取消息回调读取输入，独立使用时可接自定义来源；`Agent` 将自己的队列适配为该接口。

一次被 await 的 prompt 请求对应一个 Run，私有的上下文启动模式同样建立一个 Run；其中每次模型生成及其工具批次对应一个 Step。Steering 在安全边界优先进入下一 Step；follow-up 在没有 steering 和工具自动续步时进入下一 Step。二者均延续当前 Run，宿主不为它们新建 RunId；`RunEnd` 仅在 Run 结束时发送。空闲入队不自动启动执行。

`RunResult` 包含本次运行新增消息、结束原因（`LoopOutcome`）、已启动步数（`step_count`）与汇总 token 用量（`usage`）；`AgentError` 保留底层错误、已提交消息和可选失败草稿。不生成 Session 报告、费用报表或持久化恢复状态。

## 4. 执行流程

### 4.1 单步执行与后续调度

```text
prompt(new messages) / 私有上下文启动模式
                     │
                     ▼
                 RunStart
                     │
              取本步 steering
                     │
       ┌─────────────▼──────────────────┐
       │ prepare_next_step（非首步）    │
       │ → StepStart { step_index }     │
       │ → 追加输入，发出消息事件       │
       │ → prepare_request              │
       │ → transform_context            │
       │ → convert_to_llm               │
       │ → 构造 rpi_ai::Context         │
       │ → Client.stream / finish       ├─ 失败/取消 → finish_step → StepEnd → (StepRetry / RunEnd)
       └─────────────┬──────────────────┘
                     ▼
            完整 assistant 提交
                     │
                     ▼
           工具批次（若有调用）
                     │
                     ▼
              finish_step → StepEnd
                     │
       ┌─────────────▼─────────────────────────┐
       │ 失败/取消                 → 结束/重试 │
       │ End                       → 结束      │
       │ steering                  → 下一步    │
       │ 工具要求自动续步          → 下一步    │
       │ follow-up                 → 下一步    │
       │ Continue                  → 下一步    │
       │ 其余                      → 结束      │
       └─────────────┬─────────────────────────┘
                     ▼
           RunEnd → 等待订阅者 → 返回
```

`Continue` 只保证一个下一请求；工具、队列已触发的请求可满足它，不额外多调用一次。`End` 不消费队列。Steering 在整批工具完成后生效；follow-up 仅在没有工具续轮和 steering 时消费。非首轮准备期间新到的 steering，若尚未选中一批，可在请求前再取一次。

`prompt` 接受字符串、单条消息或消息批次，追加新输入；多次调用同一个 Agent 复用历史，不重发旧消息事件。Core 保留私有的现有上下文启动模式：空历史不能继续，assistant 结尾先取 steering，其次 follow-up，无输入则报错。该模式不提供公开的 continue_run 方法。

上下文转换生成请求副本，不改写历史；模型输入的工具声明来自当前可执行工具集合。模型协议转换与调用/结果配对校验继续由 `rpi-ai` 完成。

### 4.2 工具批次

```text
               ToolCall[]（按调用顺序准备）
                            │
          ┌─────────────────▼──────────────────┐
          │ 查找工具 → 校验 → before_tool_call │
          └────────┬──────────────────┬────────┘
                Allow            Block/校验失败
                   │                  │
                   ▼                  ▼
          execute + progress       错误结果
                   │                  │
                   ▼                  │
          after_tool_call             │
                   │                  │
                   └────────┬─────────┘
                            ▼
                    ToolExecutionEnd
                            │
                            ▼
              收齐结果 → 按调用顺序写入历史
```

仅执行整个响应成功完成的工具调用。`Length` 响应中的调用不执行，逐一返回错误结果，让模型重新发起完整调用；流失败草稿中的调用不进入执行管线。未知工具、校验失败、拦截和执行失败均成为 `is_error` 工具结果。

取消传播到模型和工具，不再启动后续调用；已提交 assistant 的调用仍逐一补齐结果。外部副作用能否取消由工具实现负责。Core 不实现强制清理超时、回滚、重放或崩溃恢复；调用者取消后应继续 await 运行完成。

## 5. 事件与公共入口

| 事件 | 核心载荷/作用 |
| --- | --- |
| `RunStart / RunEnd` | 运行边界；结束载荷为 `Result<RunResult, AgentError>` |
| `StepStart / StepEnd` | 步骤边界；含 1-based `step_index`，结束载荷为 `StepOutcome` |
| `StepRetry` | 步内模型瞬态失败重试；含 `step_index`、1-based `attempt` 与 `StreamError` |
| `MessageStart / MessageEnd` | 输入、assistant、工具结果的生命周期；End 表示已写入内存历史 |
| `MessageUpdate` | assistant 的 SDK StreamEvent；不复制完整消息 |
| `MessageFailed` | 错误及可选 PartialAssistantMessage；不提交失败 assistant |
| `ToolExecutionStart / Update / End` | call ID、名称、参数、进度/最终 AgentToolResult |

事件先更新 AgentState，再顺序 await 订阅者；assistant 的 MessageEnd 回调完成后才开始工具管线。正常返回前等待 RunEnd 订阅者完成；订阅者失败则返回错误，不保证继续向它交付事件。

| 入口 | 作用 |
| --- | --- |
| `AgentOptions / Agent::new` | 统一初始配置并校验工具，构造有状态 Agent |
| `Agent::prompt` | 返回 AgentLoopRequest；await 时驱动执行，同一 Agent 同时只运行一次 |
| `AgentLoopRequest::cancellation / events / execution_sink / hooks` | 配置本次依赖；未轮询时无运行副作用 |
| `Agent::state` | 只读状态；事件观察者同样读取当前状态 |
| `AgentHandle::steer / follow_up` | 运行中投递消息；Idle 入队不会自动启动执行 |
| 取消令牌 | 绑定本次请求，取消后继续 await 至工具收尾 |
| `Agent::reset / replace_context / replace_messages / set_model / set_tools` | Idle 时修改内存状态，reset 同时清空队列 |

Rust 采用单一状态所有者，由调用方 await 运行 Future；Core 不自动启动后台任务。配置和状态字段保持私有，上述结构只展示逻辑组成。

## 6. 与现有 SDK 的适配及验证

| 适配点 | 约定 |
| --- | --- |
| 系统提示词/工具声明 | 沿用 `rpi_ai::Context` 顶层字段；暂不复制 Pi 的 transcript system patch |
| 生成失败 | 使用 SDK 的 Result + PartialAssistantMessage，不构造 error/aborted assistant |
| 工具结果 | SDK 当前支持文本；details 留在 Core 事件中 |
| 模型注入 | 使用显式 Client，测试复用 `test-util` feature 的 ScriptedAdapter |

验证核心契约：模型/工具闭环；转换先后顺序；队列优先级；回调时机；并行完成与历史顺序；取消/截断时不执行无效调用；事件与状态一致。模块按 `agent / options / input / loop / types / tool / hooks / events / execution / queue / error` 组织，`AgentLoopRequest` 与驱动器同在 `loop.rs`；Core 不依赖 Harness。

[philosophy]: https://mariozechner.at/posts/2025-11-30-pi-coding-agent/
[pi-agent]: https://github.com/earendil-works/pi/tree/800bd82733d8ef7bbface0d9dc687b9bb857af19/packages/agent
[pi-types]: https://github.com/earendil-works/pi/blob/800bd82733d8ef7bbface0d9dc687b9bb857af19/packages/agent/src/types.ts
[pi-loop]: https://github.com/earendil-works/pi/blob/800bd82733d8ef7bbface0d9dc687b9bb857af19/packages/agent/src/agent-loop.ts
[pi-tests]: https://github.com/earendil-works/pi/blob/800bd82733d8ef7bbface0d9dc687b9bb857af19/packages/agent/test/agent-loop.test.ts
