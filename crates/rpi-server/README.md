# `rpi-server`

Unified control-plane server for `rpi` (`Session -> Run -> Step -> Item` + `Approval`), serving CLI/TUI, Web/Desktop/IDE clients, and multi-language SDKs through a single execution host.

## Architecture

`rpi-server` cleanly separates core orchestration, configuration/host lifecycle, and transport adapters:

- **Transport-Independent Core (`rpi_server::core::ServerCore`)**:
  - Contains **zero** `axum`, `http`, `hyper`, or `tower-http` dependencies.
  - Exposes all business operations as Rust `async fn` returning `rpi-protocol` DTOs and `ServerError` (`create_session`, `open_session`, `update_session`, `expand_skill`, `list_sessions`, `start_run`, `wait_run`, `reply_approval`, `subscribe_session`, `subscribe_global`, `shutdown`, etc.).
  - Owns `ModelRegistry` (with strict API key isolation), `EventHub` (bounded per-session replay ring buffer + zero-race subscription anchors + lag detection), `ApprovalIndex` (flat `/v1/approvals/*` routing), `IdempotencyStore` (SHA-256 payload conflict detection), and the background idle-unload lifecycle task.
- **Unified Configuration & Host Lifecycle (`rpi_server::bootstrap`)**:
  - `ConfigFile` is the single `camelCase` `rpi.json` loader across the workspace (strict `deny_unknown_fields`, `${ENV_VAR}` secret expansion with startup validation, automatic redaction in `Debug`/API/logs).
  - `ServerHost` owns `Arc<ServerCore>`, stdio `McpConnection` lifecycles, and the optional idle unloader, shared by both embedded `rpi` and daemon `rpi serve`.
- **Route 1 Transport (`rpi_server::http`)**:
  - `axum` HTTP REST control plane + Server-Sent Events (SSE) with 15s keepalive and `Last-Event-ID` replay.
  - Native loopback TCP (`127.0.0.1:4096`), authenticated non-loopback TCP (`0.0.0.0:4096` — mandatory Bearer token), and local Unix Domain Socket (`unix:///tmp/rpi.sock`, `0600` permissions, stale socket cleanup).
  - Live OpenAPI 3.1 contract served at `GET /openapi.json` and exportable offline via `rpi serve openapi`.
- **Route 2 Extension Boundary (Future JSON-RPC 2.0 / ACP)**:
  - Future transports simply wire framing and method dispatch onto the exact same `Arc<ServerCore>` and `rpi-protocol` types without modifying `rpi-harness`, `rpi-agent`, or `rpi-ai`.

## Unified `rpi.json` Configuration

Discovery precedence: `--config <PATH>` → `RPI_CONFIG` → `<cwd>/rpi.json` → `$XDG_CONFIG_HOME/rpi/config.json` (fallback `$HOME/.config/rpi/config.json`).

```json
{
  "defaultModel": "claude-sonnet",
  "models": [
    {
      "id": "claude-sonnet",
      "provider": "anthropic",
      "api": "anthropic-messages",
      "baseUrl": "https://api.anthropic.com",
      "model": "claude-sonnet-4-5",
      "apiKey": "${ANTHROPIC_API_KEY}",
      "maxTokens": 8192,
      "reasoning": "medium"
    }
  ],
  "defaults": {
    "maxSteps": 32,
    "permissions": { "mode": "ask", "rules": [] },
    "skillDirectories": []
  },
  "mcpServers": [],
  "server": {
    "listen": "127.0.0.1:4096",
    "token": "${RPI_SERVER_TOKEN}",
    "allowedRoots": [],
    "allowedOrigins": [],
    "allowAutoApprove": false,
    "idleUnloadSeconds": null
  }
}
```

## CLI Usage

```sh
# Local TCP (default 127.0.0.1:4096; auto-discovers rpi.json)
rpi serve

# Explicit config & Unix Domain Socket (chmod 0600)
rpi serve --config rpi.json --listen unix:///tmp/rpi.sock

# Non-loopback TCP (Bearer token is mandatory)
rpi serve --listen 0.0.0.0:4096 --token "$RPI_SERVER_TOKEN" --allowed-roots "$(pwd)"

# Export OpenAPI 3.1 contract offline (no model config or open port required)
rpi serve openapi --out openapi.json
```

## Embedding with `ServerHost`

```rust,no_run
use rpi_server::{BootstrapOverrides, HttpServer, ServerHost};

async fn run_embedded_server() -> Result<(), Box<dyn std::error::Error>> {
    let host = ServerHost::from_config_file("rpi.json", BootstrapOverrides::default()).await?;
    let http = HttpServer::bind(host.core().clone()).await?;
    http.serve_with_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    host.shutdown().await?;
    Ok(())
}
```

## Key HTTP Endpoints

| Area | Endpoints |
| --- | --- |
| System & Models | `GET /healthz`, `GET /readyz`, `GET /openapi.json`, `GET /v1/info`, `GET /v1/config`, `GET /v1/models` |
| Sessions & Resources | `GET/POST /v1/sessions`, `GET/PATCH /v1/sessions/{sessionId}` (supports idle `modelId` switch & `options`), `POST .../open`, `POST .../close`, `POST .../fork`, `GET .../resources`, `POST .../skills/{name}/expand` |
| History & Tree | `GET .../items`, `POST .../compact`, `GET .../tree`, `POST .../checkout` |
| Runs & Controls | `GET/POST .../runs` (`Idempotency-Key`), `GET .../runs/{runId}`, `GET .../wait`, `GET .../steps`, `POST/DELETE .../inputs` (`steer` / `follow_up`), `POST .../cancel` |
| Approvals & SSE | `GET /v1/approvals`, `GET /v1/approvals/{approvalId}`, `POST /v1/approvals/{approvalId}/reply`, `GET /v1/sessions/{sessionId}/events`, `GET /v1/events` |

Full wire contract and error-code mapping: [rpi-server Design & API Spec](../../docs/rpi-server-design.md).

## Example SDK Client

Run the self-contained offline `rpi-client` SDK example:

```sh
cargo run -p rpi-server --example sdk_client
```
