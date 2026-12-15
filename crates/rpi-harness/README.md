# rpi-harness

Coding Agent 的原生执行宿主。`Runtime` 创建并持有多个会话任务，`SessionHandle` 提供提交、等待、运行中控制、快照与展示订阅。每个 Session 独占权威历史、执行环境和内存/JSONL 存储；每次 Run 使用临时 Core Agent，通过有界请求与确认更新 Session。CLI 使用同一套 API。

`session/` 包含会话所有者、状态、命令与文件持久化实现；`store` 提供无锁只读 `SessionStore` 与 `fork_session`；`execution` 连接一次 Core 执行与提交请求；`runtime` 只管理注册、任务所有权与关闭。SDK 与协议对齐为四层模型（`Session → Run → Step → Item`），JSONL 仅接受 schema v3，不兼容旧日志。组件职责与数据流见[整体架构](../../docs/architecture.md)。

## 原生调用

`Client` 与 `Model` 沿用 `rpi-ai` 的显式配置，模型需开启 `tool_calling`。

```rust,no_run
use rpi_ai::{Client, Model};
use rpi_harness::{Runtime, SessionOptions};
use rpi_protocol::Input;

async fn task(client: Client, model: Model) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new();
    let session = runtime.create_session(SessionOptions::new(client, model)).await?;
    let run = session.submit(Input::from("检查项目并修复测试失败")).await?;
    let result = session.wait(&run.id).await?;
    println!("{}", result.output_text.as_deref().unwrap_or(""));
    println!("{} 条项目", session.snapshot().items.len());
    // 后续 submit 沿用同一会话；始终 await shutdown 等待工具回收。
    runtime.shutdown().await?;
    Ok(())
}
```

初始化配置统一使用 `*Options`：必填依赖通过 `new` 提供，可选字段通过结构更新语法覆盖，与 `AgentOptions` 一致。`SessionOptions` 默认使用当前目录、内存持久化和模型的输出 token 上限；本地目录、工具、扩展和执行限制放在 `WorkspaceOptions` 中：

```rust,no_run
use rpi_ai::{Client, Model, RequestOptions};
use rpi_harness::{Runtime, SessionOptions, SessionPersistence, WorkspaceOptions};

async fn create(client: Client, model: Model) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new();
    let session = runtime.create_session(SessionOptions {
        workspace: WorkspaceOptions {
            cwd: "/path/to/project".into(),
            max_steps: 16,
            ..Default::default()
        },
        persistence: SessionPersistence::Jsonl("session.jsonl".into()),
        request_options: RequestOptions {
            max_tokens: Some(2048),
            ..Default::default()
        },
        ..SessionOptions::new(client, model)
    }).await?;
    session.close().await?;
    runtime.shutdown().await?;
    Ok(())
}
```

API 迁移：`SessionSpec` → `SessionOptions`，`SessionSettings` → `WorkspaceOptions`，`ProviderConfig` → `ProviderOptions`，`McpServerConfig` → `McpServerOptions`。`create_session` 的持久化参数移入 `SessionOptions.persistence`，原 `with_options` 改为直接设置 `request_options`。

可运行示例支持连续传入多个提示词：

```sh
MODEL=my-model BASE_URL=http://localhost:8000/v1 API_KEY=local \
  cargo run -p rpi-harness --example session -- \
  '读取 README.md，介绍项目' '有哪些组件？'
```

## 工具权限与审批

默认仅自动允许工作区内内置读取，编辑、shell、外部路径和未知工具需要授权。SDK 默认不启用审批通道，因此未授权调用直接返回工具错误。宿主可设置 `SessionOptions.approval.channel = ApprovalChannel::Handle`，通过 `watch()` 的 `pending_approvals` 读取请求，再调用 `respond_approval`；等待时查询、取消和关闭保持可用。

`WorkspaceOptions.permissions` 配置 `ask / never / auto-approve` 模式及精确规则。自动化若明确信任项目，可显式设置 `settings.permissions.mode = ApprovalMode::AutoApprove`，此模式不覆盖 deny 或强制 ask。会话授权仅在当前 owner 内存有效，恢复时未决审批过期，不重放工具。

公共接口、授权范围、配置实例和 v2 审计流程见[权限审批设计](../../docs/tool-approval-design.md)。审批不提供 OS 隔离。

## 工具契约

| 工具 | 参数与行为 |
| --- | --- |
| `read` | `path`，可选 `offset`（从 1 开始）和 `limit`（默认 2000 行）；UTF-8 文件最大 16 MiB，提示后续读取位置 |
| `edit` | `path / old_text / new_text`；要求恰好一次精确匹配，重叠匹配也算歧义；返回 unified diff，保留原文件换行 |
| `write` | `path / content`；创建父目录，创建或覆盖文件，返回写入字节数 |
| `bash` | `command`，可选 `timeout_seconds`；执行 `bash --noprofile --norc -c`，cwd 属于 Session，继承宿主环境，stdin 关闭 |
| `grep` | `pattern`，可选 `path / glob / ignoreCase / literal / context / limit`；ripgrep JSON 搜索，默认 100 个匹配，保留上下文 |
| `find` | `pattern`，可选 `path / limit`；fd glob 搜索文件及目录，默认 1000 项，返回相对搜索根目录的路径 |
| `ls` | 可选 `path / limit`；列出隐藏项，目录加 `/`，忽略大小写排序，默认 500 项 |

工具全部串行执行。相对路径以 Session cwd 为基准，绝对路径和父路径可用；cwd 不提供文件系统隔离。当前 shell 收尾实现面向 macOS/Linux：每次创建独立进程组，超时或取消时终止进程组并 await shell 与输出管道；shell 正常退出时也清理留在该组的后台子进程。不支持保留后台服务，也不承诺清理主动脱离进程组的程序。

默认每个工具输出预览最多 32 KiB，bash 在 stdout/stderr 间平分预览预算；提示和元数据不占该预算。read/edit/write/bash 的完整截断输出保存在系统临时目录的 `rpi-output-*` 文件，路径同时出现在模型文本和 `details` 中。文件不会随 Session 销毁立即删除，可在检查后自行清理，也可能被系统临时目录清理策略移除。bash 的两个输出流分别保留 artifact；进度只用于展示，不进入模型历史。

## 类型化工具与组合

工具作者只需实现 `rpi_agent::Tool`。关联参数类型同时实现 `serde::Deserialize` 和 `schemars::JsonSchema`，字段注释、serde 默认值及 schemars 约束会进入 schema；使用 `#[serde(deny_unknown_fields)]` 拒绝未知参数。`Extension::add_tool(tool)` 自动生成并缓存声明、擦除执行类型，无需手动包装或使用 `Arc`。执行方法直接接收参数结构与 `ToolContext`，返回 `AgentToolResult`；Core 统一校验 schema，serde 解码错误保留底层 source。

设计参考 [Rig 的工具边界](https://github.com/0xPlaygrounds/rig/blob/main/crates/rig-core/src/tool/contextual.rs)：公开类型化作者接口，异构调度 trait 和类型适配器留在 Core 内部。注册后使用可克隆的 `RegisteredTool` 句柄，共享同一实现与声明；hooks 替换工具集合也使用该句柄。MCP 的运行时 schema 通过 `DynamicTool` 注册到同一执行链。

```rust,no_run
use rpi_agent::{Tool, AgentToolResult, BoxFuture, ToolContext, ToolError};
use rpi_harness::{Extension, WorkspaceOptions, tools::BuiltinTool};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GreetingParams {
    /// Name to greet.
    name: String,
}
#[derive(Debug)]
struct Greeting;
impl Tool for Greeting {
    type Params = GreetingParams;
    fn name(&self) -> &str { "greet" }
    fn description(&self) -> &str { "Greet a person by name." }
    fn execute(&self, params: GreetingParams, _: ToolContext)
        -> BoxFuture<'_, Result<AgentToolResult, ToolError>>
    {
        Box::pin(async move {
            Ok(AgentToolResult::text(format!("Hello, {}!", params.name)))
        })
    }
}

let mut extension = Extension::new("greetings");
extension.add_tool(Greeting);
let mut settings = WorkspaceOptions::new(".");
settings.builtin_tools = vec![BuiltinTool::Read];
settings.extensions.push(extension);
// Assign settings to SessionOptions.workspace when creating the session.
```

`WorkspaceOptions.builtin_tools` 默认为 `BuiltinTool::coding()`，即 `[Read, Edit, Write, Bash]`；新增搜索工具默认关闭，声明顺序与配置一致。使用 `BuiltinTool::read_only()` 选择 `[Read, Grep, Find, Ls]`，清空列表关闭全部内置工具。扩展、MCP 与所选内置工具的名称必须唯一，同名不会静默覆盖。要替换内置工具，先从列表移除对应项，再通过 `Extension::add_tool` 注册同名实现。基础 prompt 不绑定具体工具名称，实际工具能力由当前声明决定。

内置实现分别公开为 `ReadTool / EditTool / WriteTool / BashTool / GrepTool / FindTool / LsTool`，可用显式 cwd、输出预算和 shell 时限构造，再通过 `Extension::add_tool` 注册；它们不持有整个 WorkspaceOptions。自行组合内置实现时，应从默认选择中移除同名项。旧的 `TypedTool` / `ToolAdapter` 和 `AgentTool` 接口已移除：类型化实现改为 `rpi_agent::Tool` 并使用 `add_tool`；已有动态 schema 和回调改用 `DynamicTool` 与 `add_dynamic_tool`。

`tools::OutputCapture::new(max_bytes)` 提供通用分块捕获：依次 `push(&bytes).await?`，最后 `finish().await?` 得到 `CapturedOutput`；完整文本可直接使用 `CapturedOutput::text(&text, max_bytes).await?`。通过 `preview()`、`bytes()`、`is_truncated()` 和 `artifact()` 读取结果，`display()` 生成带 artifact 提示的模型文本。UTF-8 按完整字节流解码，预览不超过预算；无效字节仅在预览中替换，artifact 保留原始内容。超限才创建临时文件，未完成捕获在 Drop 时清理，已交付 artifact 保留供后续读取。发生 I/O 错误后应丢弃该捕获对象。

输出捕获是可选公共能力，不会自动改写扩展或 MCP 的结果，也不改变 hooks 与 raw/final 结果的提交顺序。配置与替换的完整示例见 [typed_tools.rs](examples/typed_tools.rs)，可离线运行：

```sh
cargo run -p rpi-harness --example typed_tools
```

## 只读探索与 Pi 行为对齐

SDK 可直接配置 `settings.builtin_tools = BuiltinTool::read_only()`；CLI 支持：

```sh
rpi --tools read,grep,find,ls -p '梳理 src 的模块结构'
rpi --tools read,bash,edit,write,grep,find,ls -p '修复测试失败'
rpi --tools '' -p '只根据现有上下文回答'
```

`agent.local.json` 可设置 `"builtin_tools": ["read", "grep", "find", "ls"]`；显式 `--tools` 覆盖该配置，未配置时仍用原四工具。该选择仅控制内置工具，不会关闭扩展、MCP 或 hooks 提供的工具；调用方需要按自己的能力边界组合它们。

实现参考 [Pi 工具源码快照 6cf20d5378b7](https://github.com/badlogic/pi-mono/tree/6cf20d5378b764e6115faf5aba250a998765401e/packages/coding-agent/src/core/tools)，关键设计原因也注释在实现位置：

- `grep` 直接执行 `rg --no-config --json --line-number --color=never --hidden`，不经过 shell。搜索不受 `RIPGREP_CONFIG_PATH` 影响；正则、字面量和 glob 保持为参数数据。上下文来自 rg 事件，不重新读取文件，所以可以搜索超出 read 工具大小限制的文件。匹配行格式为 `path:line: text`，上下文为 `path-line- text`；无匹配是正常结果。
- `grep` 使用搜索目录作为子进程 cwd，并搜索 `.`，让 `src/*.rs` 等 glob 锚定搜索根目录，符号链接目录也可正确匹配。`./` glob 前缀会去除，`!` 排除规则保留。忽略规则遵循 rg：仓库内尊重 `.gitignore`，显式正向 glob 可以重新包含被忽略的文件。单行展示与 Pi 一样限制为 500 个 UTF-16 单位，不拆开 emoji；完整内容可再通过 read 获取。
- `find` 使用 fd 的 glob 和 smart case：不带 `/` 的模式匹配任意深度的文件名；相对路径模式锚定搜索根目录；全小写模式忽略大小写，包含大写则区分大小写。包含隐藏项，默认不跟随目录符号链接，目录结果保留 `/`。仓库外启用 `.gitignore`，仓库内保留 fd 原生的嵌套仓库忽略边界。
- 两种搜索都多观察一个匹配，确认存在第 N+1 项后才报告达到数量上限；grep 同时保留最后一个选中匹配的尾部上下文。`limit` 数值向下取整，低于一按一处理；`context` 向下取整，低于零按零处理，与 Pi 的数值归一化一致。
- `ls` 包含隐藏项，跟随符号链接判断目录，跳过失效链接和列举后消失的条目。按忽略大小写的固定字典序排序后分页，同名大小写使用精确名称决胜，保证不同宿主 locale 下页序稳定。
- 搜索结果保持完整行，按配置的字节预算截断，`details.truncation` 记录总数与输出数；数量超限分别记录 `matchLimitReached / resultLimitReached / entryLimitReached`。搜索页可以缩小条件重跑，不产生完整输出 artifact。取消、解析错误和提前达到上限都会终止并 await 对应子进程。

有意保留的 rpi 适配：字节预算沿用 WorkspaceOptions（默认 32 KiB，Pi 为 50 KiB）；fd 使用 NUL 分帧，避免文件名中的换行被算作多条结果；rg 单条 JSON 记录另设 16 MiB 上限，防止超长单行耗尽内存；路径沿用 rpi 的 cwd/绝对路径约定。工具执行不负责下载依赖：`grep` 需要 PATH 中的 `rg`，`find` 需要 `fd`，缺失时返回工具错误。SDK 可用 `GrepTool::with_executable` / `FindTool::with_executable` 指定已有二进制路径。当前进程回收与平台支持范围沿用原有 macOS/Linux 宿主约定，未加入 PowerShell 工具。

搜索契约测试需要安装 ripgrep 和 fd；与运行时使用同一执行路径，不使用伪造的搜索结果：

```sh
cargo test -p rpi-harness --test search_contract
```

## Prompt、运行与取消

创建时规范化 cwd，按根目录到 cwd 的顺序读取存在的 `AGENTS.md`，每份限制 256 KiB，拒绝不可读或非 UTF-8 内容。通过 `resources().await` 查看启动时加载的 settings、Prompt 和来源，当前生效的 system/tools 通过 `projection().await` 查看；嵌套目录中的 AGENTS 需由模型在修改前按提示检查。资源在 Session 创建时加载，之后不会自动重载。

`WorkspaceOptions` 默认每次 Run 最多执行 32 步（`max_steps`），每次 bash 最多执行 120 秒；工具可缩短但不能放宽 shell 时限。达到步数上限时 Run 以 `Incomplete(MaxSteps)` 结算，保留已完成的文件修改和历史。`model_retries` 默认 0，可启用对单步内暂时性模型流错误的有限重试；重试不消耗 `max_steps`，也不重放工具。`set_options().await` 可修改下次执行的模型选项。

`session.cancel(&run_id).await` 请求协作取消，随后继续 `wait(&run_id).await` 等待所有已启动工作收尾。已经开始的文件写入会等待完成，正在运行的 shell 会终止并回收，未启动工具补错误结果；取消不回滚文件。丢弃 Handle 只脱离客户端，会话仍由 Runtime 持有。

`submit` 的回执表示输入事实已接受并返回初始 `Run`，`wait` 返回最终 `Run`。`Failed` 是业务结果；`run_error(&run_id).await` 可进一步检查原始 SDK 错误链与 partial 草稿。命令失败和无法可靠结算通过 Result 错误通道返回。已完成展示项保存在 `snapshot().items` 中。

`subscribe()` 返回容量 128 的标准 `ServerEvent` 广播；无人接收或消费滞后不阻断执行。流式 `ItemDelta` 是临时展示，wait 不依赖展示；慢观察者通过 snapshot 重同步。`watch()` 读取 Session 发布的最新 `SessionView`，不会反向写状态。

`snapshot().sources` 与 `messages` 一一对应，提供稳定的原始条目 ID；`tool_executions` 暴露活动投影中的工具开始状态、最终结果和应用侧 `details`。调用身份由声明该调用的 `entry_id` 与 `call_id` 共同确定，同一 ID 在后续模型回合复用时仍能区分；`record_seq` 标记声明位置，可用于过滤旧调用的迟到进度。最终结果提交后即在快照中可见，无需等待对应的消息条目；恢复日志可重建这些信息，导航与压缩会过滤不在当前投影中的调用。展示层的折叠状态不写入会话日志，也不影响模型上下文。

## 持久化、树和恢复

`Runtime::create_session(options)` 按 `options.persistence` 创建内存会话或新 JSONL，`open_session(options, path)` 独占打开并恢复已有日志（使用显式 path，忽略创建时的 persistence 选项）。提交完整记录并成功 `sync_data` 后才更新权威投影；日志创建和坏尾部备份也同步目录元数据。输入接受、完整 assistant、工具真正开始、原始/最终结果、运行结算均有记录。assistant 或 ToolStarted 提交失败时工具不会开始；存储故障使会话进入 Faulted，必须重新打开。

恢复保留已接受输入，将未结束的 Run 结算为 `Interrupted`，修复工具配对。只恢复可确认的最终结果，否则补充副作用未知的中断错误；不会再次执行工具或 hooks。不完整末行先备份再截断，中部错误拒绝可写打开。`pending_inputs().await` 可检查尚未物化的持久输入。日志由文件独占锁保护，不能同时打开两个写会话。

`tree(include_items).await` 保留所有分支，`projection().await` 返回活动路径及消息来源；`checkout(None)` 回到空根，`checkout(Some(item_id))` 切换到历史节点继续。结构操作要求 Idle，不能切入未结算的工具组，也不回滚文件系统。`compact(summary, retained_from_item_id)` 追加摘要节点并保留原始节点；保留边界同样不能拆开工具调用和结果。未加载会话的列表、只读投影与分叉由无锁 `SessionStore` 提供。

## Runtime 多会话

在同一个 Runtime 上多次 create_session / open_session 获得独立 Handle，`runtime.session(id).await` 查找会话，`list().await` 读取所有快照。每个会话最多一个活动 Run，不同 cwd 的模型与工具独立运行。运行中可 steer、follow_up、cancel、tree 或 projection；导航和手动压缩要求空闲。

Session 任务同时驱动命令、Core 可靠请求、临时 Run future 与展示。Core 不借用 Session；hooks 与压缩只持有请求端点，全部更新由 Session 接受。已接受的 model/options/system/tools 变更保持到后续 Run，替换 committed history 会被拒绝。

`close()` 与 `Runtime::shutdown()` 发出协作取消、继续确认执行请求、等待已启动工作，然后释放日志并 join 实际任务。并发等待者共享完成结果；取消一个等待者不丢失 join。保留旧 Handle 不继续占用文件锁。Drop Runtime 只请求取消，宿主应显式 await shutdown。原生多会话用例见 [runtime.rs](examples/runtime.rs)。

## Skills、模板、扩展与 MCP

启动时按祖先到 cwd 的顺序发现 `.agents/skills/*/SKILL.md`、`.rpi/skills/*/SKILL.md`、`.rpi/prompts/*.md`，再加载 settings 中的显式目录。同名资源由后面的目录覆盖。Prompt 仅列出 skill 名称、描述和路径；完整 instructions 通过 `Skill::load()` 或 read 工具按需读取。模板支持 `{{arguments}}` 展开，CLI 提供 `/skill` 和 `/template`。

`settings.extensions` 接收 `Extension`，通过 `add_tool` / `add_dynamic_tool` 注册工具，并可安装 `Arc<dyn AgentHooks>`；名称冲突和非法 schema 会在会话创建时拒绝。hooks 按注册顺序接收前面的变换，工具 Block、回合 End 和重试 Stop 具有否决作用。所有工具，包括 hook 替换的工具，都经过 Core 的统一执行提交屏障，且由 Session 强制串行。持久 history 的替换应使用树导航或压缩 API，扩展不能绕过日志直接替换 committed messages。

`mcp::McpConnection::connect` 启动显式配置的 stdio server，执行 initialize、分页 tools/list，再由 `extension()` 生成有前缀的工具注册。当前支持 MCP `2024-11-05` 的 tools；请求串行，支持错误、超时与取消，失败连接停止进程且不重放请求。未提供 HTTP MCP、sampling、roots 或 elicitation。调用 `close().await` 可显式停止和回收 server。

`McpServerOptions` 的 Debug 输出保留服务名称、命令、参数数量、环境变量名称及超时，省略参数和环境变量的值，避免调试日志泄露凭据。

设置 `context_budget` 启用模型消息序列化字节预算；它是保守的消息体积限制，不是 tokenizer 或 provider context-window 估算。`auto_compact = true` 在超限时用独立无工具模型请求生成摘要，保留最新用户任务与完整工具组，摘要完整、未取消、上下文 revision 未变且满足预算才由 Session 追加。失败、截断、取消和仍超预算均保留原历史；原始节点始终保留。模型请求计数包含主执行请求准备、重试和摘要，均受同一个每 Run 预算限制；提前预留的主请求即使随后准备失败也会计入。

历史归属、提交顺序及运行中控制见[整体架构](../../docs/architecture.md)，执行阶段见[状态机设计](../../docs/rpi-agent-state-machine-design.md)。远程接入尚未实现。
