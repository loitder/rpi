# rpi-server 重构与实施执行总览

> **前置必读**：所有分步计划均严格服从整体设计文档 [`docs/rpi-server-design.md`](../../rpi-server-design.md) 中确立的四层领域模型（`Session → Run → Step → Item`）、命名禁区与系统不变量。

---

## 1. 里程碑依赖关系

遵循 crate 依赖 DAG，确保**每个 Milestone 结束时全仓均可编译并通过完整 CI 检查**，避免跨 crate 长期破损：

```mermaid
flowchart LR
    M1["M1: rpi-ai Reasoning<br/>+ rpi-agent Turn → Step"] --> M2["M2: rpi-protocol<br/>行业标准契约重写"]
    M2 --> M3["M3: rpi-harness Schema v3<br/>+ SessionStore + rpi-cli 适配"]
    M3 --> M4["M4: rpi-server (路线 1)<br/>HTTP/SSE/OpenAPI + rpi serve"]
    M4 --> M5["M5: SDK 生成验证<br/>+ 路线 2 (ACP/JSON-RPC) 预留"]
```

| 里程碑 | 执行计划文件 | 主要涉及 Crate | 核心交付 |
| --- | --- | --- | --- |
| **M1** | [01-ai-reasoning-and-agent-step.md](01-ai-reasoning-and-agent-step.md) | `rpi-ai`, `rpi-agent`, `rpi-harness`(调用适配) | 打通 OpenAI 兼容端与 Anthropic 的 Reasoning 全链路；清除 `rpi-agent` 内全部 `Turn` 命名，统一为 `Run → Step` 并透出 `step_index` 与 `usage` |
| **M2** | [02-protocol-redesign.md](02-protocol-redesign.md) | `rpi-protocol` | 零包袱重写标准契约：带前缀 ID、多模态 `ContentPart`、`Session`/`Run`/`StepSummary`/`Item`/`ApprovalRequest`/`ServerEvent`/`ListPage`/`ApiError` 与 `openapi` feature |
| **M3** | [03-harness-alignment-and-store.md](03-harness-alignment-and-store.md) | `rpi-harness`, `rpi-cli` | 对齐新 `rpi-protocol`、JSONL 升级 Schema v3、接通 `Thinking` 流与单步 `usage`、新增无锁只读 `SessionStore` 与 `fork`、`rpi-cli` 同步适配 |
| **M4 & M5** | [04-server-http-sse-and-sdk.md](04-server-http-sse-and-sdk.md) | `rpi-server`(新建), `rpi-cli` | 实现传输无关 `ServerCore` + `axum` HTTP/SSE/Unix Socket/OpenAPI 3.1 + `rpi serve` + 端到端契约测试 + SDK 验证与路线 2 挂载规范 |

> **合并执行提示**：M2 会破坏性地重写 `crates/rpi-protocol` 的公开类型，若希望单个提交内全仓保持绿色，M2 与 M3 可以在同一个特性分支上依次完成（先写 `rpi-protocol` 及其单测并通过 `-p rpi-protocol`，紧接着在 M3 迁完 `rpi-harness` 与 `rpi-cli` 后跑全仓门禁）。

---

## 2. 全局执行纪律（每个 Plan 必检）

### 2.1 概念一致性检查清单

每次提交代码前，对照 [`docs/rpi-server-design.md`](../../rpi-server-design.md#2-全局统一词汇表与系统不变量) 逐项核对：

- [ ] **无废弃词汇回流**：新增或重构的公共 API、事件、配置、文档中不再出现二义性的 `Turn`（外层统一 `Run`，内层统一 `Step`）、不再出现对外裸 `u64` ID、不再出现 `PromptInput` 或 `max_model_requests`。
- [ ] **四层归属不串层**：`Session` 管持久状态与配置，`Run` 管单次任务与 `maxSteps`，`Step` 管单步推理/工具与精确单步 `usage`，`Item` 管统一历史与流式展示。
- [ ] **错误类型集中组织**：遵守 `.agents/skills/rpi-rust-style/SKILL.md` —— 每个 crate 的错误类型、分类枚举与 `Display`/`Error`/`From` 统一集中在该 crate（或独立子模块）的 `error.rs`。
- [ ] **工作区 Lint 合规**：`unsafe_code = "forbid"`、所有公开项补齐 rustdoc（`missing_docs = "warn"`）、无失效文档链接（`broken_intra_doc_links = "deny"`）。
- [ ] **不变量未破坏**：日志先确认落盘再推进副作用；只读查询绝不拿写锁；`recordSeq` 与 `eventSeq` 严格分开；审批保持 fail-closed 且不越过显式 `deny`/强制 `ask`。

### 2.2 标准验证门禁

每个 Milestone 收尾必须通过以下与 CI 一致的命令：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo test -p rpi-agent --example agent --locked
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
```
