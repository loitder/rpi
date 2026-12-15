# rpi-ai

面向 OpenAI Chat Completions 与 Anthropic Messages 的流式优先 Rust LLM SDK，提供统一的内容块事件流、Thinking / ToolCall / Usage 聚合与跨模型消息转换，不包含会话或 Agent 循环概念。

```sh
# 单次补全 / 流式输出（将 chat 换成 streaming）
MODEL=my-model BASE_URL=http://localhost:8000/v1 API_KEY=local \
  cargo run -p rpi-ai --example chat -- '你好'

# 使用 Anthropic Messages 协议
PROTOCOL=anthropic MODEL=claude-sonnet-4-20250514 BASE_URL=https://api.anthropic.com API_KEY=... \
  cargo run -p rpi-ai --example streaming -- '你好'
```

- 支持 OpenAI 兼容端 `delta.reasoning_content` / `delta.reasoning` 思考流与 Anthropic `RequestOptions::reasoning` → `thinking` 参数映射及约束校验。
- 提供 `Usage::accumulate` 供上层按 `Step → Run → Session` 汇总 token 用量，以及 `test-util` 下的确定性 `ScriptedAdapter`。

详见 [设计文档](../../docs/rpi-ai-design.md) · [示例目录](examples) · [真实模型验收示例](examples/live_smoke.rs)。
