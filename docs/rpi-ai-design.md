# rpi-ai 设计文档

`rpi-ai` 是流式优先的单次模型请求 SDK，负责将不同模型协议归一化为统一的消息、内容块流与 token 用量。它不包含任何 `Session`、`Run`、`Step` 或工具执行循环概念。

## 1. 职责边界

- **负责**：Provider / Model 显式配置与校验、跨模型消息转换、HTTP / 有界 SSE 解析、OpenAI Chat Completions 与 Anthropic Messages 协议适配、Thinking / ToolCall / Usage 流式聚合、协作取消与超时。
- **不负责**：工具执行、重试策略、上下文裁剪/摘要、会话持久化与权限审批（由上层 `rpi-agent` / `rpi-harness` 负责）。

## 2. 调用链路

```mermaid
flowchart LR
    App[上层调用方] --> Client[Client::stream / complete]
    Client --> Validate[配置、能力与参数校验]
    Validate --> Transform[transform::for_target<br/>跨模型消息视图]
    Transform --> Adapter[ApiAdapter<br/>OpenAI Chat / Anthropic / Scripted]
    Adapter --> Transport[HTTP + 有界 SSE]
    Transport --> Stream[AssistantStream + MessageAccumulator]
    Stream --> App
```

- **Streaming First**：`complete()` 通过消费 `AssistantStream` 得到完整 `AssistantMessage`，不另走非流式分支；流按调用方轮询惰性推进，不默认起后台任务。
- **共享聚合器**：`MessageAccumulator` 同步维护实时 `StreamEvent`（`Start` / `BlockStart` / `BlockDelta` / `BlockEnd` / `Usage` / `Done`）与最终 `AssistantMessage` / 失败时的 `PartialAssistantMessage` 草稿。
- **确定性测试**：通过 `test-util` feature 提供 `ScriptedAdapter`，全仓可在无外网、无凭证条件下回归测试流式文本、思考、工具调用、重试与取消。

## 3. 协议适配与 Reasoning 支持

| 协议 (`ApiKind`) | 关键能力与约束 |
| --- | --- |
| `OpenAiChat` | 兼容 OpenAI Chat Completions、DeepSeek、vLLM 等端点；支持工具调用流式参数拼接、`usage.completion_tokens_details.reasoning_tokens` 解析，以及流式 `delta.reasoning_content` / `delta.reasoning` 归一化为 `BlockKind::Thinking` + `ContentDelta::Thinking`（优先非空 `reasoning_content` 避免镜像网关重复）。 |
| `AnthropicMessages` | 原生支持 `thinking_delta`、`signature_delta`、`redacted_thinking` 与同源签名回放；将 `RequestOptions::reasoning` 映射为 `thinking: { type: "enabled", budget_tokens }`（`Low = 1024`、`Medium = 4096`、`High = 16384`），并在发包前同步校验 `max_tokens > budget_tokens` 及 `temperature` 合法性（不满足返回 `RequestError::Invalid`）。 |

### 跨模型消息转换（`transform`）
- 生成目标协议视图而不修改原始历史，按目标 `ApiKind` 处理思考块、未配对工具调用与用户多模态片段：
  - **同源 `AnthropicMessages`**：保留带签名的 `Thinking` 与 `RedactedThinking` 块供精确回放。
  - **跨源切换或目标为 `OpenAiChat`**：过滤历史思考块并保持文本与工具调用链合法。

## 4. 用量、错误与资源边界

- **Usage**：`Usage` 包含 `input_tokens`、`output_tokens`、`cache_read_tokens`、`cache_write_tokens`、`reasoning_tokens`（均为 `Option<u64>`），提供 `total_tokens()` 与 `accumulate(&mut self, other: &Usage)`（双方均为 `None` 时保留 `None`，已知值采用饱和加法），供 `rpi-agent` 和 `rpi-harness` 按 `Step → Run → Session` 逐级汇总。
- **集中错误模型（`src/error.rs`）**：区分发包前校验错误 `RequestError`、流与传输错误 `StreamError`（附 `StreamErrorKind`、可选 HTTP 状态码及未提交的 `PartialAssistantMessage`）以及配置解析错误。
- **内存硬边界（`ResourceLimits`）**：对单条 SSE 事件（默认 1 MiB）、单次响应总字节（16 MiB）、内容块数（1024）与单工具参数字节（1 MiB）在追加前执行硬上限校验，防止异常响应耗尽内存。
- **超时与取消（`RequestControl`）**：独立于可序列化的 `RequestOptions`，通过 `CancellationToken` 与总时长 `timeout` 控制单次请求生命周期。
