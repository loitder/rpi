# rpi CLI 框架化重构方案

状态：已实施（2026-12-09）。基于工作区当前的 `SessionOptions` / `WorkspaceOptions` 接口；实施与验证记录见第 11 节。

## 1. 结论与范围

采用 **clap + Ratatui + Crossterm + ratatui-textarea**。clap 管参数、校验和帮助，Ratatui 管布局、组件与差量绘制，Crossterm 管终端生命周期和输入事件，ratatui-textarea 管输入编辑。Tokio 继续承载异步执行。

同时拆开 CLI 的启动装配、会话控制和三种前端。保留 `rpi-harness` 的执行与持久化职责，复用现有 `Runtime` / `SessionHandle`，框架依赖只进入 `apps/rpi-cli`。

本轮保持现有入口：默认 REPL，`--tui` 进入全屏，`-p` 单次执行，`--json` 选择 NDJSON 输出。终端默认进入 TUI、命令行改成子命令、配置格式迁移，均不与这次框架替换捆绑。

完成标准是移除手写参数循环、终端字节解码、字符宽度表、光标编辑、ANSI 帧拼接和 `stty` 子进程，并让命令执行不再依赖具体界面。

## 2. 重构前实现及实际问题

| 位置 | 当前职责 | 重构原因 |
| --- | --- | --- |
| `apps/rpi-cli/src/args.rs`，163 行 | 参数循环、数值转换、冲突校验、静态帮助 | 参数定义、帮助和校验重复维护，不能直接复用生态里的补全和类型校验 |
| `apps/rpi-cli/src/terminal.rs`，602 行 | raw mode、按键解码、UTF-8、编辑历史、宽度计算、排版、绘制 | 自建终端与编辑器基础设施，维护粘贴、组合字符、resize、跨平台和错误恢复的成本高 |
| `apps/rpi-cli/src/main.rs`，737 行 | 启动、MCP 生命周期、会话表、三种循环、slash 命令、JSON 和文本输出 | `command()` 接受 `Option<&mut Terminal>`，业务控制直接选择输出渠道；前端重复处理取消、切换和结果 |

TUI 每次循环都重新读取各会话完整快照、展开全部历史并输出整帧；100ms 的 tick 保证空闲时仍会刷新。历史增长后，快照复制、重新折行和终端写入都会变贵。

当前 `SessionHandle` 已提供 `watch()`、`subscribe()`、`wait()`。这些足够构建新界面，无需为上框架先改造 Harness。现有 CLI 集成测试还覆盖了 print、管道、恢复、MCP、PTY 终端恢复和取消收尾，是迁移的行为基线。

## 3. 框架选型与依赖

以下版本与 MSRV 根据 crates.io 元数据在 2026-12-09 核对；工作区 Rust 为 1.94。

| 依赖 | 建议版本范围 | 用途与选择理由 |
| --- | --- | --- |
| `clap` | `4.6`，启用 `derive` | 声明式参数、冲突、类型校验、帮助、版本、退出码；成熟的 CLI 主流方案 |
| `ratatui` | `0.30`，关闭默认 features，启用 `crossterm_0_29` | 布局、状态组件、缓冲区差量绘制、`TestBackend`；保留对 agent 流式界面的控制 |
| `crossterm` | `0.29`，启用 `event-stream` | raw mode、alternate screen、resize、按键、bracketed paste；直接接入 Tokio select |
| `ratatui-textarea` | `0.9` | 多行编辑、光标移动、选区、撤销和软换行；移除自制编辑器 |
| `anyhow` | `1` | CLI 内部错误与上下文；领域错误继续保留原有类型与 source 链 |
| `futures` | workspace 已有的 `futures-util` | `EventStream` 消费与有限异步任务集合 |

本次核对的具体稳定版本是 clap 4.6.10、Ratatui 0.30.2、Crossterm 0.29.0、ratatui-textarea 0.9.5。前两者及编辑器的 MSRV 分别为 1.85、1.88、1.86，均低于工作区版本。实施时使用上述兼容范围，并将解析结果提交到 `Cargo.lock`。

选择 Ratatui 团队维护的 `ratatui-textarea`：其 0.9.5 使用 `ratatui-core ^0.1.1`、`ratatui-widgets ^0.3.1` 和 `ratatui-crossterm ^0.1.1`，与 Ratatui 0.30.2 的相应依赖范围兼容。旧 `tui-textarea 0.7` 依赖 Ratatui 0.29，不用于这个组合。显式选择 Crossterm 0.29 backend，实施时用依赖树确认组件类型来自同一套版本。

不再同时引入另一套 UI 框架或行编辑器；保留的 REPL 继续使用标准行输入。Markdown 着色可在框架迁移验收后接入兼容的渲染组件，首版用 Ratatui 的文本组件完成现有展示。

## 4. 模块与依赖边界

先保持一个 `rpi-cli` crate，通过私有模块划分职责。无需新增通用 UI crate 或可插拔 backend trait。

```text
apps/rpi-cli/src/
  main.rs               解析、调用应用、返回 ExitCode
  args.rs               clap 声明、CLI 参数到启动模式的转换
  settings.rs           配置读取和覆盖，产出已有 SDK options
  error.rs              CLI 自有校验错误和退出状态映射
  app.rs                启动装配、MCP 资源、统一异步 shutdown
  sessions.rs           会话创建/恢复、已打开句柄、当前会话
  command.rs            输入分类、类型化命令和执行结果
  output.rs             已有文本/NDJSON 记录编码
  print.rs              单次任务驱动
  repl.rs               行输入驱动与文本/NDJSON 展示
  tui/
    mod.rs              模块声明与内部导出
    app.rs              TUI 状态、事件处理、异步操作协调
    terminal.rs         框架初始化、恢复、panic hook
    input.rs            快捷键映射、编辑组件适配、粘贴
    view.rs             基于 Frame 的布局与绘制
    transcript.rs       历史展示模型、缓存与滚动
```

```mermaid
flowchart TD
    Args[clap 参数] --> App[应用装配与生命周期]
    App --> Print[Print 前端]
    App --> Repl[REPL 前端]
    App --> Tui[TUI 前端]
    Print --> Control[会话与命令控制]
    Repl --> Control
    Tui --> Control
    Control --> Harness[Runtime / SessionHandle]
    Harness --> Facts[watch 快照 / wait 结果]
    Harness --> Events[subscribe 临时事件]
    Facts --> Print
    Facts --> Repl
    Facts --> Tui
    Events --> Print
    Events --> Repl
    Events --> Tui
```

`command.rs` 执行后返回类型化结果，例如 `Started`、`Switched`、`Snapshot`、`Tree`、`Skills`、`Queued`、`ExitRequested`。它不能打印、调用 Ratatui 或生成 JSON。前端根据结果更新状态，或交给 `output.rs` 编码。优先用具体 struct/enum 和函数，共享职责不需要先抽象成 trait。

所有 CLI 自定义错误定义集中在 `src/error.rs`；应用上下文通过 anyhow 附加。库错误不转为失去 source 的字符串后再传递，直到展示边界才格式化。

## 5. clap 参数与命令设计

### 5.1 进程参数

使用 `#[derive(Parser)]` 声明现有 flags，`conflicts_with` 表达 `--tui` 与 `--json / --print` 冲突。`PathBuf` 从 `args_os()` 解析，保留操作系统路径能力；数值使用对应类型和范围校验。

`--help / --version` 在加载配置、启动 MCP、创建会话之前完成。使用 `try_parse` 显式处理 clap 错误，帮助和版本返回 0，参数错误返回 2；进入运行阶段后统一映射运行错误。

关键兼容约束：

- 所有配置覆盖项继续使用 `Option<T>`，不能把 clap 默认值误当成用户显式配置，覆盖文件里的设置。
- `--api` 使用 CLI 自己的 `ValueEnum`，显式转换成 `ApiKind`；不向 SDK 加入 clap 依赖。
- 正整数限制、空白 prompt、空白 resume ID、工具名与重复工具由 clap 的 value parser 校验。
- `--tools ''` 继续表示关闭全部内置工具，`None` 表示未指定；保留逗号分隔和项两侧空白的处理。
- 显式 config/session-dir 相对启动目录；缺省配置和缺省会话目录相对 cwd，保持已有行为。
- 单值参数重复指定统一报参数错误；当前部分覆盖项采用最后一次取值，这是此次采用标准参数规则的明确变化。`-p` 原本就拒绝重复。
- 帮助排版和错误文字改用 clap 输出；保证退出码、关键语义和输出渠道，不要求逐字保持旧帮助。

解析后转换为有效的启动模式：`Print { prompt, output }`、`Lines { output, interactive }` 或 `Tui`。其余配置覆盖放在独立结构中。这样运行层无需反复判断 `tui/json/prompt` 的布尔组合。

### 5.2 会话内命令

保留现有 `/new /resume /tree /branch /compact /status /cancel /follow-up /skills /skill /templates /template /help /exit`，以及 `/quit` 别名。

命令 schema 用 clap 的 `Subcommand` 描述名称、别名、参数和帮助；TUI 与 REPL 共用。输入适配只负责将 `/` 前缀、命令名、固定位置字段和原文尾部送入 schema，不能各写一套参数 switch。命令列表和 `/help` 从同一 schema 生成，后续可供补全使用。

自由文本尾部必须保持原文：`/compact ENTRY SUMMARY`、`/follow-up TEXT`、`/skill NAME ARGS`、`/template NAME ARGS` 的尾部作为一个原始字符串参数交给 clap。普通 prompt 不经过 clap。这里的空白分界是会话协议适配，不引入 shell 引号、转义和变量展开；不能使用通用 shell 分词破坏代码、引号和多行 Markdown。

解析与执行分离。成功解析不代表已接受；`submit / steer / follow_up` 成功返回后，才能显示 accepted/queued。运行期间是否允许 branch/compact 仍由 Harness 做最终校验。

## 6. TUI 状态和事件循环

### 6.1 状态归属

| 状态 | 所有者 |
| --- | --- |
| 已提交历史、当前 Run、取消与结算、分支 | Harness |
| 当前会话、已打开句柄、配置/MCP 资源 | CLI 应用层 |
| 每会话的输入草稿、滚动锚点、临时文本、工具进度、未读状态 | TUI |
| 光标、文本编辑、选区、撤销 | ratatui-textarea |
| 终端大小、绘制缓冲区 | Ratatui/Crossterm |

切换会话时恢复该会话自己的草稿和滚动位置，清除不属于它的临时数据。所有异步反馈带 `SessionId`，运行反馈还带 `RunId`；来自旧会话的完成不能覆盖当前会话。

### 6.2 事件源

TUI 使用单个拥有 UI 状态的 Tokio 事件循环，选择以下输入：

1. Crossterm `EventStream`：按键、resize、paste。
2. 当前会话 `watch()`：权威快照改变。
3. 当前会话 `subscribe()`：临时文本和工具进度。
4. 异步操作完成：提交、加载会话、读取资源、历史操作等。
5. 已启动 Run 的 `wait()` 完成：可靠结算。
6. 有待绘制内容时的帧截止时间。

只保留一个终端事件读取源，不与 Crossterm `read()/poll()` 混用，也不启动自制 stdin 字节线程。按 `KeyEventKind` 处理 press/repeat，忽略 release。

按键先转为应用动作，再更新状态或提交异步操作。创建/恢复会话、资源读取、历史查询等操作不能在按键分支里长时间 await；交给受控任务集合，完成后回送类型化结果。同一会话的结构性变更串行执行，取消和退出仍可响应。任务保存句柄，关闭时统一结算，不能留下 detached 业务任务。

后台会话保留轻量 watch 观察来更新状态和未读标记；只给前台会话消费详细展示流。每个已启动 Run 的 `wait` 独立跟踪，不因 UI 切换而反复创建 wait 请求。切回后台会话时从最新快照恢复，未订阅期间的临时增量不追补。

### 6.3 可靠状态与临时草稿

`SessionView.messages` 是已提交展示的来源，`wait()` 是任务最终结果来源。`DisplayEvent::RunSettled` 可以加快展示，但不是唯一完成信号。

- 临时文本按 `(SessionId, RunId)` 存放，工具进度再按 `call_id` 区分；不拼进已提交历史。
- 首次订阅和重新订阅先建立事件 receiver，再读取快照，以 `event_seq` 建立基线；切换时还校验会话身份，丢弃旧订阅反馈。
- 广播滞后或事件序号出现缺口时，清掉可能残缺的临时草稿，读取最新快照并提示已同步；后续增量标明是片段，不能伪装成完整回答。
- ModelRetry 清掉失败草稿。Run 结算、取消或失败时清理临时层，最终文本与错误以快照/结果为准。
- `event_seq` 与 `record_seq` 各自使用，不能互相比较。前者用于展示顺序/缺口，后者用于持久化位置和缓存失效。
- 当前协议没有 model-attempt/block identity，不能承诺逐块精确衔接。首版在 `record_seq` 前进时保守丢弃旧草稿、以快照重建已提交部分，并拒绝旧持久化位置的迟到增量；可能短暂少显示临时文本，但不能把草稿变成提交历史。不要直接按最新快照的 `event_seq` 丢弃所有未处理事件：Harness 也会在每次展示事件时发布快照。

暂不为精细动画扩充 Protocol。若后续需要精确的流式块衔接，再单独设计带 attempt/block identity 的展示契约。

### 6.4 绘制与性能

状态变化设置 dirty；按键、resize、快照和增量共享一个帧预算，建议最高 30 FPS。同帧内合并文本增量；空闲且没有动画时不持续 draw。Ratatui 负责实际终端差量写入。

已提交展示模型与临时层分别缓存。缓存按会话、持久化位置、终端宽度失效；宽度变化重排，单纯工具进度不重新折行全部历史。watch 也会因临时事件更新，因此先检查版本，避免每个 delta 都调用 `snapshot()` 克隆整段历史。

先实现可见窗口绘制和折行结果复用，避免每帧遍历全部消息。`SessionView` 目前仍是完整历史快照，大历史在每次持久化变化时复制的成本仍存在；本轮不把分页 API 作为前置条件。以长会话样本测量后再决定是否给 Harness 增加增量/分页读取。

## 7. 布局与交互

沿用“会话侧栏 + 对话 + 输入”的结构，用 Ratatui `Layout / List / Paragraph / Scrollbar` 和编辑组件实现。

```text
┌ rpi · model · cwd ───────────── Running / Cancelling / Idle ┐
│ Sessions          │ 已提交对话                            │
│ > current  running│ 工具状态与结果                         │
│   other    idle ● │ ……                                    │
│                   │ 临时回答（明确标识）                  │
├───────────────────┴───────────────────────────────────────┤
│ > 多行输入，内容增高到上限后由编辑组件滚动                 │
├ Enter 发送 · Alt+Enter 换行 · Tab 会话 · Ctrl+C 取消/退出 ─┤
└───────────────────────────────────────────────────────────┘
```

| 操作 | 行为 |
| --- | --- |
| Enter | 提交整个编辑区；运行中为 steering |
| Alt+Enter | 插入换行；不依赖所有终端都能区分的 Shift+Enter |
| bracketed paste | 整段插入，包含换行时也不自动执行 |
| Tab / Ctrl+N | 切换已打开会话 / 新建会话，保留当前快捷键 |
| ↑ / ↓ | 单行或位于首/末行边界时选择历史；多行内部正常移动光标 |
| PageUp / PageDown | 滚动对话，离开底部后暂停自动跟随；回到底部恢复 |
| Ctrl+C | 活跃 Run 请求取消并显示收尾；空闲退出 130 |
| 空编辑区 Ctrl+D | 正常退出；非空时交给编辑器删除 |
| `/exit` | 进入 Closing，收尾所有会话后正常退出 |

应用快捷键优先于编辑器默认键位，明确覆盖编辑器的 Ctrl+N、Ctrl+C 等绑定。窄终端隐藏侧栏，极小终端显示简化提示，布局尺寸必须服从真实 `Frame.area()`，不把终端虚增到最小宽高后继续写越界。

模型文本、工具文本和粘贴内容中的控制序列不能直接写入终端；在展示/输入边界规范化，保留正常 Unicode 和换行。字符宽度、grapheme 编辑和换行委托组件，使用中文、组合字符和 emoji 样本验证结果。

## 8. Print、REPL、NDJSON 与生命周期

Print 和行输入前端不初始化 Ratatui、不打开 raw mode。保留普通 print/管道模式只打印最终回答、诊断去 stderr、JSON stdout 每行一个完整对象的契约。

NDJSON 继续使用现有记录类型和字段，包括代码目前已有的 `help / cancel_requested / queued / steering_accepted / compacted / skills / templates / lagged`，不只保留 README 中简列的类型。输出编码集中到 `output.rs`，不借这次重构改事件协议。

生命周期由 `app.rs` 统一负责：

1. 参数和 TTY 条件校验先完成；TUI 的 stdin/stdout 必须都为终端，非终端仍返回运行错误 1，且不创建会话。
2. 装配配置、Runtime、MCP 和资源。部分初始化失败也要关闭已启动的连接。
3. 运行前端。TUI 正常退出进入 Closing，停止接受新任务，继续展示收尾。
4. await `Runtime::shutdown()`，取消并等待全部前台/后台会话，再关闭所有 MCP 连接；一个失败不能跳过其余清理。
5. 恢复终端并返回退出码；TUI 中的关闭错误先恢复终端，再向 stderr 输出。

应用层提供统一的 shutdown future；TUI 在 Closing 状态下驱动它，并持有 terminal guard 直到结束。Print/REPL 直接等待同一流程。若终端绘制本身已失败，先恢复终端，再完成异步收尾，不继续向损坏的界面绘制。

终端初始化使用 Ratatui/Crossterm 官方 API；薄封装负责进入过程中失败的回滚、bracketed paste 开关，以及正常返回/错误/unwind 时的恢复。采用框架推荐的 panic hook，并链接原 hook。`Drop` 只做同步的尽力恢复，异步收尾由显式 shutdown 完成。panic hook 不提供异步工具清理保证，kill -9/abort 也不在恢复保证内。

正常任务完成 0、运行/配置错误 1、参数错误 2、print 取消或 REPL/TUI 空闲 Ctrl+C 为 130，保持现有语义。运行中按 Ctrl+C 只取消任务，结算后仍可继续交互。

## 9. 分阶段迁移与验收

| 阶段 | 交付 | 退出条件 |
| --- | --- | --- |
| 1. 参数框架 | 替换 `args.rs`，引入 clap，保留现有 flags | 无配置 help/version、冲突、工具选择、路径与覆盖规则验证通过；删除旧 `USAGE` 和参数循环 |
| 2. 控制与展示分离 | 抽出应用生命周期、会话、类型化命令、输出和 print/REPL | `command()` 不再接受 Terminal/输出格式；原有 print/REPL/JSON/MCP 测试通过 |
| 3. 替换 TUI | Ratatui 布局、Crossterm 事件、textarea、watch/wait、按会话保存视图状态 | 原有两项 PTY 测试通过；删除旧 `Decoder`、`stty`、宽度表、编辑器和 ANSI 绘制 |
| 4. 完成验收 | resize/粘贴/Unicode/滞后/后台会话/收尾补测，更新 CLI README | 下述行为验收与静态检查通过，依赖树无不兼容的 UI 类型重复 |

阶段间保持 CLI 可运行；旧 TUI 只存在于迁移过程，完成后整套删除，不保留两套长期 backend。

验收重点：

- 参数：标准 `--flag=value`、非 Unicode 路径、空工具集、数值边界、冲突和重复项；文件配置不被参数默认值意外覆盖。
- 输入：中文/组合字符/emoji 编辑、撤销、多行粘贴不执行、历史草稿恢复和快捷键优先级。
- 展示：窄屏与 resize 不越界；最终消息不与草稿重复；用户上滚后新输出不抢滚动位置。
- 异步：运行中切到另一个会话，旧任务继续并结算；迟到结果不污染当前会话；事件滞后及丢失 RunSettled 后仍退出 Running。
- 生命周期：`/exit` 收尾所有后台任务；启动中途出错关闭 MCP；正常退出、I/O 错误和 unwind 路径恢复终端。
- 输出：现有 NDJSON 对象结构保持，print/管道 stdout 无 UI 内容；重用已有本地模型 stub 和 MCP fixture。

布局用 Ratatui `TestBackend` 检查可见结果，输入/状态用事件序列测试，真实 raw mode 与取消用现有 PTY 测试扩展。现有 PTY 测试若依赖 ANSI 连续字节中的布局文字，应改为检查终端渲染结果或稳定状态提示，避免把差量写入方式当作协议。

实施后运行 `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`；对 `rpi-cli` 运行 `cargo tree -p rpi-cli -d` 检查组件依赖。对长对话/密集增量做定向测量，记录空闲不重绘、帧合并和历史重排的实际行为。实施后的依赖与验证结果记录在第 11 节。

## 10. 官方参考

- [clap 文档](https://docs.rs/clap/latest/clap/) 与 [clap 4.6.10 元数据](https://crates.io/api/v1/crates/clap/4.6.10)。
- [Ratatui 文档](https://docs.rs/ratatui/latest/ratatui/) 与 [Ratatui 0.30.2 依赖](https://crates.io/api/v1/crates/ratatui/0.30.2/dependencies)。
- [Crossterm EventStream](https://docs.rs/crossterm/latest/crossterm/event/struct.EventStream.html)。
- [ratatui-textarea 官方仓库](https://github.com/ratatui/ratatui-textarea) 与 [0.9.5 依赖](https://crates.io/api/v1/crates/ratatui-textarea/0.9.5/dependencies)。
- [Ratatui Crossterm backend features](https://docs.rs/crate/ratatui-crossterm/0.1.2/features)。

## 11. 实施与验证记录（2026-12-09）

四个迁移阶段已完成，默认 REPL、`--tui`、`-p` 与 `--json` 的入口保持原约定。实现按第 4 节拆分为应用生命周期、会话工厂、命令、输出和三个前端；旧 `terminal.rs` 已删除，生产代码不再包含手写按键解码、字符宽度表、ANSI 帧拼接或 `stty` 子进程。

CLI 的 clap 覆盖项通过独立的 `Overrides` 进入 settings，运行层使用有效的 `Mode`。命令的原文尾部适配与 schema 校验分离，执行层只返回类型化结果；文本和原有 NDJSON 对象由 output 编码。TUI 使用一个 `EventStream` 和受控的 future 集合，按会话串行执行命令并允许取消绕过该队列；每个 Run 独立跟踪 wait，退出时结算已接受操作，再驱动统一 shutdown。

验证结果：

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --check` | 通过 |
| `cargo clippy --all-targets --all-features -- -D warnings` | 通过 |
| `cargo test` | 全工作区单元、集成及文档测试通过 |
| CLI 专项 | 16 项单元测试、17 项集成测试通过 |
| `cargo tree -p rpi-cli -d` | UI 组件统一为 Ratatui 0.30.2、ratatui-core 0.1.2、ratatui-widgets 0.3.2、ratatui-crossterm 0.1.2、Crossterm 0.29.0、ratatui-textarea 0.9.5；现存重复项为非 UI 的 base64 / syn |

新增覆盖包括非 Unicode 路径、标准等号参数、重复单值和工具参数、空工具集、文件配置优先级、自由文本原文、Unicode 输入与撤销、独立会话草稿、迟到完成的会话归属、取消不释放结构操作的串行位置、滞后/缺口/重试/旧持久化位置的草稿清理、滚动锚定、窄屏和 resize。真实 PTY 检查多行粘贴不执行、整段撤销、空闲输出、后台工具关闭和取消收尾，并验证正常返回、I/O 错误返回及 unwind 时恢复终端；panic hook 继续调用原 hook。旧 PTY 的侧栏文字断言已适应 Ratatui 跳过空格的差量写入，完整布局由 TestBackend 验证。

定向观察与测量：

- macOS 本地 debug 测试中，2,000 条历史消息在宽度 60 时首次折行约 **95.4ms**；处理 1,000 次文本增量并取可见 20 行约 **415.0ms**。已提交历史只重建 **1 次**，宽度改为 30 后才重建第 2 次；上滚位置在新增输出期间保持。这是诊断样本，不是跨机器的性能指标。
- 使用与生产事件循环相同的帧调度器和 TestBackend，以 Tokio 虚拟时钟验证：初始绘制之后，1,000 次就绪更新合并为 **34ms 后的 1 帧**；其后空闲 300ms 的绘制次数为 **0**。正常和 Closing 状态共用帧预算。
- 真实 PTY 在初始化稳定后观察 300ms，终端新增输出为 **0 字节**；resize 后仍可继续编辑、撤销和正常退出。

折行缓存委托 Ratatui Paragraph 生成并复用可见行，使用其 `unstable-rendered-line-info` feature。升级依赖时需保留折行和布局回归。持久化位置变化仍会重新构建当前会话的完整已提交展示缓存，Harness 的完整快照复制成本也仍存在；增量持久化读取、分页和精细 model-attempt/block identity 按原范围留待后续设计。
