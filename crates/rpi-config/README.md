# rpi-config

`rpi` 全仓唯一的配置解析、宿主/项目双 Schema 隔离、`${ENV_VAR}` 展开、脱敏诊断与 `$RPI_HOME/workspaces.toml` 本机工作区状态存储组件。

其余所有引擎与控制面 crate（`rpi-policy`、`rpi-harness`、`rpi-server`）均不依赖 `toml`、不自动扫描配置文件，完全通过本 crate 的产物按需注入。

## 目录布局与核心类型

- **统一路径视图（`RpiHome` / `resolve_home_dir`）**：
  - 集中管理 `$RPI_HOME`（默认 `~/.rpi`）下的全部布局：`config.toml`（人写全局配置）、`workspaces.toml`（机写本机工作区状态）、`sessions/`（持久化日志）、`run/`（Daemon 瞬态 `rpi.sock` / `daemon.lock` / `daemon.pid` / `daemon.log`）、`AGENTS.md`、`skills/` 与 `desktop.json`。
  - 内置 `is_same_config_dir(cwd)` 防重入判断，消除 `cwd == $HOME` 时重复加载 `~/.rpi/config.toml` 的边界问题。
- **宿主级配置（`HostConfigFile` / `HostConfig`）**：
  - 启动 100% 与 `cwd` 无关：只加载 `$RPI_HOME/config.toml`（`UserGlobal`）并按需叠加 `-c/--config` 或 `$RPI_CONFIG`（`RuntimeCli` Overlay）。
  - 独占 `[providers]`、`[server]` 与完整 `[mcp_servers]` 启动命令；加载阶段保留 `${ENV_VAR}` 占位符不提前展开，支持零密钥离线 `rpi doctor`。
- **工作区级配置与唯一解析入口（`ProjectConfigFile` / `WorkspaceConfig` / `ResolvedWorkspaceConfig`）**：
  - `<cwd>/.rpi/config.toml`（可选、入 Git、受 Workspace Trust 门禁保护）在类型层即拒绝 `[server]`、`[providers]` 与 MCP 启动命令；仅允许 `permissions`、`sandbox`、`mcp_servers` 策略覆盖、`model`、`reasoning`、`[defaults]` 与 `[context]`，且全部在 `ServerCore` 按会话真实生效。
  - `[context]`（`ContextSectionConfig` → `ResolvedContextConfig`）统一承载缓存、两级工具输出上限、缓存感知 Prune 与锚定 Compact 阈值，并在加载期与四层合并后强制校验安全上下界（未信任仓库整份跳过 `.rpi/config.toml`）。
  - `WorkspaceConfig::resolve(cwd, trust, cli_policy)` 同时服务于 `ServerCore` 与 `rpi doctor`，彻底消除双轨加载与静默吞错。
- **本机工作区状态与零仓库污染（`WorkspaceStore` / `persist_rule_for_scope`）**：
  - `$RPI_HOME/workspaces.toml` 统一记录各工作区 Trust（支持父目录继承 + 子目录精确覆盖）与审批弹窗「Always Allow / Always Deny」落盘的 `WorkspaceLocal` 规则，**永不往用户 Git 仓库写入任何本地配置文件**。
  - 全部写盘走同目录临时文件 + `sync_all` + 原子替换；`expand_env_vars` 仅在装配真实凭证时延迟展开 `${ENV_VAR}`。
