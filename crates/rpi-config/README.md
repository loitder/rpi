# rpi-config

`rpi` 全仓唯一的配置解析、分层合并、`${ENV_VAR}` 展开、脱敏诊断、规则持久化与 Workspace Trust 存储组件。

其余所有引擎与控制面 crate（`rpi-policy`、`rpi-harness`、`rpi-server`）均不依赖 `toml`、不自动扫描配置文件，完全通过本 crate 的产物按需注入。

## 职责与核心类型

- **路径与分层发现（`ConfigPaths` / `resolve_rpi_home` / `resolve_home_dir`）**：
  - 统一发现 `$RPI_HOME/config.toml`（默认 `~/.rpi/config.toml`）、`-c`/`--config` / `$RPI_CONFIG`、`<cwd>/.rpi/config.toml`、`<cwd>/.rpi/config.local.toml`、`$RPI_HOME/trusted-workspaces.toml`、默认会话目录 `$RPI_HOME/sessions`（支持 `[server].session_dir` 覆盖与 `~/` 展开），以及全局 `AGENTS.md` / Skills 路径。
- **唯一严格 Schema 与合并（`ConfigFile` / `LoadedConfig`）**：
  - 全字段 `snake_case` + `deny_unknown_fields`（`version = 1`）；未信任工作区整份跳过 `.rpi/config.toml`；项目级配置禁止 `[server]`。
  - 加载阶段保留 `${ENV_VAR}` 占位符不展开，支持零密钥离线 `rpi doctor`（`RedactedConfigView`）。
- **运行时工作区配置上下文（`WorkspaceConfig`）**：
  - 注入到 `rpi-server::ServerConfig` 后，按 `(cwd, trust)` 复用 Host 层策略动态编译 `PolicySnapshot`、汇总未信任仓库摘要、更新 `WorkspaceTrustStore` 并原子写回 `[[permissions.rules]]`。
- **延迟密钥展开与原子持久化**：
  - `expand_env_vars` 仅在装配真实凭证时展开 `${ENV_VAR}`。
  - `persist_rule` / `persist_rule_for_scope` 原地增量更新 TOML 表的 `permissions.rules`（保留其他全部段落，同 ID 覆盖去重，临时文件 `sync_all` + 原子替换）。
