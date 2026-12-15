# `rpi-server`

Unified control-plane server for `rpi` (`Session -> Run -> Step -> Item` + `Approval`), serving CLI/TUI, Web/Desktop/IDE clients, and multi-language SDKs through a single execution host.

## Architecture

`rpi-server` cleanly separates core orchestration from transport adapters:

- **Transport-Independent Core (`rpi_server::core::ServerCore`)**:
  - Contains **zero** `axum`, `http`, `hyper`, or `tower-http` dependencies.
  - Exposes all business operations as Rust `async fn` returning `rpi-protocol` DTOs and `ServerError` (`create_session`, `open_session`, `list_sessions`, `start_run`, `wait_run`, `reply_approval`, `subscribe_session`, `subscribe_global`, `shutdown`, etc.).
  - Owns `ModelRegistry` (with strict API key isolation), `EventHub` (bounded per-session replay ring buffer + zero-race subscription anchors + lag detection), `ApprovalIndex` (flat `/v1/approvals/*` routing), `IdempotencyStore` (SHA-256 payload conflict detection), and the background idle-unload lifecycle task.
- **Route 1 Transport (`rpi_server::http`)**:
  - `axum` HTTP REST control plane + Server-Sent Events (SSE) with 15s keepalive and `Last-Event-ID` replay.
  - Native loopback TCP (`127.0.0.1:4096`), authenticated non-loopback TCP (`0.0.0.0:4096` — mandatory Bearer token), and local Unix Domain Socket (`unix:///tmp/rpi.sock`, `0600` permissions, stale socket cleanup).
  - Live OpenAPI 3.1 contract served at `GET /openapi.json` and exportable offline via `rpi serve openapi`.
- **Route 2 Extension Boundary (Future JSON-RPC 2.0 / ACP)**:
  - Future transports (such as `src/rpc/` or `src/acp/` over `stdio://` or `ws://`) simply wire framing and method dispatch onto the exact same `Arc<ServerCore>` and `rpi-protocol` types without modifying `rpi-harness`, `rpi-agent`, or `rpi-ai`.

## CLI Usage

Start a local server using your existing `agent.local.json` (or a multi-model server config):

```sh
# Local TCP (default 127.0.0.1:4096)
rpi serve --config agent.local.json

# Local Unix Domain Socket (chmod 0600)
rpi serve --listen unix:///tmp/rpi.sock --config agent.local.json

# Non-loopback TCP (Bearer token is mandatory)
rpi serve --listen 0.0.0.0:4096 --token "$RPI_SERVER_TOKEN" --allowed-roots /workspace

# Export OpenAPI 3.1 contract offline (no model config or open port required)
rpi serve openapi --out openapi.json
```

## Example SDK Client

Run the self-contained offline SDK example:

```sh
cargo run -p rpi-server --example sdk_client
```
