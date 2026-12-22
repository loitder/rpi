# rpi CLI

`rpi` 是基于统一控制面（`rpi-client` + `rpi-protocol`）的极简命令行前端与服务入口，默认采用 **Daemon-First**（自动复用或拉起本机 `unix://$RPI_HOME/run/rpi.sock`），并正交支持 **单进程嵌入式（`--embedded`）**、**常驻控制面（`rpi serve`）** 与 **瘦客户端挂载（`rpi attach`）**。

## 正交命令入口

```sh
# 1. 交互全屏 TUI（默认 Daemon-First；传 `--embedded` 切入单进程零端口嵌入式）
rpi                                                               # 新建会话进入 TUI
rpi --embedded -c ./dev.toml -m anthropic/claude-sonnet-4-5       # 显式嵌入式 + 指定配置覆盖
rpi resume                                                        # 续接当前目录最近会话
rpi resume ses_... -m anthropic/claude-sonnet-4-5 --reasoning medium

# 2. 挂载本机 Daemon 或远程常驻服务进入全屏 TUI（支持 http:// / https:// / unix://）
rpi attach                                                        # 省略 URL 默认附着 unix://$RPI_HOME/run/rpi.sock
rpi attach http://127.0.0.1:4096                                  # 默认续接最近会话（无则新建）
rpi attach unix:///tmp/rpi.sock ses_...                           # 直接挂载远程指定会话
rpi attach http://127.0.0.1:4096 --new                            # 在远端强制新建会话

# 3. 本机共享 Daemon 生命周期管理
rpi daemon status [--json]                                        # 查看状态、PID、协议版本、已加载会话与活跃 Run
rpi daemon start [--json]                                         # 幂等预热本机 Daemon
rpi daemon stop [--force] [--json]                                # 停止本机 Daemon（有活跃 Run 时需 --force）
rpi daemon restart [--force] [--json]                             # 重启本机 Daemon
rpi daemon logs [-n 50]                                           # 查看 $RPI_HOME/run/daemon.log 尾部日志

# 4. 无头单次执行（CI / 脚本 / 管道；默认 --mode read-only，fail-closed）
rpi run '总结当前仓库结构'
git diff | rpi run '审查这次变更'                                  # 从 stdin 读取上下文或传 `-`
rpi run --json '运行测试并汇报'                                    # 每行输出原生 rpi_protocol::ServerEvent
rpi run --embedded -c ./ci.toml '隔离配置运行'
rpi run --mode full-access -v '检查并修复单测'                      # -v 在 stderr 输出思考、工具与步用量
rpi run --attach http://127.0.0.1:4096 --resume ses_... '继续排查'

# 5. 启动统一控制面服务（HTTP REST + SSE + OpenAPI 3.1）与离线导出规范
rpi serve                                                         # 默认 127.0.0.1:4096
rpi serve --listen unix:///tmp/rpi.sock --pid-file /tmp/rpi.pid   # 本机 Unix Socket（0600）+ PID 元数据文件
rpi serve --listen 0.0.0.0:4096 --token "$RPI_SERVER_TOKEN" --allowed-roots "$(pwd)"
rpi serve openapi --out openapi.json                              # 离线导出 OpenAPI 3.1 JSON

# 6. 会话控制面管理（默认本机 Daemon，传 --embedded 单进程或 --attach <URL> 连远端）
rpi session ls [-g|--global] [--all] [--json]                     # 列出当前工作区会话（-g 跨项目，--all 含归档）
rpi session show <SESSION_ID> [--json]                            # 查看会话权威快照
rpi session rename <SESSION_ID> <TITLE> [--json]                  # 重命名会话（支持未加载离线修改）
rpi session archive <SESSION_ID> [--json]                         # 归档会话
rpi session unarchive <SESSION_ID> [--json]                       # 取消归档
rpi session fork <SESSION_ID> [--from ITEM_ID] [--title TEXT] [--json]
rpi session close <SESSION_ID> [--force] [--json]                 # 关闭并卸载活跃会话
rpi session rm <SESSION_ID> [--force] [--json]                    # 永久删除会话与磁盘日志

# 6. 离线配置、沙箱与策略诊断
rpi doctor [--trust|--untrusted] [--json]                         # 统一查看配置层级、Trust、沙箱与遮蔽冲突
rpi doctor check --cmd "git status && rm -rf /" [--json]          # 模拟单次工具/Shell 权限求值与 DecisionTrace
```

## 统一配置与本机工作区状态（`config.toml` + `workspaces.toml`）

所有本地、服务端与离线诊断共用唯一 TOML（`snake_case`、`deny_unknown_fields`）分层体系，**零仓库污染**（`rpi` 永不往 Git 仓库自动写文件），按优先级从低到高合并：

1. 用户全局（`UserGlobal`）：`$RPI_HOME/config.toml`（默认 `~/.rpi/config.toml`；宿主唯一配置，含 `[providers]`、`[server]` 与完整 MCP 启动命令）
2. 项目共享（`ProjectShared`）：`<cwd>/.rpi/config.toml`（可选、入 Git；仅安全策略与会话级偏好，**未信任仓库整份跳过**）
3. 本机工作区状态（`WorkspaceLocal`）：`$RPI_HOME/workspaces.toml`（自动维护各目录 Trust 与审批弹窗「Always Allow / Deny」持久化规则）
4. 显式覆盖（`RuntimeCli`）：`-c, --config <FILE>` 或环境变量 `RPI_CONFIG`（Overlay 叠加）及 CLI 参数

```toml
model = "anthropic/claude-sonnet-4-5"
reasoning = "medium"

[providers.anthropic]
api = "anthropic-messages"
base_url = "https://api.anthropic.com"
api_key = "${ANTHROPIC_API_KEY}"
models = ["claude-sonnet-4-5", "claude-opus-4-1"]

[permissions]
mode = "auto"

[defaults]
max_steps = 32
```

- `providers.*.api_key`、`providers.*.headers.*`、`mcp_servers.*.env.*` 与 `server.token` 支持 `${ENV_VAR}` 占位符展开（未设置或为空时启动阶段报错），并在日志与接口中严格脱敏。
- 会话默认全局保存在目录型存储 `$RPI_HOME/sessions/<SessionId>/`（默认 `~/.rpi/sessions/`，Schema v4，包含 `events.jsonl`、`meta.json`、`artifacts/` 与 `backups/`），可通过 `--session-dir <DIR>` 或全局 `[server].session_dir` 覆盖。

## 参数组、短参数与退出码

全 CLI 仅保留 4 个无歧义短参数：`-c`（`--config`）、`-C`（`--cwd`）、`-m`（`--model`）、`-v`（`--verbose`）。

| 参数组 | 适用入口 | 参数清单 |
| --- | --- | --- |
| **本地宿主** | `rpi`、`resume`、`run`、`session` | `--embedded`（切换单进程嵌入式）、`-C, --cwd <DIR>`；`-c, --config <FILE>`（`RPI_CONFIG`）与 `--session-dir <DIR>` 仅允许与 `--embedded` 配合使用（未传 `--embedded` 时 Fail-Closed 报错） |
| **远程连接** | `attach`、`run`、`session` | `attach [URL] [SESSION_ID] [--new]`（省略 `URL` 默认连本机 Daemon Socket）；`run`/`session` 使用 `--attach <URL>`（`RPI_SERVER`，与 `--embedded` 互斥）；均支持 `--token <TOKEN>`（`RPI_SERVER_TOKEN`） |
| **运行覆盖** | `rpi`、`resume`、`attach`、`run` | `-m, --model <PROVIDER/MODEL>`、`--mode <read-only\|auto\|full-access>`、`--reasoning <low\|medium\|high>`、`--max-steps <N>` |
| **无头执行** | `run` | `[PROMPT]`（省略且 stdin 非 TTY 或传 `-` 时从 stdin 读取）、`--resume <SESSION_ID>`、`--json`（原生 `ServerEvent`）、`-v, --verbose` |
| **服务端启动** | `serve` | `--listen <HOST:PORT\|unix:///PATH>`、`-c, --config <FILE>`、`-C, --cwd <DIR>`、`--session-dir <DIR>`、`--token <TOKEN>`、`--allowed-roots <DIR,...>`、`--allowed-origins <ORIGIN,...>`、`--idle-unload-seconds <N>`、`--allow-full-access`、`--pid-file <PATH>` |
| **Daemon 管理** | `daemon` | `status [--json]`、`start [--json]`、`stop [--force] [--json]`、`restart [--force] [--json]`、`logs [-n 50]` |
| **离线诊断** | `doctor`、`doctor check` | `-c, --config`、`-C, --cwd`、`--mode`、`--sandbox`、`--trust` / `--untrusted`、`--json`；`check` 额外支持 `--cmd`、`--tool`、`--path`、`--args`、`--sandbox-active` |

- **环境变量**：`RPI_HOME`（默认 `~/.rpi`）、`RPI_CONFIG`、`RPI_SERVER`、`RPI_SERVER_TOKEN`。
- **退出码**：`0` 正常完成，`1` 配置/运行/服务端错误，`2` 参数错误，`130` 用户取消（Ctrl+C / SIGINT）。
- **权限默认行为**：TUI（`rpi` / `rpi resume` / `rpi attach`）未传 `--mode` 时遵循配置/服务端默认（通常 `auto`）；无头 `rpi run` 未传 `--mode` 时默认传入 `permissions.mode = "read_only"`（fail-closed）。

## TUI Slash 命令

| 分类 | Slash 命令 | 行为（对应控制面操作） |
| --- | --- | --- |
| **对话与执行** | 普通文本 | 空闲时启动新 Run；运行中作为 `steer` 注入 |
| | `/follow-up <TEXT>` | 运行中排队后续输入（`enqueue_input`） |
| | `/cancel` | 请求协作取消当前活跃 Run（`cancel_run`） |
| **会话管理** | `/new` | 新建并切换会话（`create_session`） |
| | `/sessions [-g] [--all]` | 打开交互式会话选择器（切换 / 新建 / 重命名 / 归档 / 删除 / 跨工作区筛选） |
| | `/resume <SESSION_ID>` | 打开并切换到指定会话（`open_session`） |
| | `/fork [ITEM_ID]` | 从当前头或指定节点分叉新会话并切换（`fork_session`） |
| **模型与状态** | `/models` | 列出服务端已配置的模型 Profile（`list_models`） |
| | `/model <MODEL_ID>` | 空闲时原子切换当前会话模型（`update_session({ modelId })`） |
| | `/status` | 显示当前权威 `Session` 快照与累计用量（`get_session`） |
| **权限与审批** | `/permissions` | 查看实时权限模式、沙箱状态、规则与临时授权 |
| | `/permissions mode <mode>` | 热切换当前会话权限模式 |
| | `/permissions revoke <id>` / `clear` | 撤销单条或清空全部会话临时授权 |
| **对话树与上下文** | `/tree` | 查看不可变对话树与当前分支指针（`session_tree`） |
| | `/checkout <ITEM_ID \| root>` | 空闲时原地切换分支游标，不回滚文件修改（`checkout_session`） |
| | `/context` | 查看同源上下文窗口预算、缓存命中率、12 项分类拆解与节点状态（`get_session_context`） |
| | `/prune [PROTECT_RECENT_TOKENS]` | 空闲时批量裁剪保护窗口外的历史工具输出（`prune_session`） |
| | `/compact [--keep <ITEM_ID>] [INSTRUCTIONS]` | 空闲时生成 5 节锚定摘要压缩旧历史（可选保留指定节点起原文与自定义摘要指令，`compact_session`） |
| **技能扩展** | `/skills` | 打开可搜索的工作区 Skills 面板（`session_resources`） |
| | `/skill <NAME> [ARGS]` | 调用服务端展开 Skill 并提交为 Run / `steer`（`expand_skill`） |
| **通用** | `/help`、`/exit`（别名 `/quit`） | 查看帮助 / 退出 TUI |

## TUI 快捷键与交互审批

TUI 完全由控制面 `ServerEvent` 驱动（支持 `stream.resync_required` 自动快照重建），基于 Ratatui + Crossterm + ratatui-textarea，支持 Markdown 实时渲染、思考块、单步用量、可折叠工具块卡片与底部交互审批卡片：

| 快捷键 | 行为 |
| --- | --- |
| `Enter` / `Alt+Enter` | 发送输入（运行中为 `steer`）/ 插入换行 |
| `Shift+Tab` | 在安全权限档位间切换（`Auto ↔ Read-only`，不误触 `Full Access`） |
| `Tab` / `Ctrl+N` | 切换已打开会话 / 新建会话 |
| `↑` / `↓`、`Ctrl+U` / `Ctrl+R` | 输入历史 / 撤销与重做 |
| `PgUp` / `PgDn` / 鼠标滚轮 | 滚动对话记录（回到底部恢复自动跟随） |
| `F6` / 点击工具标题 | 进入工具块浏览模式（`↑`/`↓` 选择，`Enter` 展开/收起，`Esc` 退出） |
| `Ctrl+O` | 切换详细 transcript / 查看审批原始详情 |
| `Ctrl+C` / `Ctrl+D` | 运行中取消并等待收尾；空闲时退出 |
| **审批卡片中**：`↑`/`↓` + `Enter` 或 `1`/`2`/`3`、`e`、`Esc` | 选择 `allow_once` / `allow_session` / `deny`、`e` 填写拒绝理由、`Esc` 取消当前 Run |

- **退出语义**：显式 `--embedded` 模式退出时调用 `ServerHost::shutdown()` 优雅收尾本进程全部会话与 MCP 连接；默认本机 Daemon 与远程 `rpi attach` 模式退出时仅断开客户端事件流，**不中断后台正在运行的 Run**（如需中止请先 `/cancel`，如需停服执行 `rpi daemon stop`）。

整体架构与权限审批契约见 [整体架构](../../docs/architecture.md)，完整 HTTP / SSE 与 `config.toml` 规范见 [控制面 API 与线协议规范](../../docs/api.md)。
