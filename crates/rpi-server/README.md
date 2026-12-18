# rpi-server

`rpi` 的统一控制面服务（`Session → Run → Step → Item` + `Approval`），为 `rpi-cli`（TUI / 无头执行）、Web / Desktop / IDE 客户端及多语言 SDK 提供单一执行宿主与 HTTP REST / SSE / OpenAPI 3.1 控制面。

## 核心接口与分层

- **传输无关核心（`rpi_server::core::ServerCore`）**：
  - 零 `axum` / `http` / `hyper` / `tower-http` 依赖，以 Rust `async fn` 暴露全部业务用例，统一返回 `rpi-protocol` DTO 与 `ServerError`。
  - 内部托管 `ModelRegistry`（凭证严格隔离）、`EventHub`（有界环形回放缓冲与零竞态订阅锚点）、`ApprovalIndex`（全局 `/v1/approvals/*` 索引）、`IdempotencyStore`（SHA-256 请求体冲突检测）与后台空闲卸载任务。
- **纯注入宿主装配与生命周期（`rpi_server::bootstrap`）**：
  - `assemble_from_loaded` / `ServerHost::from_loaded` 接收由 `rpi-config` 加载好的 `LoadedConfig`（本 crate 不直接读取或解析 TOML 文件），完成 `${ENV_VAR}` 凭证展开、模型注册表构建与 `WorkspaceConfig` 注入。
  - `ServerHost` 集中持有 `Arc<ServerCore>`、已连接的 stdio `McpConnection` 列表与后台空闲卸载任务，由本地嵌入式 `rpi` 与常驻 `rpi serve` 共用。
- **HTTP / SSE 传输适配（`rpi_server::http`）**：
  - `HttpServer` / `build_router` 提供 HTTP REST + SSE（15s keepalive + `Last-Event-ID` 回放）+ 实时 `GET /openapi.json`（`openapi_doc()`），支持本地 TCP、强制 Bearer 鉴权的非 loopback TCP 与 `0600` 权限 Unix Domain Socket。

## 启动与离线导出

```sh
# 本地 TCP（默认 127.0.0.1:4096，自动合并 ~/.rpi/config.toml 与工作区配置）
rpi serve

# 指定配置与本机 Unix Domain Socket（自动 chmod 0600）
rpi serve --config config.toml --listen unix:///tmp/rpi.sock

# 非 loopback TCP（强制要求有效 Bearer Token）
rpi serve --listen 0.0.0.0:4096 --token "$RPI_SERVER_TOKEN" --allowed-roots "$(pwd)"

# 离线导出 OpenAPI 3.1 规范（无需模型配置或开启端口）
rpi serve openapi --out openapi.json
```

## Rust 嵌入（`ServerHost`）

```rust,no_run
use rpi_config::LoadedConfig;
use rpi_policy::{CliPolicyArgs, WorkspaceTrust};
use rpi_server::{BootstrapOverrides, HttpServer, ServerHost};
use std::path::Path;

async fn run_embedded_server() -> Result<(), Box<dyn std::error::Error>> {
    let cwd = std::env::current_dir()?;
    let loaded = LoadedConfig::discover_and_load(
        Some(Path::new("config.toml")),
        &cwd,
        WorkspaceTrust::Trusted,
        &CliPolicyArgs::default(),
    )?;
    let host = ServerHost::from_loaded(loaded, BootstrapOverrides::default()).await?;
    let http = HttpServer::bind(host.core().clone()).await?;
    http.serve_with_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    host.shutdown().await?;
    Ok(())
}
```

## 端点速查

| 分类 | 端点 |
| --- | --- |
| 系统与模型 | `GET /healthz`、`GET /readyz`、`GET /openapi.json`、`GET /v1/info`、`GET /v1/config`、`GET /v1/models` |
| 会话与资源 | `GET/POST /v1/sessions`、`GET/PATCH/DELETE /v1/sessions/{sessionId}`（含离线元数据更新、空闲切模型 `modelId` 与安全删除）、`POST .../open`、`POST .../close`、`POST .../fork`、`GET .../resources`、`POST .../skills/{name}/expand` |
| 历史与对话树 | `GET .../items`、`POST .../compact`、`GET .../tree`、`POST .../checkout` |
| 任务与控制 | `GET/POST .../runs`（`Idempotency-Key`）、`GET .../runs/{runId}`、`GET .../wait`、`GET .../steps`、`POST/DELETE .../inputs`（`steer` / `follow_up`）、`POST .../cancel` |
| 审批与 SSE | `GET /v1/approvals`、`GET /v1/approvals/{approvalId}`、`POST /v1/approvals/{approvalId}/reply`、`GET /v1/sessions/{sessionId}/events`、`GET /v1/events` |

完整线协议、`config.toml` 配置项、错误码映射与 SSE 事件定义见 [控制面 API 与线协议规范](../../docs/api.md)，整体分层见 [整体架构](../../docs/architecture.md)。

## 离线 SDK 示例

```sh
cargo run -p rpi-server --example sdk_client
```
