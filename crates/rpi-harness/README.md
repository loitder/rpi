# rpi-harness

Coding Agent 的原生执行宿主。对外对齐四层领域模型（`Session → Run → Step → Item / Artifact`）与 `rpi-protocol` 契约，提供多会话 `Runtime`、目录型 Schema v4 持久化与崩溃恢复、四层上下文治理引擎（`context`）、权限审批屏障、内置工作区工具、`AGENTS.md` + `Skill`（按需加载与 `Skill::expand`）、扩展 Hooks 与 stdio MCP 接入。

## 快速嵌入

```rust,no_run
use rpi_ai::{Client, Model};
use rpi_harness::{Runtime, SessionOptions, SessionPersistence, WorkspaceOptions};
use rpi_protocol::Input;

async fn run_task(client: Client, model: Model) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new();
    let session = runtime.create_session(SessionOptions {
        workspace: WorkspaceOptions {
            cwd: "/path/to/project".into(),
            max_steps: 16,
            ..Default::default()
        },
        persistence: SessionPersistence::Persisted {
            store_root: "/path/to/sessions".into(),
        },
        ..SessionOptions::new(client, model)
    }).await?;

    let accepted = session.submit(Input::from("检查项目并运行测试")).await?;
    let settled = session.wait(&accepted.id).await?;
    println!("{}", settled.output_text.as_deref().unwrap_or(""));

    session.close().await?;
    runtime.shutdown().await?;
    Ok(())
}
```

可运行示例：[session.rs](examples/session.rs) · [runtime.rs](examples/runtime.rs) · [typed_tools.rs](examples/typed_tools.rs)（`cargo run -p rpi-harness --example typed_tools` 可离线运行）。

## 核心模块与契约

- **`Runtime` 与 `SessionHandle`**：
  - `Runtime::create_session` / `open_session` / `session` / `list` / `close_session` / `shutdown` 统一管理活跃会话任务与独占文件锁。
  - `SessionHandle` 提供 `submit` / `submit_with_options`、`wait`、`steer` / `follow_up` / `clear_inputs`、`cancel`、`run` / `runs` / `steps` / `items` / `tree` / `resources` / `context_view`、`checkout`、`prune`、`compact`（支持非阻塞自动摘要）、`update_metadata`、`update_session`（空闲原子切换模型与请求选项）、`approvals` / `respond_approval`、`watch()`（权威 `SessionView`）与 `subscribe()`（有界 `ServerEvent` 广播）。
- **步数、重试与四层上下文治理（`WorkspaceOptions::context`）**：
  - `WorkspaceOptions::max_steps`（默认 32）按 1-based `Step` 计数，超限以 `RunStatus::Incomplete(MaxSteps)` 结算；`model_retries`（默认 0）仅控制单步内瞬态模型流重试，**不消耗 `max_steps`**，也不重放工具。
  - `ContextOptions` 驱动确定性 4 块拼装（分段 `Vec<SystemBlock>`、规范化 `Tools` + `prefix_hash`、冻结 `<environment_context>` / `<environment_delta>` / 子目录 `<nested_instructions>`、活跃分支与压后 4 块水合）及四层长上下文治理：Layer 1（单条 `32 KB / 400 行` 截断 + 单步 `96 KB` 批次折叠并落盘 `ArtifactStore`）、Layer 2（65% 水位缓存感知两梯队批量 `Prune` 至 50% 目标线）、Layer 3（85% 水位 Cache-Safe 快路径 / 慢路径 5 节锚定 `Compact` + `Split-Run`）、Layer 4（步内两级 `ContextOverflow` 抢救与防震荡硬熔断），并提供离线同源 `context::inspect_offline`。
- **目录型 Schema v4 持久化（`rpi-session`）**：
  - 会话采用自包含目录 `ses_*/{events.jsonl,meta.json,artifacts/,backups/}`（支持 `Memory` / `Draft` / `Persisted`）；所有事实先 `sync_data` 确认再推进副作用。崩溃恢复备份并截断损坏尾行、将未结算 Run 记为 `incomplete (interrupted)`、过期未决审批并补齐未配对工具错误，绝不重放工具。
- **权限审批与资源边界**：
  - 默认自动允许工作区内内置只读工具（`read` / `grep` / `find` / `ls`），其余调用按 `WorkspaceOptions::permissions` 求值（`deny > ask > allow`）。嵌入式 SDK 默认关闭审批通道（fail-closed）；启用 `ApprovalChannel::Handle` 后可通过 `watch()` + `respond_approval` 应答。详见 [工具权限与审批契约](../../docs/architecture.md#5-工具权限与审批契约)。
  - 工具以宿主权限串行执行，`cwd` 不构成 OS 沙箱。

## 内置工具、Skills 与 MCP

| 工具 | 默认开启 | 行为要点 |
| --- | --- | --- |
| `read` | 是 | UTF-8 工作区文件读取（默认 2000 行，最大 16 MiB）及同会话 `artifact://art_*` 分页回读 |
| `edit` | 是 | 要求恰好一次精确匹配，返回 unified diff 并保留原换行符 |
| `write` | 是 | 自动建父目录并写入文件，返回写入字节数 |
| `bash` | 是 | 独立进程组执行 `bash --noprofile --norc -c`（默认 120s），取消/超时终止整组并回收 |
| `grep` | 否 | 直接调用 `rg --no-config --json`（不经 shell），默认 100 匹配，保留上下文 |
| `find` | 否 | 直接调用 `fd`（NUL 分帧 + smart case），默认 1000 项 |
| `ls` | 否 | 列举目录（含隐藏项、稳定字典序），默认 500 项 |

- `WorkspaceOptions::builtin_tools` 默认 `BuiltinTool::coding()`（`read / edit / write / bash`），可选 `BuiltinTool::read_only()`（`read / grep / find / ls`）或空列表禁用；扩展通过 `Extension::add_tool` / `add_dynamic_tool` 注册，同名不静默覆盖。
- **层级规范与 Agent Skills**：启动时按祖先到 `cwd` 发现 `AGENTS.md`、`.agents/skills/*/SKILL.md` 与 `.rpi/skills/*/SKILL.md`（外加 `WorkspaceOptions::skill_directories`，最近目录覆盖同名技能）。Skill 元数据注入系统提示供模型按需加载，也支持通过 `Skill::load` / `Skill::expand(arguments)` 展开完整指令文本。
- `mcp::McpConnection::connect` 支持显式配置的 stdio MCP server（`2024-11-05` tools），工具以 `<server>_` 为前缀注册并共享同一执行与审批屏障。

架构与执行链路见 [整体架构](../../docs/architecture.md)。
