# `rpi-client`

`rpi` 控制面的官方 Rust SDK 与双传输客户端抽象。

所有 Rust 前端（含 `apps/rpi-cli` 与嵌入式应用）均通过统一的 `RpiClient` trait 和廉价可 `Clone` 的 `Client` 句柄访问控制面，参数与返回值 100% 为 `rpi-protocol` 契约类型，确保本地嵌入式与远程 HTTP/SSE（TCP / Unix Socket）语义完全等价。

## 传输实现

| 实现 | Feature | 传输方式 | 适用场景 |
| --- | --- | --- | --- |
| `HttpClient` | 默认启用 | TCP `http://` / `https://` 与 Unix Domain Socket `unix:///path/to/rpi.sock` | 连接远程或本机常驻 `rpi serve`；内置 Bearer 认证、`Idempotency-Key`、结构化 `ApiErrorBody` 解码与 `Last-Event-ID` 指数退避 SSE 自动重连 |
| `LocalClient` | `embedded` | 进程内零网络直调 `Arc<rpi_server::ServerCore>` | 单进程零端口嵌入式运行（如本地 `rpi` / `rpi run`） |

## 远程接入示例（`HttpClient`：TCP / Unix Socket + SSE）

```rust,no_run
use futures::StreamExt;
use rpi_client::{Client, ClientError};
use rpi_protocol::{CreateSessionRequest, Input, ServerEventPayload, StartRunRequest};

async fn run_remote() -> Result<(), ClientError> {
    // 同时支持 "http://127.0.0.1:4096"、"https://..." 与 "unix:///tmp/rpi.sock"
    let client = Client::connect("http://127.0.0.1:4096", std::env::var("RPI_SERVER_TOKEN").ok())?;

    let session = client.create_session(CreateSessionRequest::default()).await?;
    let mut events = client.subscribe_session(&session.id, None).await?;

    let run = client
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("Summarize this repository"),
                max_steps: None,
                options: None,
            },
            Some("req-1"),
        )
        .await?;

    while let Some(frame) = events.next().await {
        let event = frame?;
        if matches!(event.payload, ServerEventPayload::RunCompleted { .. }) {
            break;
        }
    }

    let settled = client.wait_run(&session.id, &run.id, 30_000).await?;
    println!("{}", settled.output_text.as_deref().unwrap_or(""));
    Ok(())
}
```

> 离线可运行的端到端示例见 [`crates/rpi-server/examples/sdk_client.rs`](../rpi-server/examples/sdk_client.rs)（`cargo run -p rpi-server --example sdk_client`）。

## 嵌入式接入示例（`LocalClient`，需启用 `embedded` feature）

```toml
[dependencies]
rpi-client = { path = "../rpi-client", features = ["embedded"] }
rpi-config = { path = "../rpi-config" }
rpi-server = { path = "../rpi-server" }
```

```rust,no_run
use rpi_client::Client;
use rpi_config::HostConfig;
use rpi_protocol::{CreateSessionRequest, Input, StartRunRequest};
use rpi_server::{BootstrapOverrides, ServerHost};
use std::path::Path;

async fn run_embedded() -> Result<(), Box<dyn std::error::Error>> {
    let host_cfg = HostConfig::discover_and_load(Some(Path::new("config.toml")))?;
    let host = ServerHost::from_host_config(host_cfg, BootstrapOverrides::default()).await?;
    let client = Client::local(host.core().clone());

    let session = client.create_session(CreateSessionRequest::default()).await?;
    let run = client
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("Check cargo test"),
                max_steps: None,
                options: None,
            },
            None,
        )
        .await?;
    let settled = client.wait_run(&session.id, &run.id, 30_000).await?;
    println!("{}", settled.output_text.as_deref().unwrap_or(""));

    host.shutdown().await?;
    Ok(())
}
```

## 核心类型与错误处理

- **`Client` / `RpiClient`**：覆盖系统探测、模型列表、会话生命周期（创建 / 打开 / 关闭 / 分叉 / 导出 / 前缀解析 / `PATCH` 切模型 / `gc` / `repair`）、外置载荷（`get_artifact` / `get_artifact_lines`）、资源与 Skill 展开（`expand_skill`）、分页历史、对话树（`session_tree` / `checkout_session`）、同源上下文与长会话治理（`get_session_context` / `prune_session` / `compact_session`）、Run 控制（启动 / 等待 / 步摘要 / `steer` / `follow_up` / 取消）、审批应答以及单会话/全局 `ClientEventStream`。
- **本机 Daemon 引擎（`rpi_client::daemon`）**：纯注入（不读环境变量、不依赖 `rpi-config`），提供 `DaemonSpec`、`DaemonStatus`、`StopDaemonOutcome`、`DaemonPidFile`、`connect_or_spawn`（无锁 `/readyz` 快路径 + `/v1/info` 协议主版本校验 + `daemon.lock` 排他防并发双起 + detached `rpi serve` 拉起与早退日志诊断）、`daemon_status`、`stop_daemon`（支持活跃 Run 保护与 `CloseMode::Force`）与 `read_log_tail`，由 `rpi-cli` 与 `rpi-desktop` 共享。
- **查询结构体与语义枚举**：`PageQuery`、`ListSessionsQuery`、`ListItemsQuery`、`ListRunsQuery`、`ListApprovalsQuery`、`CloseMode::{Graceful, Force}`、`TreeItems::{Omit, Include}`、`Endpoint::{Http, Unix}`。
- **`ClientError` 与 `DaemonError`（集中定义于 `src/error.rs`）**：
  - `ClientError::Api(Box<ApiErrorBody>)`：控制面返回的结构化协议错误（本地与 HTTP 共享同一错误码，提供 `api_code()`、`known_code()`、`is_not_found()`、`is_busy()`、`is_unauthenticated()`、`is_retryable()` 等辅助方法）；
  - `ClientError::Transport(String)`：网络、TLS 或 Unix Socket 连接错误；
  - `ClientError::Protocol(String)`：非预期 HTTP 状态、JSON 或 SSE 帧解码错误；
  - `ClientError::InvalidEndpoint(String)`：端点 URI 非法。

完整线协议、错误码与 SSE 事件定义见 [控制面 API 与线协议规范](../../docs/api.md)，整体架构见 [整体架构](../../docs/architecture.md)。
