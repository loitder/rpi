---
name: rpi-workflow
description: 在 rpi 工作区进行架构调研与方案设计、多阶段协同实现、TUI/CLI 交互优化、文档收敛瘦身、或执行代码校验与 Git 提交时使用。
---

# rpi 工程协作与交付工作流

仅适用于当前 `rpi` 工作区，按当前任务所处阶段执行对应清单。

## 1. Design-First（重大改动先设计、后写码）

涉及新子系统、跨 crate 协议调整或架构重构时：

1. **对标前沿主流 Harness**：先调研行业标杆（OpenAI Codex、Claude Code、OpenCode、Pi、Rig、DeepSeek、ACP / MCP 规范），提取经验证的核心原语与交互体验，同时主动剥离其历史包袱。
2. **产出两段式文档**：
   - **整体设计**：明确核心概念、领域模型、crate 边界、关键接口与系统不变量（作为唯一架构真相源）。
   - **分阶段执行 Plan**：拆分为边界清晰、可独立验证的 Phase（每个 Phase 写清改动范围与验收标准）。
3. **获批再开工**：当用户在讨论或评审方案阶段时，严禁提前动手改代码；待用户明确批准后再进入实现。

## 2. 多阶段实现：Leader + Subagent 协同模式

执行包含多个 Phase 的实现或重构计划时：

- **主 Agent（Leader）职责**：
  - 守护全仓概念一致性、领域模型与跨 crate 契约不漂移；
  - 将每个 Phase 拆成边界明确、输入输出清晰的任务派发给独立 Subagent；
  - 负责阶段间衔接、审查是否引入了冗余抽象或历史包袱、执行最终全量回归与门禁校验。
- **Subagent 职责**：专注单个 Phase 的实现与该阶段单元测试，严格遵循 `AGENTS.md` 与 `rpi-rust-style`。

## 3. TUI / CLI 交互设计基线

修改 `apps/rpi-cli` 的 TUI 或命令体验时，按以下准则自检：

- **Exception-First 静音原则**：正常安全态下底栏与界面保持安静、不制造视觉噪音；异常态（如 `No sandbox`、`Full Access`、`Repo policy ignored`）才用显眼颜色诚实提示。
- **只读与安全操作零打扰**：工作区内安全只读工具与只读 Shell 复合命令直接放行，不反复弹窗；无 `.rpi/policy.toml` 的普通目录直接进对话，不弹 Trust 门禁。
- **输出紧凑可读**：工具输出默认折叠摘要不霸屏，支持按需展开；审批选项提供合理的前缀级会话授权，避免整串长命令精确匹配。
- **防误触**：高频快捷键（如 `Shift+Tab`）仅在安全档位间切换（`Auto ↔ Read-only`），绝不意外切入 `Full Access`。

## 4. 文档收敛与瘦身

一个大特性或重构完成后：

- 删除临时、重复或过时的过程设计稿与旧方案，避免仓库残留冲突文档。
- 将最终有效内容收敛到高密度真相源：`README.md`、`docs/architecture.md`、`docs/api.md`、以及对应 crate 的 `README.md`。
- 如改动影响 `rpi-protocol` 或 `rpi-server` HTTP 路由，必须验证 OpenAPI 3.1 导出无误（若仓库跟踪 `openapi.json` 则同步刷新）：
  ```sh
  cargo run -p rpi-cli --locked -- serve openapi --out /tmp/rpi-openapi.json
  ```

## 5. Commit 规范与提交前检查清单

### Commit 规范（Conventional Commits）

- 格式：`<type>(<scope>)[!]: <subject>`（`<scope>` 可选，破坏性变更带 `!`）。
- 允许 `type`：`feat`、`fix`、`refactor`、`docs`、`test`、`chore`、`ci`、`perf`、`build`、`style`。
- 常用 `scope`：`ai`、`protocol`、`policy`、`agent`、`harness`、`server`、`client`、`cli`、`tui`、`permissions`、`docs`、`ci`。
- 标题简洁（≤ 72 字符，英文祈使句小写开头，末尾无句号），单次提交保持主题聚焦。

### 提交前必检项（Ship Checklist）

1. **全量门禁通过**（与 `.github/workflows/rust.yml` 一致）：
   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
   cargo test --workspace --all-features --locked
   cargo test -p rpi-agent --example agent --locked
   RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
   ```
2. **协议与文档同步**：涉及协议/接口改动时确认 OpenAPI 导出正常，且 `README.md` / `docs/` 已同步，无过期旧描述。
3. **敏感信息脱敏核查**：检查 `git status` 与 `git diff --cached`，确认不包含 `agent.local.json`、`rpi.json`、`.env*`、`.rpi/policy.local.toml`、`.rpi/sessions/` 或任何明文 API Key / Token / 私钥。
4. **交付说明**：向用户汇报改动摘要，并在有新用法或测试路径时附上可直接复制运行的本地命令。
