# rpi-ai

面向 OpenAI Chat Completions 与 Anthropic Messages 的流式优先（Streaming First）Rust LLM SDK，提供统一的内容块事件流、Thinking / ToolCall / Usage 聚合与跨模型消息转换，不包含会话或 Agent 循环概念。

## 核心接口

- **`Client` / `ClientBuilder`**：注册 `ProviderOptions` 与 `Model`，提供 `stream(...) -> AssistantStream` 与 `complete(...) -> AssistantMessage`（复用同一流式链路，按调用方轮询惰性推进）。
- **`Context`、`SystemBlock` & `CacheHints`**：分段承载系统提示词（`Vec<SystemBlock>`）、规范化 JSON Schema 键序的 `Tool` 定义、用户/助手/工具结果消息与显式缓存提示（`CacheHints`：Anthropic 3 处 `ephemeral` 断点与可选服务端 Context Editing 透传、OpenAI `prompt_cache_key`）；发送前通过单一幂等 `transform_messages` 生成 `TransformedMessages { messages, report }` 而不修改原始历史（同源 `AnthropicMessages` 保留带签名思考块，跨源或目标 `OpenAiChat` 过滤历史思考块并保持工具链合法）。
- **`AssistantStream` & `StreamEvent`**：统一输出 `Start` / `BlockStart` / `BlockDelta` / `BlockEnd` / `Usage` / `Done` 事件，并同步聚合最终 `AssistantMessage` 或失败时的 `PartialAssistantMessage`。
- **`RequestOptions` & `RequestControl`**：可序列化请求参数（含 `ReasoningLevel`、`ToolChoice`、`ResourceLimits`）与独立生命周期控制（`CancellationToken`、总超时 `timeout`）。
- **`Usage`**：统一 `input_tokens` / `output_tokens` / `cache_read_tokens` / `cache_write_tokens` / `reasoning_tokens`（严格归一化含缓存与非缓存输入总和），提供 `total_tokens()` 与 `accumulate()` 供上层按 `Step → Run → Session` 汇总。
- **错误与硬边界**：区分发包前校验错误 `RequestError`、流/传输错误 `StreamError`（含 `StreamErrorKind::ContextOverflow` 跨厂商上下文溢出识别与未提交草稿）与 `ConfigError`；`ResourceLimits` 对单条 SSE 事件（默认 1 MiB）、单次响应总字节（16 MiB）、内容块数（1024）与单工具参数（1 MiB）执行硬上限保护。

## 协议适配

| 协议 (`ApiKind`) | 关键能力与约束 |
| --- | --- |
| `OpenAiChat` | 兼容 OpenAI Chat Completions、DeepSeek、vLLM 等端点；支持流式工具参数拼接、`reasoning_tokens` 解析与 `delta.reasoning_content` / `delta.reasoning` 归一化为 `BlockKind::Thinking`。 |
| `AnthropicMessages` | 原生支持 `thinking_delta`、`signature_delta`、`redacted_thinking` 与同源签名回放；将 `RequestOptions::reasoning` 映射为 `thinking.budget_tokens`（`Low = 1024`、`Medium = 4096`、`High = 16384`），发包前校验 `max_tokens > budget_tokens` 及 `temperature` 合法性。 |
| `ScriptedAdapter`（`test-util` feature） | 无外网、无凭证的确定性流式测试适配器。 |

## 运行示例

```sh
# 单次补全 / 流式输出（将 chat 换成 streaming）
MODEL=my-model BASE_URL=http://localhost:8000/v1 API_KEY=local \
  cargo run -p rpi-ai --example chat -- '你好'

# 使用 Anthropic Messages 协议
PROTOCOL=anthropic MODEL=claude-sonnet-4-20250514 BASE_URL=https://api.anthropic.com API_KEY=... \
  cargo run -p rpi-ai --example streaming -- '你好'
```

更多参考：[整体架构](../../docs/architecture.md) · [示例目录](examples) · [真实模型验收示例](examples/live_smoke.rs)。
