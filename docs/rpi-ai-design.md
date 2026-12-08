# rpi-ai 设计文档

> 状态：P0/P1 SDK 已实现。本文描述 `rpi-ai` 的接口、职责和流式语义。
> 核心类型、惰性流、ScriptedAdapter、reqwest/SSE、OpenAI Chat、Anthropic、Transform、严格 TOML 和示例已提供，详见 [SDK 使用说明](../crates/rpi-ai/README.md)。
> 本文中的 Rust 片段用于说明接口与约束，具体可编译调用以 crate examples 为准。实现使用有界字节级 SSE decoder 和 futures unfold 状态机。AssistantStream 统一发出 Start；Adapter 从块或 Usage 开始，重复 Start 属于协议错误。

## 1. 定位与目标

`rpi-ai` 是一个轻量、流式优先的 Rust LLM SDK，负责把不同模型协议转换为统一的请求、消息和响应事件。它可作为上层 Agent 运行时的模型接入层。

第一阶段支持 OpenAI Chat Completions，随后用 Anthropic Messages 验证跨协议抽象。DeepSeek、自建 vLLM 和其他兼容服务复用 OpenAI Chat Adapter，通过配置表达必要差异。

核心目标：

1. 使用统一的 `Context` 描述系统提示词、消息历史和工具声明。
2. 保留文本、思考、工具调用的内容顺序与流式生命周期。
3. 让实时事件与最终完整消息来自同一条处理链路。
4. 明确区分成功结束、生成失败、主动取消和响应截断。
5. 为跨模型继续会话提供可控的消息转换，保留同源重放所需的协议元数据。
6. 不依赖在线模型即可验证核心行为。

### 1.1 职责边界

| 能力 | rpi-ai | 上层应用 |
| --- | --- | --- |
| 请求转换、HTTP、SSE、响应解析 | 负责 | 调用 SDK |
| 模型能力和端点配置 | 校验并使用显式配置 | 选择模型、加载凭证 |
| 工具声明和工具调用解析 | 负责 | 提供声明 |
| 工具参数 JSON 解析 | 负责 | 按 JSON Schema 校验业务参数 |
| 工具执行、执行权限、并发调度 | 不负责 | 负责 |
| 跨协议消息转换 | 负责模型输入兼容 | 决定切换目标 |
| 上下文裁剪、摘要、检索、压缩 | 不负责 | 负责 |
| Session、会话分支、持久化 | 提供可序列化消息 | 负责存储和版本迁移 |
| Steering、Follow-up、Agent Loop | 不负责 | 负责 |

### 1.2 范围与优先级

| 优先级 | 交付范围 |
| --- | --- |
| P0：最小调用闭环 | 核心类型、内容块事件、聚合器、脚本 Adapter、OpenAI Chat 文本与工具调用、Client、显式注册、错误与取消 |
| P1：多协议验证 | Anthropic Messages、思考签名和遮蔽思考块、用户图片、跨模型转换、类型化兼容配置、TOML 配置 |
| P2：按需求演进 | OpenAI Responses、Gemini、更多协议元数据和厂商差异 |

本轮不实现 OAuth、自动模型发现、Embedding、图片生成、模型路由、自动重试、Fallback、MCP、Agent Loop 或插件系统。P0/P1 都不自动估算费用，也不承诺与 Pi 的公开接口逐项一致。

## 2. 核心设计决策

| 决策 | 约定与原因 |
| --- | --- |
| API / Provider / Model 分离 | 按协议实现 Adapter，端点与凭证配置不进入协议实现分支 |
| 单个 crate，内部按职责分模块 | 在现有 workspace 的 `crates/rpi-ai` 内实现，无需另建 workspace |
| 有序 Content Block | 文本、思考和并行工具调用共享同一套顺序与索引 |
| Streaming First | `complete()` 通过消费流得到结果，不另发非流式请求 |
| 按消费推进 | 不默认启动后台任务；`next()` 或 `finish()` 驱动请求 |
| 事件和最终消息共用聚合器 | 调用者无需自行拼接工具参数、统计 usage 或维护 partial message |
| 失败通过 `Result` 表达 | 失败结果携带部分消息；`StopReason` 只描述已完成响应的结束原因 |
| 显式、不可变的 Client 配置 | Builder 阶段注册，构建后可共享调用，避免全局注册表 |
| 跨模型转换独立成模块 | 请求前生成目标协议视图，不修改原始会话历史 |
| HTTP 复用成熟库 | 默认使用 reqwest 连接池和有界 SSE decoder，优先实现模型协议语义 |

这里的“运行时解耦”指不耦合 Agent、Session 和业务生命周期。默认 reqwest transport 依赖 Tokio；本设计不宣称支持任意异步运行时。

## 3. 总体架构与调用链路

```mermaid
flowchart TD
    App[上层应用] --> Client[Client: stream / complete]
    Client --> Registry[Registry: Model / Provider / Adapter]
    Client --> Validate[请求与能力校验]
    Validate --> Transform[消息转换: 目标模型视图]
    Transform --> Adapter[API Adapter: 请求编码与事件归一化]
    Adapter --> Transport[Transport: HTTP / SSE]
    Transport --> Endpoint[模型服务端点]
    Endpoint --> Transport
    Transport --> Adapter
    Adapter --> Stream[AssistantStream + MessageAccumulator]
    Stream --> Events[增量事件]
    Stream --> Result[完整消息 / 携带部分消息的错误]
    Events --> App
    Result --> App
```

一次调用的处理顺序：

1. Client 定位 Provider 和 Adapter，校验请求选项及模型能力。
2. Transform 校验消息关联关系，生成目标模型可接受的消息视图。
3. Adapter 将统一请求转换为厂商请求。
4. 首次轮询流时，Transport 发起 HTTP 请求并解析 SSE。
5. Adapter 把厂商事件转换为统一事件；`AssistantStream` 内部聚合并验证这些事件，再交给调用者。
6. 收到有效结束标记后构造完整消息；任何失败都保留已接受的部分结果。

Core 类型不依赖 reqwest。Transport 不理解工具调用或模型消息；Adapter 不承担会话存储或工具执行。

## 4. 模块与工程组织

```text
crates/rpi-ai/
├── Cargo.toml
├── src/
│   ├── lib.rs
│   ├── client.rs
│   ├── error.rs
│   ├── model.rs                 # Model、ModelKey、ApiKind、能力声明
│   ├── message.rs               # Message、内容块、来源与重放元数据
│   ├── context.rs               # Context、Tool
│   ├── request.rs               # RequestOptions、RequestControl
│   ├── usage.rs
│   ├── stream/
│   │   ├── mod.rs
│   │   ├── event.rs
│   │   ├── assistant_stream.rs
│   │   └── accumulator.rs
│   ├── provider/
│   │   ├── mod.rs
│   │   ├── config.rs
│   │   ├── registry.rs
│   │   └── compatibility.rs
│   ├── transform/
│   │   ├── mod.rs
│   │   ├── messages.rs
│   │   └── tool_call_id.rs
│   ├── api/
│   │   ├── mod.rs
│   │   ├── openai_chat.rs
│   │   ├── anthropic.rs
│   │   └── scripted.rs          # test-util feature
│   └── transport/
│       ├── mod.rs
│       ├── http.rs
│       └── sse.rs
├── examples/
│   ├── chat.rs
│   ├── streaming.rs
│   ├── tool_calling.rs
│   └── model_handoff.rs
└── tests/
    ├── fixtures/
    ├── stream_contract.rs
    ├── openai_chat.rs
    ├── anthropic.rs
    └── message_transform.rs
```

Adapter 初期各用一个文件。只有协议实现明显增大后，才拆分请求编码、事件解析等子模块。`lib.rs` 导出常用入口，底层实现默认保持私有。

## 5. 模型、Provider 与能力声明

### 5.1 三个独立概念

| 概念 | 回答的问题 | 示例 |
| --- | --- | --- |
| Model | 调用哪个模型 | `deepseek-chat` |
| Provider | 从哪个已配置端点调用 | `deepseek`、`local-vllm` |
| API | 按什么协议通信 | OpenAI Chat、Anthropic Messages |

```rust
pub enum ApiKind {
    OpenAiChat,
    AnthropicMessages,
    // 接入相应 Adapter 时再增加协议。
}

pub struct ModelKey {
    pub provider: String,
    pub id: String,
}

pub struct Model {
    pub key: ModelKey,
    pub api: ApiKind,
    pub context_window: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub capabilities: ModelCapabilities,
    pub compatibility: Compatibility,
}

pub struct ModelCapabilities {
    pub image_input: bool,
    pub reasoning: bool,
    pub tool_calling: bool,
}
```

Registry 以 `(provider, model_id)` 唯一标识模型。相同模型 ID 可以注册在不同 Provider 下。

能力声明是调用方提供的配置，不是 SDK 的自动探测结果。Adapter 还需要校验自己是否实现了相应能力。模型声明支持图片，不代表尚未实现图片编码的 Adapter 可以接受图片。

`context_window` 是元信息。没有精确 tokenizer 时 SDK 不自动裁剪上下文，也不把字符数当作 Token 数。

### 5.2 ProviderOptions

```rust
pub struct ProviderOptions {
    pub id: String,
    pub base_url: String,
    pub auth: Auth,
    // 可选的公共请求头，由构造函数校验。
}

pub enum Auth {
    None,
    Bearer(Secret),
    ApiKeyHeader { name: String, value: Secret },
}
```

约定：

- `base_url` 包含 API 前缀，例如 `https://api.openai.com/v1`、`https://api.anthropic.com/v1` 或 `http://localhost:8000/v1`。
- Adapter 在该前缀下追加 `chat/completions` 或 `messages`，不能用以 `/` 开头的 URL join 意外丢掉 `/v1`。
- 构建时校验 URL、header 名称和值；base URL 不接受内嵌凭证、query 或 fragment。
- 凭证由应用显式传入；TOML 中的环境变量引用由配置加载器解析。
- `Secret` 隐藏 Debug 输出，不实现凭证内容序列化；ProviderOptions 不作为会话消息持久化。
- 不根据模型名称或域名推断 Provider、凭证或兼容开关。

### 5.3 Compatibility

兼容差异按协议表达，避免一个包含所有厂商开关的结构体。

```rust
pub enum Compatibility {
    Default,
    OpenAiChat(OpenAiChatCompatibility),
}

pub struct OpenAiChatCompatibility {
    pub stream_usage: StreamUsageMode,
    pub max_tokens_field: MaxTokensField,
    pub system_role: SystemRole,
}
```

例如用 `StreamUsageMode::{Request, Omit}`、`MaxTokensField::{MaxTokens, MaxCompletionTokens}` 表达实际协议差异。默认值采用该 Adapter 的标准行为；显式配置覆盖默认值。API 与 compatibility 类型不匹配时，在 Client 构建阶段报错。

只有遇到真实端点差异并具备回归数据时才增加开关。Provider 名称不应触发隐藏分支。

## 6. 消息、内容块与工具

### 6.1 Context 与 Message

```rust
pub struct Context {
    pub system_prompt: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
}

pub enum Message {
    User(UserMessage),
    Assistant(AssistantMessage),
    ToolResult(ToolResultMessage),
}

pub struct UserMessage {
    pub content: Vec<UserContent>,
}

pub enum UserContent {
    Text(String),
    Image { mime_type: String, data: String }, // base64；P1
}
```

Context 是一次请求的完整输入，Client 不隐式保存会话。第一版只提供一个顶层系统提示词，不引入动态系统消息、工具集变更或 transcript 补丁语义。

图片类型从核心模型中预留，但 P0 请求含图片时返回“不支持的能力”错误。P1 首先支持用户图片，不自动抓取 URL、压缩图片或转换格式。工具结果在 P0/P1 均只支持文本。

### 6.2 AssistantMessage

```rust
pub struct AssistantMessage {
    pub origin: MessageOrigin,
    pub content: Vec<AssistantContent>,
    pub usage: Usage,
    pub stop_reason: StopReason,
}

pub struct MessageOrigin {
    pub provider: String,
    pub api: ApiKind,
    pub model: String,
    pub endpoint: String,
}

pub enum AssistantContent {
    Text(String),
    Thinking(ThinkingContent),
    RedactedThinking(ReplayMetadata),
    ToolCall(ToolCall),
}

pub struct ThinkingContent {
    pub text: String,
    pub replay: Option<ReplayMetadata>,
}

pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Map<String, serde_json::Value>,
}
```

内容块按首次出现的顺序排列，不按类型重新分组。多个工具调用可以交错接收增量，最终仍按内容块索引排列。

`ReplayMetadata` 是带协议标签的不透明数据，P1 用于保留 Anthropic thinking signature 和 redacted thinking 数据。SDK 不解释、改写或把签名展示成正文。新增协议时再扩展元数据类型，不预先复制所有 Pi 字段。

`origin.endpoint` 是规范化后的来源端点，用于防止同名 Provider 在不同配置下意外复用签名；它不包含凭证。来源匹配是必要条件，服务端仍可能拒绝过期或已失效的重放数据。

`AssistantMessage::text()` 只按顺序拼接 Text 块，不包含 Thinking 或工具参数。消息和内容块支持 serde 序列化；这不意味着 SDK 提供会话存储格式的长期版本迁移。

### 6.3 工具声明与结果

```rust
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value, // JSON Schema 对象
}

pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub content: String,
    pub is_error: bool,
}
```

请求前检查工具名称唯一、Schema 顶层为对象，并按目标协议校验工具名称限制。SDK 不实现完整 JSON Schema 校验器。

成功聚合的工具参数必须是合法 JSON 对象；数组、标量和无效 JSON 不能伪装成 `{}`。参数的类型约束、默认值、强制转换及执行权限由工具运行时处理。工具执行失败通过 `is_error` 返回给模型，不等于模型请求失败。

## 7. 请求参数与 Usage

### 7.1 RequestOptions 与 RequestControl

```rust
pub struct RequestOptions {
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub reasoning: Option<ReasoningLevel>,
    pub tool_choice: Option<ToolChoice>,
}

pub enum ToolChoice {
    Auto,
    None,
    Required,
    Named(String),
}

pub struct RequestControl {
    pub timeout: Option<std::time::Duration>,
    pub cancellation: CancellationToken,
}

pub enum ReasoningLevel {
    Low,
    Medium,
    High,
}
```

RequestOptions 是可序列化的模型生成选项；RequestControl 承载不可序列化的请求控制。两者均提供 `Default`。默认 Control 不设总超时，并创建独立的取消令牌；共享取消范围需要调用方显式传入令牌。`reasoning` 的强度档位按 Adapter 显式映射；需要 token budget 的协议若无法完成可靠映射，应拒绝该选项，不猜测配置。

参数约束：

- `temperature` 必须有限且在目标协议允许范围内；`max_tokens` 必须大于零。
- 已知输出上限时，超出上限报错，不静默截断。
- Named 工具必须存在；Required 或 Named 不能与空工具集搭配。
- 显式设置但不支持的通用选项一律报错；`None` 优先使用协议默认行为。Anthropic 等要求必填输出上限的协议，使用已配置的 `Model.max_output_tokens`；两处均缺失时，在请求前报错。
- 第一版不提供任意 JSON 覆盖请求正文的公开入口。需要原生字段时，先补充具体 Adapter 选项及其测试。

超时覆盖 HTTP 连接、读取和流消费的总时长，从首次轮询请求开始计时。由于流按消费推进，调用者暂停轮询期间无法即时执行取消回调；下一次轮询时必须先检查已取消或已超时，再继续读取。

### 7.2 Usage 归一化

```rust
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
}
```

统一语义：

- `input_tokens` 为总输入量，包含缓存读取和写入部分。
- `output_tokens` 为总输出量，包含厂商计入输出的 reasoning Token。
- `cache_read_tokens`、`cache_write_tokens` 是输入细分；`reasoning_tokens` 是输出细分，不重复相加。
- 缺失为 `None`，只有厂商明确报告为零时才写 `Some(0)`。
- OpenAI 的 prompt Token 已含 cached Token；Anthropic 的普通 input 与 cache read/write 需要按其协议口径归并。
- 厂商字段不足以得出总量时，总量保持未知，不用不完整数据冒充完整统计。

`Usage` 事件始终是当前已知值的完整快照。Adapter 在内部处理厂商的增量、累计值和最终值，聚合器按字段替换，不把多次快照累加。仅在输入、输出总量均已知时才能计算总 Token 数。P0/P1 不计算价格。

## 8. 统一事件协议

### 8.1 事件类型

```rust
pub enum StreamEvent {
    Start { origin: MessageOrigin },
    BlockStart { index: usize, kind: BlockKind },
    BlockDelta { index: usize, delta: ContentDelta },
    BlockEnd { index: usize, block: AssistantContent },
    Usage(Usage),
    Done { reason: StopReason },
}

pub enum BlockKind {
    Text,
    Thinking,
    RedactedThinking,
    ToolCall,
}

pub enum ContentDelta {
    Text(String),
    Thinking(String),
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
}

pub enum StopReason {
    Stop,
    Length,
    ToolUse,
    ContentFilter,
    Other(String),
}
```

`ContentDelta::ToolCall` 中三个字段均为追加片段，空字符串表示该字段本次没有更新。若协议重复返回完整 ID，Adapter 应去重或校验一致性，不能重复追加。这样不假定工具 ID 和名称必定在第一个网络事件中完整出现。

`BlockEnd` 携带该块的完整、已校验内容及重放元数据，不在每次 delta 中复制整条 partial message。普通 delta 用于实时显示，BlockEnd 用于确认最终内容；调用者不应把 BlockEnd 的文本再次追加到 UI。

遮蔽思考块没有可显示的文本增量，通过 BlockStart / BlockEnd 保留不透明数据。Thinking 表示服务端实际提供的思考内容，SDK 不推断或生成隐藏推理。

### 8.2 生命周期与不变量

```text
成功：Start → (块事件 | Usage)* → Done → None
失败：Start → (块事件 | Usage)* → Err(StreamError) → None

单块：BlockStart(index) → BlockDelta(index)* → BlockEnd(index)
```

约定：

1. Start 恰好一次，HTTP 失败也在 Start 后产生错误。
2. 全局 index 从零连续分配，按块第一次出现的顺序固定。Adapter 维护厂商索引到全局索引的映射。
3. 不同块可以交错更新；同一块内的增量顺序必须保留。
4. Delta 前必须 Start，End 后不能再更新；块类型不能改变。
5. 完整块内容必须与增量聚合一致；签名等非展示元数据可在 End 补齐。
6. Done 之前所有块必须关闭，工具 JSON 必须解析成功。
7. Done 恰好一次。失败使用流的 `Err`，不再发送 Done 或其他事件。
8. 最终 Usage 可以晚于厂商 finish reason，但必须早于统一 Done。
9. 调用者丢弃流属于停止消费，不要求再向已丢弃的消费者发送终止事件。

`Length` 和 `ContentFilter` 是服务端正常给出的结束原因，但不保证内容满足业务需求。若工具参数因长度限制而不是合法 JSON 对象，整个生成返回结构化错误，部分内容仍保留。

### 8.3 协议结束与 HTTP EOF

OpenAI Chat 的 `finish_reason` 用于记录结束原因，后续还可能有 usage。标准路径收到 `[DONE]` 后才结束；若目标端点不发送该标记，需要通过明确的兼容策略定义替代条件，并提供测试。

Anthropic 以 `message_stop` 表示完成，之前处理 `message_delta` 等事件中的结束原因和 usage。

连接 EOF 不等于模型完成。没有有效终止标记、存在未关闭块或缺失必要结束原因时，返回截断 / 协议错误。不能仅凭 HTTP 200 或已经收到部分文本构造成功结果。

## 9. AssistantStream 与聚合器

### 9.1 对外接口

```rust
pub struct AssistantStream {
    // 持有拥有所有权的底层事件流、聚合器和请求控制状态。
}

impl AssistantStream {
    pub async fn next(
        &mut self,
    ) -> Option<Result<StreamEvent, StreamError>>;

    pub async fn finish(
        self,
    ) -> Result<AssistantMessage, StreamError>;
}
```

先提供 inherent `next()` 以减少调用门槛；同时实现 `futures_core::Stream`，支持标准 Stream 扩展方法。流可转移到调用者选择的 Tokio task，但同一个流不支持多个并发消费者。

消费约定：

- 创建流不发起网络请求，首次 `next()` 或 `finish()` 才推进执行。
- 每个事件在交给调用者之前恰好聚合一次，调用者无需维护第二份聚合器。
- `finish(self)` 继续消费剩余事件，返回完整结果。
- 已读取 Done 后仍可调用 finish 取得结果；已读取 Err 后，finish 返回保存的同一失败结果，不重新请求。
- `complete()` 等价于创建流后调用 finish，不重复发送请求。
- 取消一次 `next()` 的等待不会丢失解析进度或重发 HTTP 请求，可安全放入 `tokio::select!`；丢弃拥有整个流的 finish Future 则释放该流。
- 没有后台 producer 或无界事件队列；消费者速度形成自然背压。
- drop 释放 HTTP 响应、停止继续读取。已经发送到服务端的计算是否停止，取决于服务端实现。

本设计不提供“完全不消费流，后台自行完成，再独立读取 result”的保证。若应用确实需要后台执行，应由上层显式持有并驱动流，同时自行选择事件队列容量和丢弃策略。

### 9.2 MessageAccumulator

聚合器维护请求状态、按 index 排列的草稿块、Usage 和结束原因。草稿块与完成块分开建模，避免把未完成工具参数暴露为合法 `ToolCall`。

| 状态 | 保存的数据 | 允许的后续动作 |
| --- | --- | --- |
| 尚未开始 | 请求来源 | Start |
| 生成中 | 草稿块、已完成块、Usage | 块事件、Usage、Done 或失败 |
| 已完成 | AssistantMessage | 读取结果，后续 next 为 None |
| 已失败 | StreamError 与部分消息 | 读取失败结果，后续 next 为 None |

每个草稿块记录类型和 Open / Closed 状态。工具草稿累积原始 ID、名称、arguments 字符串；块关闭时解析并检查 JSON 对象，不能对每个片段强行解析完整 JSON。

为避免 Adapter 和聚合器重复拼接完整块，内部 AdapterEvent 的块结束事件只携带 index 和可选重放元数据。聚合器完成解析后，才生成对外的 `StreamEvent::BlockEnd { index, block }`。其余内部事件与公开事件一一对应。

Adapter 负责理解厂商事件和补齐块关闭信号；聚合器负责完成块构造并独立校验统一事件协议。协议违规转换为 StreamError，不通过 panic 处理外部输入。

### 9.3 部分结果

`PartialAssistantMessage` 独立于 AssistantMessage，至少包含：

- 来源、当前 Usage、已经完整结束的内容块。
- 尚未结束的文本与思考块，并保留原始 index。
- 工具调用的原始 ID、名称和 arguments 片段。
- 每个块的完成状态；不含伪造的成功 stop reason。

部分消息用于 UI、排障和显式恢复。它不是合法的历史 AssistantMessage，不能自动重放，也不能直接触发工具执行。

## 10. 错误、取消与资源约束

按调用阶段划分错误，避免让调用者通过字符串识别失败原因。

| 错误类型 | 发生位置 | 典型情况 |
| --- | --- | --- |
| ConfigError | Client 构建、模型查找 | 重复注册、Provider 不存在、URL 无效、缺失环境变量 |
| RequestError | 创建流之前 | 能力不支持、参数无效、消息关联关系错误 |
| StreamError | 流推进过程中 | HTTP、SSE、厂商错误、无效 JSON、截断、超时、取消 |
| CompleteError | complete 的返回边界 | 包装 RequestError 或 StreamError，保留原始来源 |

StreamError 提供可匹配的失败分类、可选 HTTP 状态和服务端 request ID，并通过 accessor 借用或取出 PartialAssistantMessage。响应正文仅保存受限长度的诊断片段，不在错误的 Display 中直接输出凭证或完整请求。

StreamError 中区分 Cancelled 与 Timeout。两者都保留部分结果，终止后不再发起请求；P0/P1 不自动重试。取消与成功同时就绪时，以流状态机首先提交的终止状态为准，终止状态不可改写。

请求校验在 `stream()` 返回前完成；连接和 HTTP 错误因为惰性执行而出现在流中。Adapter 的请求编码若仍失败，也走 StreamError。所有公开错误实现 `std::error::Error + Send + Sync + 'static`，为包装错误保留 source。

Client 级别提供明确的 ResourceLimits，限制 SSE 单事件字节数、单次响应累计字节数、块数量和工具参数字节数。具体默认值由实现阶段集中定义并记录；超过限制返回 ResourceLimit 错误，不能无界分配内存。流无需缓存所有事件，但完整消息和未完成工具参数仍占用响应规模的内存。

## 11. Adapter 与 Transport

### 11.1 ApiAdapter

```rust
type EventStream = std::pin::Pin<
    Box<dyn futures_core::Stream<Item = Result<AdapterEvent, GenerationError>>
        + Send + 'static>,
>;

pub trait ApiAdapter: Send + Sync {
    fn kind(&self) -> ApiKind;
    fn stream(&self, request: ApiRequest) -> EventStream;
}
```

该 trait 面向内部协议分发和测试注入，P0 不承诺为第三方动态协议提供稳定扩展 ABI。公开 Client Builder 可以接受具体测试适配器，内部再装箱，不要求用户在普通调用路径构造 `Arc<dyn Trait>`。

ApiRequest 是内部拥有所有权的请求快照，包含 Model、已解析 Provider 配置、转换后的 Context 和选项。EventStream 不借用 Client。Adapter 克隆共享的 reqwest Client 及必要配置进入流，避免 `'static` 生命周期反向限制上层会话类型。

GenerationError 是不含部分消息的底层错误；AssistantStream 捕获它并附加聚合器快照，得到面向调用者的 StreamError。部分结果始终由一个聚合器生成。

### 11.2 协议映射

| 统一概念 | OpenAI Chat | Anthropic Messages |
| --- | --- | --- |
| 系统提示词 | system / 配置指定的 developer role | 顶层 system |
| 用户消息 | role=user | role=user |
| 工具调用 | assistant.tool_calls | assistant 的 tool_use 块 |
| 工具结果 | role=tool | user 的 tool_result 块 |
| 文本增量 | choices[0].delta.content | content_block_delta.text_delta |
| 工具参数增量 | delta.tool_calls[].function.arguments | input_json_delta.partial_json |
| 思考与签名 | 仅支持明确实现的兼容字段 | thinking / signature / redacted_thinking |
| 协议结束 | finish_reason + `[DONE]` | message_delta + message_stop |

P0 固定单个候选响应，不支持 `n > 1`。空 choices 的 usage chunk、role-only chunk 和 keepalive 都不能误判为结束。

OpenAI 的不同工具索引分别映射到全局内容块。文本在工具之间再次出现时应创建新的文本块以保留顺序。Anthropic 的 content_block index 需要转换并校验，不能假定所有协议只有一个活动块。

### 11.3 Transport

默认使用共享 reqwest Client，复用连接池；不调用系统 curl 进程。Transport 对接测试服务器，Adapter 也可通过脚本流隔离网络测试。

SSE 层处理：

- HTTP 状态与响应 Content-Type；非成功响应在有界读取诊断正文后失败。
- 跨网络 chunk 的 UTF-8、事件边界、LF / CRLF、多行 data 和注释心跳。
- event / data 字段提取；不把网络 chunk 边界当作 SSE 或 JSON 边界。
- 字节限制、取消、超时和读取失败。

SSE 库仅负责事件成帧，不能替代 Adapter 的协议状态机。`[DONE]` 是 OpenAI Adapter 的语义，不属于通用 SSE Decoder。P0/P1 不自动重连或通过 Last-Event-ID 恢复生成。

### 11.4 技术栈

| 依赖 | 用途 | 引入阶段 |
| --- | --- | --- |
| tokio | 默认 HTTP 路径所需的异步运行时、超时 | P0 |
| reqwest | HTTP、TLS、连接池和响应字节流 | P0 |
| futures-core / futures-util | Stream 契约与消费工具 | P0 |
| async-stream | 构造惰性的 Adapter 事件流 | P0 |
| eventsource-stream | SSE 成帧，结合资源限制验证后使用 | P0 |
| tokio-util | 复用 CancellationToken | P0 |
| serde / serde_json | 核心消息序列化、协议 JSON 和工具参数 | P0 |
| thiserror | 类型化错误及错误来源 | P0 |
| tracing | 请求阶段、耗时和错误分类观测 | P0 |
| wiremock 或等价本地 HTTP mock | 协议测试，dev-dependency | P0 |
| toml | 声明式模型配置 | P1 |

这是目标依赖清单，需要在实现时更新 Cargo.toml 和锁文件。只开启使用到的 feature，不引入其他 LLM SDK。保持现有 workspace 的 edition、MSRV 和 lint 配置。

默认观测记录 Provider / Model、阶段、耗时、状态码和 Token 统计；消息正文、工具参数、签名、凭证及完整 headers 不进入默认日志。

## 12. 跨模型消息转换

```rust
pub fn transform_messages(
    messages: &[Message],
    target: &ResolvedModel,
) -> Result<Vec<Message>, RequestError>;
```

ResolvedModel 是内部的模型与 Provider 解析结果，包含目标端点。转换是确定性的纯操作，保留输入历史，重复转换到相同目标应得到相同的请求视图。

### 12.1 同源与跨源

同源要求 provider、api、model 和规范化 endpoint 全部匹配，且元数据标签符合目标 Adapter。符合条件时保留重放元数据，包括没有可见文本的签名和遮蔽思考块。

跨源转换时：

1. 保留可见文本、完整工具调用和工具结果。
2. 移除 Thinking、RedactedThinking 及其源协议签名，不把思考文本转成普通 assistant 正文。
3. 按目标协议归一化工具调用 ID，同时更新关联 ToolResult。
4. 图片不被目标模型支持时返回错误，由上层显式决定删除、替换或切换模型。
5. 变换后只剩不允许的空 assistant 消息时，在请求视图中移除该空消息。

当前模型表达能力范围内的同源重放保留必要数据；跨源转换本来就可能有损，不承诺任意模型之间无损迁移上下文。

### 12.2 工具 ID 与关联校验

先按历史顺序校验调用和结果，再建立目标 ID 映射。保留目标协议已经接受的 ID；对不合法或过长的 ID 使用符合目标字符集的确定性编码，并处理归一化后的碰撞。映射不能依赖随机数或当前时间，也不能仅替换特殊字符后假定唯一。

P0/P1 要求输入 Context 内工具调用 ID 唯一。重复 ID、没有对应调用的 ToolResult、同一调用多个结果均报错；需要兼容重复 ID 的旧历史时由上层显式迁移。

发送新请求前，历史中每个工具调用都必须已有结果。同一 assistant 的结果可以按完成顺序存储，但请求视图按原调用顺序排列。缺少结果时返回错误，不合成“No result provided”，不假装工具已执行。工具组之间插入新用户消息也不能绕过此校验。

## 13. Client、Registry 与配置

### 13.1 生命周期与候选接口

```rust
impl Client {
    pub fn builder() -> ClientBuilder;

    pub fn model(
        &self,
        provider: &str,
        id: &str,
    ) -> Result<&Model, ConfigError>;

    pub fn stream(
        &self,
        model: &Model,
        context: Context,
        options: RequestOptions,
        control: RequestControl,
    ) -> Result<AssistantStream, RequestError>;

    pub async fn complete(
        &self,
        model: &Model,
        context: Context,
        options: RequestOptions,
        control: RequestControl,
    ) -> Result<AssistantMessage, CompleteError>;
}
```

Builder 注册 Provider、Model 和 Adapter；提供内置 OpenAI Chat Adapter，P1 增加 Anthropic Adapter。配置不完整、重复注册或引用不存在的 Provider 时，build 返回 ConfigError，不静默覆盖。

Client 构建后不提供运行时 register 方法。它可以廉价 Clone 并共享不可变配置及 HTTP 连接池，支持并发请求。传入的 Model 即使不是从 registry 查得，也必须经过 Provider、API 和能力校验。

stream 返回的对象拥有请求所需资源，因此 drop Client 不取消已创建的流。Client 不监督后台任务，也无需 close；需要按应用统一关闭请求时，由上层给 RequestControl 使用共享取消令牌。

### 13.2 TOML 配置（P1）

```toml
[providers.deepseek]
base_url = "https://api.deepseek.com/v1"
auth = { type = "bearer-env", variable = "DEEPSEEK_API_KEY" }

[providers.local]
base_url = "http://localhost:8000/v1"
auth = { type = "none" }

[[models]]
id = "deepseek-chat"
provider = "deepseek"
api = "open-ai-chat"
tool_calling = true
reasoning = false
image_input = false

[[models]]
id = "local-model"
provider = "local"
api = "open-ai-chat"
tool_calling = false
reasoning = false
image_input = false
```

配置只声明能力，不保证远端模型实际支持这些能力。加载器拒绝未知字段、缺失的环境变量和不合法引用；环境变量在加载时解析，不在每个流式 chunk 中读取。文件中不保存明文 API key。P0 使用 Rust Builder，不要求先实现配置加载器。

## 14. 使用方式与工具调用闭环

以下例子假设已通过 Builder 构建 client，并注册相应模型；所有 API 均为本文目标接口。

### 14.1 完整响应

```rust
let model = client.model("deepseek", "deepseek-chat")?;
let context = Context {
    system_prompt: Some("You are a helpful assistant.".into()),
    messages: vec![Message::User(UserMessage {
        content: vec![UserContent::Text("解释 Rust 的所有权。".into())],
    })],
    tools: vec![],
};

let message = client.complete(
    model,
    context,
    RequestOptions::default(),
    RequestControl::default(),
).await?;

println!("{}", message.text());
```

### 14.2 实时事件与最终结果

```rust
let mut response = client.stream(
    model,
    context,
    RequestOptions::default(),
    RequestControl::default(),
)?;

while let Some(event) = response.next().await {
    match event? {
        StreamEvent::BlockDelta {
            delta: ContentDelta::Text(text), ..
        } => print!("{text}"),
        StreamEvent::Done { .. } => break,
        _ => {}
    }
}

let message = response.finish().await?;
// message 包含工具调用、Usage 和来源信息，不需要再次请求模型。
```

若需要在失败后保存部分结果，应匹配 StreamError 并读取其中的 partial message；直接使用 `?` 会把处理责任交给调用方。

### 14.3 工具调用闭环

```text
应用声明工具 → rpi-ai 发送 Context
            ← AssistantMessage: ToolCall(read_file, {path: ...})
应用检查响应成功、校验参数并执行工具
应用追加 AssistantMessage 和对应 ToolResultMessage
应用再次调用 rpi-ai
            ← AssistantMessage: Text(...), Stop
```

只有完整成功响应中的工具调用可交给运行时执行，且应确认结束原因为 ToolUse。流中尚未结束的工具块和失败 partial 中的调用不能执行。SDK 不自动循环，也不因为收到工具调用就创建任务。

## 15. 确定性测试与验收

先实现 ScriptedAdapter，再接真实协议。它按预设脚本产生内部 AdapterEvent、等待受控屏障或返回指定错误，经同一个 AssistantStream 输出公开事件，提供确定性验证；通过 `test-util` feature 供集成测试和上层 Agent 测试使用。

| 测试层 | 关键场景 | 验收标准 |
| --- | --- | --- |
| 聚合器 | 文本、空块、思考、交错工具、碎片 JSON | 块顺序、最终参数及元数据准确 |
| 事件协议 | 重复 Start、先 Delta 后 Start、End 后更新、提前 Done | 返回协议错误，无 panic、无伪成功 |
| Stream 包装 | 只 finish、读一部分再 finish、读 Done / Err 后 finish | 同一请求只执行一次，最终状态一致 |
| 失败与取消 | 建连失败、中途断流、超时、取消、资源超限 | 终止唯一，保留部分结果，不重试 |
| SSE | 任意字节拆分、UTF-8、CRLF、多行 data、心跳 | 分块方式不改变解析结果 |
| OpenAI Chat | 空 choices usage、多个工具交错、finish 后 usage | 标准事件顺序与完整消息正确 |
| Anthropic | block 生命周期、signature delta、redacted thinking | 同源重放保留元数据 |
| Transform | 跨源思考剔除、ID 冲突、结果重排、孤立结果 | 不改原历史，映射确定且关系完整 |
| 配置 | 重复模型、未知字段、缺失环境变量、错误 API 配置 | 构建前明确失败，凭证不进入输出 |
| 离线闭环 | 两次脚本响应和一次上层工具执行 | 无网络、无凭证即可运行示例 |

真实协议测试通过本地 HTTP mock 服务喂入原始 SSE fixture。fixture 必须脱敏，不含在线凭证。常规 CI 不访问付费模型；真实模型 smoke test 单独显式启用。

分块测试应覆盖同一事件在不同字节边界被切开时输出不变；跨源转换测试应验证确定性、幂等性及不修改输入。另用编译检查固定 Client 的 Send + Sync、流和相关 Future 的 Send 契约。

实现落地后执行 workspace 的 fmt、clippy、test、rustdoc 检查，并验证 examples。HTTP 集成检查需要允许本机回环监听；测试和离线示例不访问在线模型。

## 16. 实施顺序与阶段出口

| 阶段 | 工作内容 | 出口条件 |
| --- | --- | --- |
| M0：核心协议 | Message、Block、事件、聚合器、错误、ScriptedAdapter | 无网络覆盖文本、工具交错、失败和部分结果 |
| M1：首个真实协议 | reqwest / SSE、OpenAI Chat 编码与解析 | 本地 mock 跑通文本、工具、usage、异常终止 |
| M2：可用 SDK（P0） | Client、Registry、Builder、取消、限制、示例 | stream 与 complete 共用链路，工具调用离线闭环 |
| M3：多协议验证 | Anthropic、思考签名、用户图片、跨模型转换 | 同源可重放，跨源消息视图符合两种协议约束 |
| M4：配置交付（P1） | TOML、环境变量引用、兼容配置、使用说明 | 自建端点无需复制 Adapter 即可显式接入 |

跨源模块的边界和来源字段在 M0 确定；具体跨协议转换在 M3 用两个真实协议验证。P0 已校验工具调用与结果关系，不能等到跨模型接入后才补上。

每阶段以行为和验收标准为完成依据，不以代码行数为目标。第二个协议接入后再决定是否需要更多 trait、模块拆分或公共扩展接口。

## 17. 参考与设计取舍

Pi 的消息、事件和跨模型转换设计提供了参考；本 SDK 使用独立的 Context、惰性流和严格工具关联校验，不承诺逐项兼容其公开接口。AgentMessage 转换、Steering、Session Tree 和 Extension 属于上层应用职责。

上游 Pi 源码阅读入口：

- [types.ts](https://github.com/earendil-works/pi/blob/main/packages/ai/src/types.ts)：消息、内容块和事件的领域模型。
- [event-stream.ts](https://github.com/earendil-works/pi/blob/main/packages/ai/src/utils/event-stream.ts)：事件迭代与最终结果；其后台队列语义不直接照搬。
- [transform-messages.ts](https://github.com/earendil-works/pi/blob/main/packages/ai/src/api/transform-messages.ts)：跨模型转换与工具 ID 处理；本文采用严格关联校验，不自动补造工具结果。
- [openai-completions.ts](https://github.com/earendil-works/pi/blob/main/packages/ai/src/api/openai-completions.ts)：OpenAI Chat 请求和事件解析。
- [anthropic-messages.ts](https://github.com/earendil-works/pi/blob/main/packages/ai/src/api/anthropic-messages.ts)：Anthropic 内容块、签名与结束事件。

以上链接指向上游仓库，内容可能随版本演进。协议细节应以官方文档及 SDK 协议测试为准。
