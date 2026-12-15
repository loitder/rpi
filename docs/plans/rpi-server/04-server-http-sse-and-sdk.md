# Plan 04（M4 & M5）：`rpi-server`（路线 1 HTTP/SSE/OpenAPI）落地、SDK 验证与路线 2 预留

> **所属总设计**：[`docs/rpi-server-design.md`](../../rpi-server-design.md)  
> **前置条件**：M3 完成（全仓概念与四层模型已完全统一，测试全绿）  
> **核心目标**：
> 1. 新建 `crates/rpi-server`，落地传输无关的 `ServerCore` 与路线 1 的 `axum` HTTP REST + SSE + OpenAPI 3.1 适配层；
> 2. 在 `apps/rpi-cli` 中提供 `rpi serve` 与 `rpi serve openapi` 入口；
> 3. 完成端到端契约测试、多语言 SDK 生成验证，并为后续路线 2（JSON-RPC / ACP）验证解耦边界。

---

## 1. Crate 结构与模块划分

在工作区新增 `crates/rpi-server`（同时加入根目录 `Cargo.toml` 的 `members`）：

```text
crates/rpi-server/
├── Cargo.toml                  // 依赖 rpi-protocol(features=["openapi"]), rpi-harness, rpi-ai, axum, tower-http, utoipa, tokio, tokio-stream
└── src/
    ├── lib.rs                  // 公共导出 ServerCore, ServerConfig, HttpServer, build_router, openapi_doc
    ├── error.rs                // ServerError -> ApiErrorEnvelope + HTTP StatusCode 集中映射（遵守 rpi-rust-style）
    ├── config.rs               // ServerConfig, ListenAddr(Tcp | Unix), AuthConfig, AllowedRoots, PolicyCeiling, IdleUnloadConfig
    ├── core/
    │   ├── mod.rs              // 传输无关 ServerCore（所有业务用例入口，不含任何 axum/HTTP 类型）
    │   ├── models.rs           // ModelRegistry：多 Provider / 多 Model Profile 托管与凭证隔离
    │   ├── approvals.rs        // 全局 approvalId -> sessionId 索引，支撑扁平路由 /v1/approvals/{id}/reply
    │   ├── events.rs           // EventHub：单会话与全局事件分发、每会话有界回放环形缓冲（支撑 Last-Event-ID）、慢消费者滞后检测
    │   ├── idempotency.rs      // IdempotencyStore：(sessionId, Idempotency-Key) -> RunId（含请求指纹冲突检测 409）
    │   └── lifecycle.rs        // 空闲会话自动卸载任务（idle + 0 活跃订阅超过阈值释放写锁）与优雅关闭编排
    └── http/
        ├── mod.rs              // axum Router 组装、TCP & Unix Socket(0600) 双监听器、优雅停机
        ├── middleware.rs       // X-Request-Id 生成与透传、Bearer Token 鉴权、CORS / Origin 校验
        ├── openapi.rs          // utoipa::OpenApi 汇聚全部路径与 Schema，暴露 GET /openapi.json
        ├── routes/
        │   ├── system.rs       // /healthz, /readyz, /v1/info, /v1/config, /v1/models
        │   ├── sessions.rs     // /v1/sessions, /{id}, /open, /close, /fork, /resources, /items, /compact, /tree, /checkout
        │   ├── runs.rs         // /v1/sessions/{id}/runs, /{runId}, /wait, /steps, /inputs, /cancel
        │   ├── approvals.rs    // /v1/approvals, /{approvalId}, /{approvalId}/reply
        │   └── events.rs       // GET /v1/sessions/{id}/events, GET /v1/events (SSE + 15s keepalive + Last-Event-ID)
        └── extract.rs          // JSON 解析错误 / 路径参数错误统一转为 ApiErrorEnvelope（400/422）
```

---

## 2. M4 核心实现要点

### 2.1 `ServerCore` 传输无关设计（为路线 2 留门）
- 所有业务方法定义在 `ServerCore` 上（例如 `create_session`、`open_session`、`get_session`、`list_sessions`、`start_run`、`wait_run`、`enqueue_input`、`cancel_run`、`list_steps`、`reply_approval`、`subscribe_session`、`subscribe_global`），参数与返回值全部使用 `rpi-protocol` 类型，错误统一返回 `ServerError`。
- 严禁在 `core/` 中引入 `axum`、`http`、`hyper` 等任何 HTTP 依赖，保证未来新增 `crates/rpi-server/src/rpc/` 或 `acp/` 时直接调用同一个 `ServerCore`。

### 2.2 安全边界与策略上限（`config.rs` & `core/`）
1. **非 loopback 强制鉴权**：当 `ListenAddr::Tcp(addr)` 且 `!addr.ip().is_loopback()` 时，若未配置有效 Bearer Token，启动阶段直接失败拒绝监听。
2. **目录白名单**：若配置了 `allowed_roots`，创建会话时对 `cwd` 做 `canonicalize` 后校验必须位于白名单内，否则返回 `403 workspace_not_allowed`。
3. **权限策略上限**：客户端请求中的 `permissions` 与服务端全局上限合并求交（服务端配置的 `deny` 与强制 `ask` 规则不可被客户端覆盖；若服务端禁止 `auto-approve`，客户端请求 `auto-approve` 直接返回 `403 policy_ceiling_exceeded`）。
4. **凭证零泄露**：`GET /v1/models` 与 `GET /v1/config` 只返回 `ModelInfo` 和脱敏字段，任何情况下不序列化 `Secret` / `api_key`。

### 2.3 关键协议语义核查
- **幂等提交**：`POST /v1/sessions/{id}/runs` 携带 `Idempotency-Key` 时，相同 `(sessionId, key)` 且请求摘要一致直接返回原 `Run`；若 key 相同但请求体不同，返回 `409 idempotency_conflict`。
- **扁平审批索引**：Session Owner 发出 `approval.requested` 时，`ApprovalIndex` 登记 `approvalId -> sessionId`；`POST /v1/approvals/{approvalId}/reply` 通过索引路由到目标 `SessionHandle::respond_approval`，并在会话关闭/卸载时自动清理失效索引。
- **零竞态 SSE 建连**：
  1. 先订阅 `EventHub` 广播通道；
  2. 再读取当前权威 `Session` 快照与 `pendingApprovals`（记录 `anchor_event_seq`）；
  3. 发送首帧 `stream.connected`；
  4. 过滤掉 `event_seq <= anchor_event_seq` 的重复帧，后续按序推流；
  5. 若客户端带 `Last-Event-ID`，先尝试从有界环形缓冲补发；无法衔接则发 `stream.resync_required`。
- **Unix Socket 支持**：启动 `unix://PATH` 时清理残留失效 socket 文件（确认无活跃监听进程后），绑定后立即设置权限 `0600`，退出时清理 socket 文件。

### 2.4 `apps/rpi-cli` 接入 `rpi serve`
- 新增子命令：
  - `rpi serve [--listen 127.0.0.1:4096 | unix:///path] [--config ...] [--token ...] [--allowed-roots ...] [--idle-unload-seconds ...]`
  - `rpi serve openapi [--out openapi.json]`（离线导出 OpenAPI 3.1 JSON，无需启动网络端口）。

---

## 3. M4 端到端契约测试矩阵（`crates/rpi-server/tests/`）

使用本地 mock LLM HTTP fixture（不依赖外网和真实 API Key）构建完整集成测试：

1. **完整多步 + 审批闭环**：`POST /v1/sessions` → 开 SSE 校验首帧 `stream.connected` → `POST /runs` → 校验 `step.started(1)`、`item.delta (reasoning_delta + text_delta)`、`approval.requested` → `POST /v1/approvals/{id}/reply (allow_once)` → 校验 `approval.resolved`、`step.completed(1, usage)`、`step.started(2)`、`run.completed` → `GET /runs/{id}/steps` 与 `GET /items` 分页核对。
2. **无头 SDK 极简闭环**：不开 SSE，仅 `POST /sessions` → `POST /runs`（带 `Idempotency-Key` 重复发两次验证不重跑）→ `GET /runs/{id}/wait`（含短超时 `408` 不取消 + 再调拿到终态 `200`）。
3. **竞态与约束校验**：
   - 忙时再调 `POST /runs` 必返 `409 session_busy`（附 `activeRunId`）；
   - `POST /runs/{stale}/inputs` 必返 `409 stale_run`；
   - 多客户端同时应答同一审批：相同决策幂等 `200`，冲突决策 `409 approval_conflict`；
   - 命中强制 `ask` 规则时 `allowedDecisions` 不含 `allow_session`，硬传 `allow_session` 返回 `422`。
4. **只读与生命周期隔离**：未加载会话调 `GET /v1/sessions`、`GET /v1/sessions/{id}`、`GET /items` 返回 `loaded: false` 且不占写锁；`POST /fork` 生成独立子会话。
5. **断线与慢消费者**：带 `Last-Event-ID` 命中缓冲自动补发；超出缓冲窗口收到 `stream.resync_required`；慢消费端不阻塞其他客户端和 Run 结算。
6. **安全与传输**：非 loopback 无 token 启动失败；越界 `cwd` 返 `403`；错误 token 返 `401`；Unix Socket 监听权限 `0600` 且可正常收发请求；`GET /openapi.json` 解析为合法 OpenAPI 3.1 JSON。

---

## 4. M5：多语言 SDK 验证与后续路线 2 演进

### 4.1 SDK 生成与烟测验证
- 使用 `rpi serve openapi --out openapi.json` 导出契约文件。
- 用标准 OpenAPI 生成工具（如 TypeScript `openapi-typescript` / Python `openapi-python-client`）验证导出 Schema 无非法引用、判别联合类型清晰可用。
- 在示例目录提供一个极简 SDK 封装示例（封装 `promptAndWait()` + SSE 事件迭代器），验证 10 行以内代码即可完成调用。

### 4.2 后续扩展清单（按需启动，不阻塞首期交付）
1. **CLI / TUI 瘦客户端模式**：给 `rpi-cli` 增加 `--connect http://... | unix://...`，让本地 CLI/TUI 直接作为 `rpi-server` 的标准客户端。
2. **路线 2（JSON-RPC 2.0 / ACP over `stdio://` / `ws://`）**：
   - 在 `crates/rpi-server` 下新增 `src/rpc/` 或 `src/acp/` 模块，直接调用既有 `ServerCore`；
   - 复用同一套 `rpi-protocol` 四层模型与 `ServerEvent`，无需改动 `rpi-harness`、`rpi-agent`、`rpi-ai`。
3. **高级能力扩展**：按真实需求再引入客户端托管动态工具、结构化用户输入（`requiredAction.type = "user_input"`）、OS 沙箱隔离与 OpenAI Responses API 适配器。

---

## 5. 最终验收门禁

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo test -p rpi-agent --example agent --locked
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
```
