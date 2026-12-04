# rpi

Rust 流式模型 SDK。当前仓库聚焦 `rpi-ai`，支持 OpenAI Chat Completions 和 Anthropic Messages。

`rpi-ai` 采用显式 Provider/Model 配置、按消费推进的流、统一内容块事件和独立失败/部分结果类型，默认传输使用 reqwest 连接池。调用方式、配置、资源限制及示例见 [SDK 说明](crates/rpi-ai/README.md)，接口与语义见 [设计文档](docs/rpi-ai-design.md)。

需要 Rust 1.94.0；`rust-toolchain.toml` 固定了工具链及 rustfmt、clippy 组件。

```sh
# 无网络、无凭证，应用显式执行一次工具并继续会话
cargo run -p rpi-ai --example tool_calling --features test-util --offline
cargo run -p rpi-ai --example model_handoff --offline

# SDK 完整检查；HTTP fixture 需要允许本地监听
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
cargo test --workspace --all-features --locked --offline
cargo doc --workspace --no-deps --all-features --locked --offline
```

首次构建需要下载依赖，可先运行 `cargo fetch --locked`，再执行上面的离线命令。测试仅使用脚本数据和本机回环 HTTP 服务，不需要模型凭证。

真实模型示例从环境变量读取端点、模型和凭证，参见 SDK 说明。凭证文件和本地环境文件应保留在 Git 忽略范围内。
