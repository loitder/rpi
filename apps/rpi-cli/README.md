# rpi CLI

`rpi` 是统一命令行入口，提供控制面服务（`rpi serve` / `rpi serve openapi`）与本地持久化 Coding Session 前端（print / REPL / NDJSON / Ratatui 全屏 TUI）。

## 常用入口

```sh
# 1. 启动 HTTP REST + SSE 服务 / 导出 OpenAPI 3.1
rpi serve                                                 # 默认 127.0.0.1:4096
rpi serve --listen unix:///tmp/rpi.sock                   # 本机 Unix Socket (0600)
rpi serve --listen 0.0.0.0:4096 --token "$RPI_SERVER_TOKEN" --allowed-roots "$(pwd)"
rpi serve openapi --out openapi.json                      # 离线导出 OpenAPI 3.1

# 2. 本地交互与批处理
rpi --tui                                                 # 全屏 TUI
rpi --tui --reasoning medium --max-steps 16               # 开启思考块与步数上限
rpi                                                       # 交互式 REPL
rpi --resume ses_...                                      # 恢复已有 Schema v3 会话
rpi --approval auto-approve -p '检查项目并修复测试失败'     # 单次任务
rpi --json -p '检查项目'                                   # NDJSON ServerEvent 流
```

## 配置文件

默认读取 `<cwd>/agent.local.json`（显式 `--config FILE` 相对当前启动目录）：

```json
{
  "api": "openai-chat",
  "base_url": "http://localhost:8000/v1",
  "model": "my-model",
  "api_key": null,
  "max_tokens": 4096,
  "reasoning": "medium",
  "max_steps": 32,
  "model_retries": 0,
  "builtin_tools": ["read", "edit", "write", "bash"]
}
```

- `api` 支持 `openai-chat` 与 `anthropic-messages`；设置 `reasoning` 或 `reasoning_capable: true` 时自动启用模型思考能力。
- 可选字段：`permissions`、`context_budget`、`auto_compact`、`skill_directories`、`template_directories`、`mcp_servers`。
- `rpi serve` 额外支持多模型配置文件（含 `models` 数组、`default_model`、`allowed_roots`、`allowed_origins`、`token`、`idle_unload_seconds`、`allow_auto_approve`），详见 [serve.rs](src/serve.rs)。
- 会话日志默认保存在 `<cwd>/.rpi/sessions/<SessionId>.jsonl`（仅读写 Schema v3），可通过 `--session-dir DIR` 指定目录。

## 关键参数

- **通用运行**：`--cwd`、`--config`、`--session-dir`、`--resume <ses_*>`、`--model`、`--base-url`、`--api`、`--max-tokens`、`--reasoning low|medium|high`、`--max-steps N`（默认 32）、`--model-retries N`（默认 0）、`--bash-timeout N`（默认 120s）、`--tools read,edit,write,bash,grep,find,ls`（`--tools ''` 禁用全部内置工具）、`--approval ask|never|auto-approve`、`-v/--verbose`（stderr 输出思考块、工具进度与单步用量）。
- **`rpi serve` 专属**：`--listen <host:port|unix:///path>`、`--token`（回退 `RPI_SERVER_TOKEN`）、`--allowed-roots`、`--allowed-origins`、`--idle-unload-seconds`、`--allow-auto-approve`。
- **退出码**：完成 `0`，配置/执行失败 `1`，参数无效 `2`，取消 `130`。

## Slash 命令（REPL / TUI 共用）

| 命令 | 行为 |
| --- | --- |
| 普通文本 | 空闲时启动新 Run；运行中作为 `steer` 注入 |
| `/follow-up TEXT` | 运行中排队后续输入 |
| `/cancel` | 请求协作取消并等待工具收尾 |
| `/status` | 显示当前权威 `Session` 快照与累计用量 |
| `/tree` | 显示对话树节点、父节点与当前游标 |
| `/checkout ITEM_ID \| root` | 空闲时原地切换分支游标（兼容别名 `/branch`），不回滚文件修改 |
| `/compact ITEM_ID SUMMARY` | 空闲时提交摘要并保留指定节点及之后的完整历史 |
| `/approvals` | 查看待决工具审批单 |
| `/approve ID DECISION [REASON]` | 应答审批：`allow-once`(`once`) / `allow-session`(`session`) / `deny` / `cancel-run`(`cancel`) |
| `/skills`、`/skill NAME [ARGS]` | 浏览或激活技能（TUI 打开可搜索面板，单行 `/skill ` 支持前缀补全） |
| `/templates`、`/template NAME [ARGS]` | 列出或展开 `.rpi/prompts/*.md` 模板 |
| `/new`、`/resume SESSION_ID` | 新建或切换会话（原会话在后台继续运行） |
| `/help`、`/exit`（别名 `/quit`） | 查看帮助 / 协作收尾全部会话后退出 |

## TUI 快捷键与审批

`--tui` 基于 Ratatui + Crossterm + ratatui-textarea，支持 Markdown 实时渲染、思考块与单步用量展示、可折叠工具块卡片、多会话切换与底部交互审批卡片（异常或退出时自动恢复终端模式）：

| 快捷键 | 行为 |
| --- | --- |
| `Enter` / `Alt+Enter` | 发送输入（运行中为 steering）/ 插入换行 |
| `Tab` / `Ctrl+N` | 切换已打开会话 / 新建会话 |
| `↑` / `↓`、`Ctrl+U` / `Ctrl+R` | 输入历史 / 撤销与重做 |
| `PgUp` / `PgDn` / 鼠标滚轮 | 滚动对话记录（回到底部恢复自动跟随） |
| `F6` / 点击工具标题 | 进入工具块浏览或展开/收起工具详情 |
| `Ctrl+O` | 切换详细 transcript / 查看审批原始详情 |
| `Ctrl+C` / `Ctrl+D` | 运行中取消并等待收尾；空闲时退出 |

print、`--json` 与管道输入不建立审批通道，待审调用按 fail-closed 拒绝。策略规则与审批契约见 [工具权限与审批设计](../../docs/tool-approval-design.md)，HTTP/SSE 接口规范见 [rpi-server 设计与 API 规范](../../docs/rpi-server-design.md)。
