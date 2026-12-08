# rpi CLI

`rpi` 提供持久化的本地 coding session。省略 `-p` 进入 REPL；`-p` 执行一次任务并打印最终回答。

```sh
cargo run -p rpi-cli -- --cwd ./demo
cargo run -p rpi-cli -- --cwd ./demo --tui
cargo run -p rpi-cli -- --cwd ./demo -p '检查项目并修复测试失败'
cargo run -p rpi-cli -- --cwd ./demo --json -p '检查项目'
cargo run -p rpi-cli -- --cwd ./demo --resume SESSION_ID
cargo install --path apps/rpi-cli --locked
```

默认读取 `<cwd>/agent.local.json`：

```json
{
  "api": "openai-chat",
  "base_url": "http://localhost:8000/v1",
  "model": "my-model",
  "api_key": null,
  "max_tokens": 4096
}
```

也支持 `anthropic-messages`。`--config FILE` 指定配置文件，显式路径相对启动 CLI 的目录；省略 `--config` 时相对 `--cwd` 查找。`--model / --base-url / --api / --max-tokens` 覆盖对应配置，不打印凭证。省略 `max_tokens` 时默认 4096。

会话日志默认保存在 `<cwd>/.rpi/sessions/<SessionId>.jsonl`。`--session-dir DIR` 可指定目录；显式目录相对启动 CLI 的目录。`--resume SESSION_ID` 打开已有会话，不存在时返回错误。REPL 启动时在 stderr 显示会话 ID；JSON 模式通过 `session` 和 `accepted` 记录提供 ID。print 模式同样持久化，但默认 stdout 仍只有最终回答。

REPL 命令：

| 命令 | 行为 |
| --- | --- |
| 普通文本 | 空闲时启动新任务；运行中作为 steering 输入 |
| `/follow-up TEXT` | 运行中排队后续输入 |
| `/cancel` | 请求取消并等待工具收尾 |
| `/status` | 当前会话快照 |
| `/tree` | 显示条目 ID、父条目和当前游标 |
| `/branch ENTRY_ID` | 将继续位置移到指定安全条目，下一次任务创建分支 |
| `/branch root` | 从空历史继续 |
| `/compact ENTRY_ID SUMMARY` | 提交已完成摘要，并保留该条目及之后的完整活动历史 |
| `/skills`、`/skill NAME [ARGS]` | 列出技能；按需加载指令并作为任务输入，运行中作为 steering |
| `/templates`、`/template NAME [ARGS]` | 列出和展开 Markdown 提示词模板 |
| `/new` | 创建并切换到新的会话 |
| `/resume SESSION_ID` | 切换到已有会话 |
| `/help` | 命令说明 |
| `/exit` | 取消并收尾全部会话后退出 |

`/branch /compact` 在当前会话空闲时执行。`/new /resume` 可在运行中切换，原任务由 Runtime 在后台继续；切换回来后从快照恢复状态，退出 CLI 时收尾全部会话。分支改变模型上下文，不回滚工具已经造成的文件修改。压缩保留原始日志；`SUMMARY` 是调用者提供的完整摘要，保留边界须满足工具调用与结果配对要求。输入结束时，REPL 等待当前任务结算后退出；可用 `printf '检查项目\n' | rpi --cwd ./demo` 执行管道输入。终端交互时实时显示模型文本和工具状态；print 与管道输入只打印最终回答。

`--tui` 提供全屏 Unix 终端界面，包含会话侧栏、状态、已提交历史、临时流式输出和输入栏，支持同一组 slash 命令。Tab 切换已打开会话，Ctrl+N 创建会话，↑/↓ 选择输入历史，←/→、Home/End 和 Backspace/Delete 编辑输入，PageUp/PageDown 滚动对话。Ctrl+C 在运行中取消、空闲时退出，空输入 Ctrl+D 退出。界面退出和错误返回都会恢复原终端模式并离开 alternate screen。`--tui` 需要 stdin/stdout 都连接终端，不能与 `--json` 或 `--print` 组合。

技能发现覆盖 cwd 的祖先目录下 `.agents/skills/*/SKILL.md`、`.rpi/skills/*/SKILL.md`；模板来自 `.rpi/prompts/*.md`。最近目录覆盖同名资源。模板内 `{{arguments}}` 替换为命令参数，没有占位符时追加参数。配置还可增加 `skill_directories`、`template_directories` 数组，路径相对 cwd。`context_budget` 是可选的模型请求上下文字节上限；超出时明确失败，可通过 `/compact` 缩减活动上下文。配置 `auto_compact: true` 和 `context_budget` 可启用自动模型摘要；失败或取消的摘要不提交。`model_retries` 或 `--model-retries N` 配置暂态模型错误的有限重试（默认 0），重试不会重新执行已启动的工具。REPL/TUI 会明确清理或标记失败的临时模型草稿。

配置中的 `mcp_servers` 可启动 stdio MCP 工具服务：

```json
{
  "mcp_servers": [
    {
      "name": "project",
      "command": "my-mcp-server",
      "args": ["--stdio"],
      "cwd": ".",
      "env": {},
      "timeout_seconds": 30
    }
  ]
}
```

将这些可选字段合并进现有模型配置。服务工具名以 `<name>_` 为前缀，注册为 harness 扩展，仍经过相同的持久化执行屏障。MCP 服务在会话运行期间存活，CLI 退出时停止并等待进程退出。

`--json` 将 stdout 切换为 NDJSON，每行都是一个完整 JSON 对象。输入仍为普通文本或 REPL 命令。记录 `type` 包括 `session`、`accepted`、`event`、`result`、`snapshot`、`tree`、`error`；`result` 含最终 RunResult 和快照。`event` 内有独立 `event_seq` 与可靠日志位置 `record_seq`；流式 text/progress 是临时展示。观察者落后会收到 `lagged`，可用 `/status` 获取权威快照。`result` 为可靠结论，展示事件允许丢失。

`--max-requests N` 设置每任务模型请求上限（默认 32）；`--bash-timeout N` 设置每条 shell 命令的秒数上限（默认 120）。`-v / --verbose` 将工具进度与结果输出到 stderr；默认 stdout 只输出最终回答。Ctrl+C 在运行中请求协作取消并等待工具收尾；REPL 空闲时 Ctrl+C 退出。

退出码：完成 `0`，配置/执行失败 `1`，参数无效 `2`，print 任务取消或 REPL 空闲时 Ctrl+C 为 `130`。REPL 中任务失败后可继续输入；REPL 正常 `/exit` 或 EOF 为 `0`。工具错误交回模型处理，单个测试失败不直接决定任务结论。工具可访问 cwd 外的路径，详见 [Harness 工具与取消契约](../../crates/rpi-harness/README.md)。
