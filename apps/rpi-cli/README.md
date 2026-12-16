# rpi CLI

`rpi` 是基于统一控制面（`rpi-client` + `rpi-protocol`）的极简命令行前端与服务入口，支持 **本地 Embedded（零端口单进程）**、**常驻控制面（`rpi serve`）** 与 **瘦客户端挂载（`rpi attach` / `--server`）** 三种正交部署形态。

## 五大正交命令入口

```sh
# 1. 默认全屏交互 TUI（未指定 --server 时自动启动本地嵌入式 ServerHost）
rpi                                                       # 新建会话并进入 TUI
rpi -c                                                    # 续接当前目录最近会话
rpi -r ses_... -m claude-sonnet --reasoning medium        # 恢复指定会话并覆盖模型/思考等级
rpi --server http://127.0.0.1:4096                        # 以远程客户端模式进入 TUI

# 2. 无头单次执行（CI / 脚本 / 管道；默认 permissions.mode = "never"，fail-closed）
rpi run '总结当前仓库结构'
git diff | rpi run '审查这次变更'                         # 从 stdin 读取上下文或传 `-`
rpi run --json '运行测试并汇报'                           # 每行输出原生 rpi_protocol::ServerEvent
rpi run --approval auto-approve -v '检查并修复单测'       # -v 在 stderr 输出思考、工具与步用量

# 3. 快捷以 TUI 挂载到已有 rpi-server（支持 http:// / https:// / unix://）
rpi attach http://127.0.0.1:4096
rpi attach unix:///tmp/rpi.sock -r ses_...

# 4. 启动统一控制面服务（HTTP REST + SSE + OpenAPI 3.1）与离线导出规范
rpi serve                                                 # 默认 127.0.0.1:4096
rpi serve --listen unix:///tmp/rpi.sock                   # 本机 Unix Socket（自动 0600 权限）
rpi serve --listen 0.0.0.0:4096 --token "$RPI_SERVER_TOKEN" --allowed-roots "$(pwd)"
rpi serve openapi --out openapi.json                      # 离线导出 OpenAPI 3.1 JSON

# 5. 会话控制面管理（本地嵌入式或 --server 远程通用）
rpi session ls [--all] [--json]                           # 列出会话（默认排除已归档）
rpi session show <SESSION_ID> [--json]                    # 查看会话权威快照
rpi session fork <SESSION_ID> [--from ITEM_ID] [--title TEXT] [--json]
rpi session close <SESSION_ID> [--force] [--json]         # 关闭并卸载活跃会话
```

## 统一配置文件（`rpi.json`）

所有本地与服务端模式共用唯一 `camelCase` Schema，按以下优先级自动发现：

1. `--config <FILE>`
2. 环境变量 `RPI_CONFIG`
3. 项目级 `<cwd>/rpi.json`
4. 用户全局级 `$XDG_CONFIG_HOME/rpi/config.json`（未设置时回退 `$HOME/.config/rpi/config.json`）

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
    "modelRetries": 0,
    "bashTimeoutSeconds": 120,
    "builtinTools": ["read", "edit", "write", "bash", "grep", "find", "ls"],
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

- `models[].apiKey` 与 `server.token` 支持 `${ENV_VAR}` 占位符展开（未设置或为空时启动阶段报错），并在日志与接口中严格脱敏。
- 会话日志默认保存在 `<cwd>/.rpi/sessions/<SessionId>.jsonl`（仅读写 Schema v3），可通过 `--session-dir <DIR>` 指定。

## 参数组、环境变量与退出码

| 参数组 | 适用入口 | 参数清单 |
| --- | --- | --- |
| **连接与本地宿主** | `rpi`、`run`、`session` | `--server <URL>`（`RPI_SERVER`）、`--token <TOKEN>`（`RPI_SERVER_TOKEN`）、`-C, --cwd <DIR>`、`--config <FILE>`（`RPI_CONFIG`，仅本地）、`--session-dir <DIR>`（仅本地） |
| **会话选择与覆盖** | `rpi`、`run`、`attach` | `-r, --resume <SESSION_ID>`、`-c, --continue`（续接当前目录最近会话，与 `-r` 互斥）、`-m, --model <MODEL_ID>`、`--reasoning <low\|medium\|high>`、`--max-steps <N>`、`--approval <ask\|never\|auto-approve>` |
| **无头执行** | `run` | `[PROMPT]`（省略且 stdin 非 TTY 或传 `-` 时从 stdin 读取）、`--json`（每行输出原生 `ServerEvent`）、`-v, --verbose`（stderr 输出思考/工具/步用量） |
| **服务端启动** | `serve` | `--listen <HOST:PORT\|unix:///PATH>`、`--config <FILE>`、`-C, --cwd <DIR>`、`--session-dir <DIR>`、`--token <TOKEN>`、`--allowed-roots <DIR,...>`、`--allowed-origins <ORIGIN,...>`、`--idle-unload-seconds <N>`、`--allow-auto-approve` |

- **环境变量**：`RPI_CONFIG`、`RPI_SERVER`、`RPI_SERVER_TOKEN`。
- **退出码**：`0` 正常完成，`1` 配置/运行/服务端错误，`2` 参数错误，`130` 用户取消（Ctrl+C / SIGINT）。
- **审批默认行为**：TUI（`rpi` / `rpi attach`）未传 `--approval` 时遵循配置/服务端默认（通常 `ask`）；无头 `rpi run` 未传 `--approval` 时强制传入 `permissions.mode = "never"`（fail-closed）。本地工具以宿主权限运行，`cwd` 不构成 OS 沙箱。

## TUI Slash 命令

| 分类 | Slash 命令 | 行为（对应控制面操作） |
| --- | --- | --- |
| **对话与执行** | 普通文本 | 空闲时启动新 Run；运行中作为 `steer` 注入 |
| | `/follow-up <TEXT>` | 运行中排队后续输入（`enqueue_input`） |
| | `/cancel` | 请求协作取消当前活跃 Run（`cancel_run`） |
| **会话管理** | `/new` | 新建并切换会话（`create_session`） |
| | `/sessions` | 列出可用会话（`list_sessions`） |
| | `/resume <SESSION_ID>` | 打开并切换到指定会话（`open_session`） |
| | `/fork [ITEM_ID]` | 从当前头或指定节点分叉新会话并切换（`fork_session`） |
| **模型与状态** | `/models` | 列出服务端已配置的模型 Profile（`list_models`） |
| | `/model <MODEL_ID>` | 空闲时原子切换当前会话模型（`update_session({ modelId })`） |
| | `/status` | 显示当前权威 `Session` 快照与累计用量（`get_session`） |
| **对话树与压缩** | `/tree` | 查看不可变对话树与当前分支指针（`session_tree`） |
| | `/checkout <ITEM_ID \| root>` | 空闲时原地切换分支游标，不回滚文件修改（`checkout_session`） |
| | `/compact <ITEM_ID> <SUMMARY>` | 空闲时提交摘要并保留指定节点及之后历史（`compact_session`） |
| **技能扩展** | `/skills` | 打开可搜索的工作区 Skills 面板（`session_resources`） |
| | `/skill <NAME> [ARGS]` | 调用服务端展开 Skill 并提交为 Run / `steer`（`expand_skill`） |
| **通用** | `/help`、`/exit`（别名 `/quit`） | 查看帮助 / 退出 TUI |

## TUI 快捷键与交互审批

TUI 完全由控制面 `ServerEvent` 驱动（支持 `stream.resync_required` 自动快照重建），基于 Ratatui + Crossterm + ratatui-textarea，支持 Markdown 实时渲染、思考块、单步用量、可折叠工具块卡片与底部交互审批卡片：

| 快捷键 | 行为 |
| --- | --- |
| `Enter` / `Alt+Enter` | 发送输入（运行中为 `steer`）/ 插入换行 |
| `Tab` / `Ctrl+N` | 切换已打开会话 / 新建会话 |
| `↑` / `↓`、`Ctrl+U` / `Ctrl+R` | 输入历史 / 撤销与重做 |
| `PgUp` / `PgDn` / 鼠标滚轮 | 滚动对话记录（回到底部恢复自动跟随） |
| `F6` / 点击工具标题 | 进入工具块浏览模式（`↑`/`↓` 选择，`Enter` 展开/收起，`Esc` 退出） |
| `Ctrl+O` | 切换详细 transcript / 查看审批原始详情 |
| `Ctrl+C` / `Ctrl+D` | 运行中取消并等待收尾；空闲时退出 |
| **审批卡片中**：`↑`/`↓` + `Enter` 或 `1`/`2`/`3`、`e`、`Esc` | 选择 `allow_once` / `allow_session` / `deny`、`e` 填写拒绝理由、`Esc` 取消当前 Run |

- **退出语义**：本地 Embedded 模式退出时调用 `ServerHost::shutdown()` 优雅收尾本进程全部会话与 MCP 连接；远程 / `rpi attach` 模式退出时仅断开客户端事件流，**不中断服务端上正在运行的 Run**（如需中止请先 `/cancel`）。

权限策略与审批契约见 [工具权限与审批设计](../../docs/tool-approval-design.md)，完整 HTTP/SSE 规范见 [rpi-server 设计与 API 规范](../../docs/rpi-server-design.md)。
