# rpi-ai

按 [设计文档](../../docs/rpi-ai-design.md) 实现的流式 Rust SDK，支持 OpenAI Chat Completions、Anthropic Messages、显式 Provider/Model 注册、用户图片、工具调用、同源思考签名重放及跨模型消息转换。默认传输使用共享 reqwest HTTP/TLS 连接池。

```rust
use rpi_ai::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
let model = Model::new("local", "my-model", ApiKind::OpenAiChat);
let client = Client::builder()
    .provider(ProviderConfig::new("local", "http://localhost:8000/v1", Auth::None))
    .model(model.clone())
    .build()?;
let context = Context {
    messages: vec![Message::User(UserMessage {
        content: vec![UserContent::Text("你好".into())],
    })],
    ..Default::default()
};
let mut stream = client.stream(
    &model, context, RequestOptions::default(), RequestControl::default(),
)?;
while let Some(event) = stream.next().await {
    if let StreamEvent::BlockDelta { delta: ContentDelta::Text(text), .. } = event? {
        print!("{text}");
    }
}
let message = stream.finish().await?;
assert_eq!(message.stop_reason, StopReason::Stop);
Ok(())
}
```

`stream()` 在返回前校验配置、选项、工具关系和输入能力。首次消费返回 `Start`，随后才推进 HTTP；`next()` 和 `finish(self)` 驱动同一个请求，无后台 producer。读取 Done 或 Err 后再调用 finish 会取得已保存的结果。取消一次 next 的等待不会丢失解析进度，drop 整条流会释放响应资源。`complete()` 只调用这条流的 finish。

运行默认 HTTP 路径需要 Tokio。`RequestControl.timeout` 从首次轮询开始计时，包含消费暂停；下一次轮询先检查取消和超时。默认无总超时，不自动重试或重连。

`StreamError` 区分 HTTP、协议、JSON、截断、资源限制、取消和超时。`partial()` / `into_partial()` 保留已关闭块和原始工具片段；部分消息不能作为历史消息或触发工具执行。工具参数必须是 JSON 对象，业务 JSON Schema 校验及执行属于应用。工具调用闭环见离线示例。

API prefix 必须包括需要的 `/v1`。凭证使用 `Auth::Bearer(Secret)` 或 `Auth::ApiKeyHeader` 显式传入，Debug 隐藏凭证和 header 值。禁用 HTTP 重定向；无全局模型目录或域名推断。配置中的能力由应用声明，SDK 不探测远端能力。Anthropic 必须配置输出上限或在请求中设置 max_tokens；通用 reasoning effort 只支持显式声明 reasoning 能力的 OpenAI Chat，Anthropic 的 token budget 暂无可靠通用映射，设置此选项会在请求前失败。

`ClientBuilder::from_toml()` 接受设计第 13 节的格式；未知字段、明文凭证字段、缺失环境变量均报错。`build()` 校验引用和重复注册。兼容开关通过 `provider::Compatibility::OpenAiChat` 设置，不提供任意正文覆盖。

`transform::transform_messages()` 创建目标协议视图：同源需 provider、API、model、规范化 endpoint 全匹配；跨源删除思考和签名，保留可见文本，确定性归一化工具 ID，并按调用顺序重排结果。重复/孤立/缺失的工具结果均失败，不伪造结果。

默认 `ResourceLimits`：单个 SSE 事件 1 MiB、响应累计 16 MiB、1024 个内容块、单工具 JSON 参数 1 MiB。HTTP 失败最多保留 4096 字节诊断正文，Display 不输出正文。SSE decoder 在字节层处理 UTF-8、LF/CRLF/CR、多行 data、BOM 和注释，按上限成帧；EOF 本身不是协议成功标记。OpenAI 要求 finish_reason 与 `[DONE]`，Anthropic 要求 stop reason 与 message_stop。

```sh
# 无网络、无凭证的完整工具闭环和消息转换示例
cargo run -p rpi-ai --example tool_calling --features test-util --offline
cargo run -p rpi-ai --example model_handoff --offline

# 真实模型，仅显式运行时访问远端
MODEL=my-model BASE_URL=http://localhost:8000/v1 API_KEY=local \
  cargo run -p rpi-ai --example chat -- '你好'
# 实时输出：--example streaming；Anthropic：PROTOCOL=anthropic
# 两个真实调用示例的 MAX_TOKENS 默认 1024，可显式覆盖。

# SDK 检查
cargo fmt --all -- --check
cargo clippy -p rpi-ai --all-targets --all-features --locked --offline -- -D warnings
cargo test -p rpi-ai --all-features --locked --offline
cargo doc -p rpi-ai --no-deps --all-features --locked --offline
```

`test-util` feature 提供 `api::scripted::ScriptedAdapter`，按 FIFO 消费脚本，支持事件、错误、屏障和延时，且可读取请求快照验证上层行为。默认 feature 不导出该测试适配器。

`tests/http_protocols.rs` 启动本机回环 HTTP fixture，需要环境允许本地监听；不会访问在线模型。受限沙箱可单独运行无网络测试：

```sh
cargo test -p rpi-ai --all-features --lib --test stream_contract --test config_transform --locked --offline
```

SDK 负责模型请求、流式解析和消息转换。工具执行、Agent Loop、会话持久化和权限控制由上层应用实现。
