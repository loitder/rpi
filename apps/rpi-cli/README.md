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
| `/skills`、`/skill NAME [ARGS]` | 浏览技能；TUI 打开搜索面板，选中后回填调用命令；发送时按需加载指令，运行中作为 steering |
| `/templates`、`/template NAME [ARGS]` | 列出和展开 Markdown 提示词模板 |
| `/new` | 创建并切换到新的会话 |
| `/resume SESSION_ID` | 切换到已有会话 |
| `/help` | 命令说明 |
| `/exit` | 取消并收尾全部会话后退出 |

`/branch /compact` 在当前会话空闲时执行。`/new /resume` 可在运行中切换，原任务由 Runtime 在后台继续；切换回来后从快照恢复状态，退出 CLI 时收尾全部会话。分支改变模型上下文，不回滚工具已经造成的文件修改。压缩保留原始日志；`SUMMARY` 是调用者提供的完整摘要，保留边界须满足工具调用与结果配对要求。输入结束时，REPL 等待当前任务结算后退出；可用 `printf '检查项目\n' | rpi --cwd ./demo` 执行管道输入。终端交互时实时显示模型文本和工具状态；print 与管道输入只打印最终回答。

`--tui` 使用 Ratatui / Crossterm / ratatui-textarea 提供全屏终端界面，采用 Claude Code 风格的单列布局：顶部显示模型和工作目录，空会话展示欢迎卡片与命令提示，对话使用整个内容宽度，底部固定暖橙色输入区、运行状态和快捷键提示。打开多个会话后显示紧凑切换栏，当前会话始终可见；窄屏收起欢迎卡片并精简提示，极小窗口提示调整尺寸。已提交历史、临时流式输出和多行输入支持同一组 slash 命令。

Assistant 正文在流式输出和历史回放中使用同一套 Markdown 渲染：支持标题、粗体、斜体、删除线、行内代码、列表、任务项、引用和链接。身份与流式状态单独占行；代码块显示语言、保留缩进与空行，Tab 按四列展开，长行软换行并以 `↪` 标识续行。中文、组合字符和 emoji 按终端显示宽度排版。窗口缩放时按源码位置恢复正在阅读的正文，回到底部后继续跟随输出。用户输入、工具结果和本地命令输出保留原有展示；表格使用 `|` 分隔逐行显示、表头加粗，暂不自动对齐列宽；代码块暂不做语法高亮。

TUI 的 `/skills` 打开居中的搜索面板，不将技能目录写入对话历史。顶部显示匹配数量和搜索框，列表每项一行显示名称及弱化的来源目录，下方详情区显示选中技能的完整描述和绝对路径。搜索忽略大小写，匹配名称和描述，名称前缀匹配优先；↑/↓ 或滚轮移动选择，PgUp/PgDn 滚动详情。Enter 将 `/skill NAME ` 回填到输入区，补充参数后再次 Enter 才发送；Esc 或 Ctrl+C 关闭面板并保留原有草稿。面板内 Tab / Ctrl+N 仍可切换或新建会话，各会话保留自己的搜索与选择状态。浏览时后台任务和模型输出继续更新，Ctrl+C 优先关闭面板。

输入单行 `/skill ` 时，名称位置自动出现最多六行的前缀补全候选。↑/↓ 选择，Tab 或 Enter 接受候选并补空格，Esc 隐藏，继续修改名称后重新显示。候选打开时 Tab 用于补全；关闭后恢复切换会话。进入参数区或多行输入后关闭候选，参数中的引号、换行和尾部空白按原规则保留；粘贴只插入文本。搜索和接受候选均不读取技能正文或发起模型请求。窄屏隐藏来源列并减少可见行数，空间过小时提示调整窗口，仍可关闭面板。

普通 REPL 的 `/skills` 输出数量、名称、缩进的完整描述和调用提示，省去逐条绝对路径；`--json` 继续返回完整的 `name`、`description`、`path` 字段。

| 快捷键 | 行为 |
| --- | --- |
| Enter | 发送整个输入区；运行中作为 steering |
| Alt+Enter | 插入换行 |
| 粘贴 | 整段插入，多行内容不会自动执行 |
| Tab / Ctrl+N | 切换已打开会话 / 创建会话 |
| 技能补全 ↑ / ↓、Tab / Enter、Esc | 选择候选、回填名称、隐藏候选；回填后再次 Enter 才发送 |
| 技能面板 ↑ / ↓、滚轮、PgUp / PgDn | 移动选择；翻页键滚动完整描述和路径 |
| 技能面板 Enter、Esc / Ctrl+C | 回填调用命令；关闭面板并保留草稿 |
| ↑ / ↓ | 单行或多行首/末行边界选择历史，返回最新位置恢复草稿 |
| Ctrl+U / Ctrl+R | 撤销 / 重做编辑 |
| 鼠标滚轮 / 触控板纵向滚动 | 每次滚动对话三行，不改变输入草稿或选择输入历史；回到底部恢复跟随 |
| PageUp / PageDown | 滚动对话；上滚后保持当前位置，回到底部恢复跟随 |
| F6 | 切换输入区与工具浏览；浏览时 ↑ / ↓ 选择工具，Enter 展开或收起，Esc 返回输入区 |
| 点击工具标题 | 展开或收起该次调用，并进入工具浏览 |
| Ctrl+O | 切换详细 transcript；返回后恢复逐个工具的展开状态 |
| Ctrl+C | 运行中取消并等待收尾；空闲时退出 130 |
| 空输入 Ctrl+D / `/exit` | 收尾全部会话后正常退出 |

工具调用与结果合并成独立工具块，默认所有状态均只显示一行标题，按状态、工具名和关键参数的顺序排列；长摘要以省略号截断。连续工具块之间不留空行，与用户消息和助手正文之间保留间隔。运行中、失败、取消、超时和执行前拒绝均通过标题标识，不自动展开。点击标题或在工具浏览中按 Enter 可查看参数、已保留的完整输出、退出码、结果截断、返回数量上限和完整输出文件路径等详情。运行中的 stdout / stderr 分别维护有界尾部，展开即可查看，完成后使用可靠结果替换。

逐个工具的展开状态在当前进程的会话切换、resize 和事件重同步后保留；重新启动时从默认折叠状态展示。工具浏览期间输入草稿保持不变，折叠展开和历史上方的工具更新尽量保持当前阅读位置。恢复会话时，工具状态、退出码和输出文件路径从日志重建，不依赖临时事件；旧版快照缺少展示元数据时仍可显示名称、参数和已有结果。

每个会话分别保留输入草稿、编辑历史和滚动位置；后台会话更新显示未读标记。切回后从可靠快照恢复，流式展示出现缺口时清除残缺草稿并提示同步。TUI 启用鼠标事件捕获，避免终端将滚轮转换成输入历史的方向键。退出时界面显示 Closing，等待全部会话和 MCP 关闭后恢复终端；正常返回、错误和 unwind 都会退出 raw mode、alternate screen、bracketed paste 和鼠标捕获。`--tui` 需要 stdin/stdout 都连接终端，不能与 `--json` 或 `--print` 组合。

进程参数及 slash 命令均使用 clap 定义和校验，`--help`、`--version` 无需配置文件。支持 `--flag=value`；单值参数重复指定返回参数错误 2。配置覆盖只有显式指定才生效；`--tools ''` 表示禁用全部内置工具，工具列表仍支持逗号分隔和两侧空白。`/compact`、`/follow-up`、`/skill`、`/template` 的自由文本尾部保留引号、换行及空白，不做 shell 展开。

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

`--json` 将 stdout 切换为 NDJSON，每行都是一个完整 JSON 对象。输入仍为普通文本或 REPL 命令。记录 `type` 包括 `session`、`accepted`、`event`、`result`、`snapshot`、`tree`、`error`、`help`、`cancel_requested`、`queued`、`steering_accepted`、`compacted`、`skills`、`templates`、`lagged`；`result` 含最终 `Run` 和快照。`event` 为标准 `ServerEvent` 信封，含独立 `eventSeq` 与可靠日志位置 `recordSeq`；流式 `item.delta` 是临时展示。观察者落后会收到 `lagged`，可用 `/status` 获取权威快照。`result` 为可靠结论，展示事件允许丢失。

`--max-requests N` 设置每任务模型请求上限（默认 32）；`--bash-timeout N` 设置每条 shell 命令的秒数上限（默认 120）。`-v / --verbose` 将工具进度与结果输出到 stderr；默认 stdout 只输出最终回答。Ctrl+C 在运行中请求协作取消并等待工具收尾；REPL 空闲时 Ctrl+C 退出。

退出码：完成 `0`，配置/执行失败 `1`，参数无效 `2`，print 任务取消或 REPL 空闲时 Ctrl+C 为 `130`。REPL 中任务失败后可继续输入；REPL 正常 `/exit` 或 EOF 为 `0`。工具错误交回模型处理，单个测试失败不直接决定任务结论。工具可访问 cwd 外的路径，详见 [Harness 工具与取消契约](../../crates/rpi-harness/README.md)。


## 开发与验证

启动装配和统一关闭位于 `src/app.rs`，会话工厂与句柄位于 `src/sessions.rs`，`src/command.rs` 只解析输入并返回类型化执行结果。`src/output.rs` 编码原有文本/NDJSON；print、REPL 和 `src/tui/` 分别驱动三种前端，框架依赖仅进入 CLI crate。

TUI 以 watch 快照维护可靠状态，为每个 Run 独立持有 wait future；详细展示流仅订阅前台会话。输入、resize、快照和流式增量共用 34ms 帧预算；空闲时没有持续 draw。历史按来源条目构建文本和工具块，折行按块及宽度缓存，窗口只复制可见行；流式进度仅使对应工具块的缓存失效。折行缓存使用 Ratatui 的 `unstable-rendered-line-info` API，并通过 Unicode 与 resize 测试验证；升级 Ratatui 时需要保留相关回归。

`/help`、普通命令结果和错误提示按到达时已观察到的消息位置插入显示历史，后续回答不会越过这些输出。记录输出前会读取最新会话快照，避免命令结果先于 watch 更新到达时使用过期位置；缩放和切回会话时保留这些显示位置。`Outcome::Skills` 在 TUI 中分派给独立 skills 面板，目录和补全复用启动时发现的资源；不修改 Harness 接口、发现优先级或 NDJSON 协议。

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo tree -p rpi-cli -d
cargo test -p rpi-cli cached_history -- --nocapture
```

单元测试覆盖参数边界、非 Unicode 路径、原文尾部、Unicode 输入和撤销、会话隔离、事件重同步、滚动和布局。集成测试复用本地模型/MCP fixture，并以 PTY 检查 raw mode 恢复、取消收尾、多行粘贴、resize、空闲输出和后台会话关闭。布局文字通过 TestBackend 校验，PTY 不依赖 Ratatui 差量输出中空格的字节排列。

## 工具审批

默认 `--approval ask`：终端 REPL/TUI 可审批，print/JSON/管道拒绝需要审批的调用。`--approval never` 不询问并拒绝未授权动作；可信自动化显式使用 `--approval auto-approve`，它不会覆盖配置中的 deny/强制 ask。

TUI 在聊天底部展示审批卡片，保留聊天上下文与未发送的草稿。先展示命令、文件内容或编辑替换片段，再展示编号选项：默认选中单次允许，`↑/↓` 选择、Enter 确认，也可直接按编号。会话选项明确标注同一工具的精确路径、完整命令或完整参数；强制逐次确认时不提供会话选项。`e` 输入拒绝反馈，Enter 发送，Esc 返回选择；在选项界面按 Esc 或 Ctrl+C 停止整个运行。`PgUp/PgDn` 或滚轮滚动内容，`Ctrl+O` 查看含策略原因、来源及原始参数的详情，Tab 切换会话。小到无法展示动作和选项的窗口只允许取消，放大后继续审批。

普通 REPL 展示相同的动作预览与编号选项，直接输入编号即可回复已显示的当前请求。也可通过 `/approvals` 查看请求，使用 `/approve ID once|session|deny|cancel [reason]` 回复并附上拒绝反馈。会话批准不跨进程保留。其他普通输入继续作为 steering；终端 EOF 取消活动运行，管道 EOF 仍等待任务完成。

配置文件可添加 `permissions` 规则，CLI 参数覆盖模式；详见[权限审批设计](../../docs/tool-approval-design.md)。Session 日志仅使用 schema v2。
