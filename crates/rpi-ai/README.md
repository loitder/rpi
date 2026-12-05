# rpi-ai

支持 OpenAI Chat Completions 和 Anthropic Messages 的 Rust SDK，提供流式输出、工具调用和跨模型消息转换。

```sh
MODEL=my-model BASE_URL=http://localhost:8000/v1 API_KEY=local \
  cargo run -p rpi-ai --example chat -- '你好'
```

- 流式输出：将 `chat` 换成 `streaming`。
- Anthropic：增加 `PROTOCOL=anthropic`。
- 工具执行由应用负责。

[示例](examples) · [设计文档](../../docs/rpi-ai-design.md) · [真实模型验收示例](examples/live_smoke.rs)
