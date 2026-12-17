---
name: rpi-rust-style
description: 在 rpi 工作区编写、重构或审查 Rust 代码时，应用本项目的代码风格、API 约定与工程实践（错误集中、*Options 配置、克制抽象、设计注释与安全门禁）。
---

# rpi Rust 实践与代码风格

仅适用于当前 `rpi` 工作区。编写、重构或审查 Rust 代码时遵循以下约定。

## 1. 错误类型集中到 `src/error.rs`

- 优先将错误类型（包括错误分类枚举）及其构造器、`Display`、`Error`、`From` 等相关实现放在所属 crate 的 `src/error.rs`，避免散落在 `types.rs`、`tool.rs`、`hooks.rs` 或 `events.rs` 等业务模块中造成混淆。
- 业务模块引用错误类型，crate 根模块按需统一重导出。
- 集中的是定义位置，不要求将不同语义的错误合并成一个大枚举。独立子模块确有需要时，可以使用该模块下的 `error.rs`；其他例外应有具体的结构或维护理由。
- 整理现有代码时保留对外导出路径、错误语义及错误源链；除非任务要求，不顺带改动错误处理行为。

## 2. 克制、扁平的抽象与模块粒度

- **拒绝空壳文件与透传包装**：如果一个文件或结构体只做一层无意义透传（例如只把参数再转发一次），直接内联或合并到所属核心模块，不人为制造层次。
- **控制调用嵌套与文件拆分**：避免 `loop -> run -> run.drive` 这类过深间接层，也避免把紧密耦合的小逻辑拆成过多碎片文件。
- **拒绝冗余平行 Trait**：能通过单一 trait 或轻量类型化适配表达的能力（参考 `rig` / `pi` 的工具抽象思路），不要拆成两套平行的 trait 体系。
- **状态机保持直观合理区间**：状态数量以“一眼看懂流转图”为准（例如 `PreparingStep → Generating → ExecutingTools → FinishingStep`），不堆砌细碎过渡态，也不引入没有真实消费方的中间组件。
- **命名直白“说人话”**：类型名、模块名、阶段枚举须直接反映真实职责，禁止跨层复用同名异义类型（如多处出现语义冲突的 `Context` / `State` / `Handle`）。

## 3. 对外 API 与配置风格

- **配置类型统一用 `*Options`**：面向初始化或运行的配置结构统一命名为 `*Options`（如 `AgentOptions`、`SessionOptions`、`WorkspaceOptions`、`RequestOptions`），避免在同一层混用 `*Spec`、`*Settings`、`*Config` 加多层 builder 造成初始化割裂。
- **协议前向兼容**：对外协议与事件枚举按需标记 `#[non_exhaustive]`，确保客户端遇到未知变体时可安全降级。
- **优先成熟生态，不手搓基础设施**：CLI 参数解析（`clap`）、TUI（`ratatui`）、HTTP/SSE（`axum`）、错误派生（`thiserror`）、OpenAPI（`utoipa`）等优先采用成熟 crate。

## 4. 注释、文档与编译红线

- **关键设计写“为什么”注释**：在状态机关键流转节点、工具执行策略（如批处理/串行约束）、安全规范化与防绕过逻辑处，用简洁注释写明**设计意图与防护理由**，避免读者只看代码不知其所以然。
- **零告警文档与 Lint**：
  - 遵守工作区 `unsafe_code = "forbid"`、`missing_docs = "warn"`、`broken_intra_doc_links = "deny"`。
  - 所有改动必须通过 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` 与 `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked`。

## 5. 零历史包袱与测试隔离

- **彻底清理而非叠加**：重构或替换设计时直接删除旧变体、serde 历史 `alias`、死代码与无用测试文件，不留“以防万一”的摆设实现。
- **测试隔离**：集成测试和临时验证统一使用 `tempfile` 临时目录，不读写或污染仓库工作目录，不依赖真实外网或真实 API Key（离线可跑）。
