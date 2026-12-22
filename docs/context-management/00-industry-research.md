# 业界主流 Coding Agent 上下文组织调研 & `rpi` 现状审计

本文按**发给模型的真实请求结构（`system` / `tools` / `messages`）**，梳理业界主流 Coding Agent 如何组织上下文与治理长对话，再逐项对照审计 `rpi` 当前源码（`48db5a1` 基线）的真实缺口。

> **术语说明**：第一部分介绍外部项目时保留其上游原始命名（如 Pi 的 TypeScript 函数 `buildSessionContext` 与 `Split-Turn`、Anthropic API 字段 `thinking_turns`）；进入 `rpi` 架构审计与设计文档后，严格统一使用 `rpi` 领域模型（`Session → Run → Step → HistoryNode / Item / Artifact`、Rust 构建函数 `build_session_context`、`SessionContext` / `SessionContextView` 与 `Split-Run`，全仓禁用二义性 `Turn`）。

---

## 一、业界 4 个主流项目具体是怎么组织上下文的？

一个 LLM 请求本质上包含 3 个顶层输入槽位：`system`（系统指令）、`tools`（工具声明）、`messages`（对话消息序列）。各家的核心差异在于：**每类信息归属哪个槽位、何时允许变动、以及长对话如何降压而不破坏 KV-Cache 与任务记忆**。

### 1. Claude Code（缓存优先 + 消息内嵌 `<system-reminder>`）

Claude Code 的核心目标是**死守请求前缀不变**——Anthropic Prompt Caching 严格按前缀逐字节匹配计费（命中缓存读取成本降低约 90%），前半段改动一个字符，其后整段历史缓存全部失效。

**发给模型的真实结构：**
```text
system: [
  block 1: 固定基础提示（身份、代码规范、工具使用原则）         <-- 挂 cache_control
  block 2: 工具/环境静态说明                                  <-- 挂 cache_control
]

tools: [Read, Edit, Write, Bash, Grep, Glob, Task, MCP...]  <-- 顺序固定，挂 cache_control

messages: [
  user: [
    "<system-reminder> 当前日期、git 分支、根目录 CLAUDE.md 内容... </system-reminder>",
    "用户的第一句话"
  ],
  assistant: [ thinking, text, tool_use(Read foo.rs) ],
  user: [
    tool_result(foo.rs 的内容),
    "<system-reminder> 你刚读了 sub/foo.rs，附上 sub/CLAUDE.md </system-reminder>"
  ],
  ...
  assistant: [ text, tool_use(...) ],
  user: [ tool_result(...) ]                                <-- 历史尾部挂 cache_control
]
```

**关键做法：**
- **动态信息绝不写进 `system`**：日期、Git 状态、子目录规则、模式变更提醒全部用标签塞进 `messages` 流，`system` 与 `tools` 在会话期内恒定不变。
- **按需发现子目录规范**：启动时只预加载祖先链规则；当工具首次读/改某个子目录文件时，再将该子目录规范随该步工具结果增量附带一次。
- **两级工具输出预算 + `<persisted-output>` 可逆卸载**：不仅对单条工具输出设上限，还对**单步并行多工具总结果设聚合上限**，防止单步并行调用 10 个查询工具瞬间灌爆窗口；超限原文落盘并仅留短预览与路径指针，指引模型按需局部读取。
- **长对话四级梯度治理**：
  1. **入口卸载**：超大工具输出外置落盘；
  2. **Microcompact（零 LLM 清理）**：利用冷缓存窗口（超过缓存 TTL 后清理零额外缓存损失）批量清理旧工具结果；在原生 Anthropic API 上可选启用服务端 **Context Editing**（`clear_tool_uses_20250919` / `clear_thinking_20251015`），客户端原样传 `messages`，服务端推理前按精确分词阈值与 `clear_at_least` 批量裁剪旧工具输出与带签名历史思考块；
  3. **Cache-Safe Autocompact（复用热前缀的总结压缩）**：常规压缩直接复用主会话完全一致的 `system + tools + messages` 前缀并在末尾追加总结指令，吃到 ~90% 缓存折扣；压缩后执行 **Post-Compaction Rehydration**（自动恢复关键规范、激活 Skill 与近期活跃文件工作集，防压后失忆）；
  4. **Thrashing Protection（防震荡硬熔断）**：压缩后若连续无法有效降压或仍超限，硬熔断报错退出，杜绝死循环烧钱。

---

### 2. OpenAI Codex（`codex-rs`：静态指令 + 环境变更 Diff + 保近期用户原话）

`codex-rs` 用 Rust 实现，主打**按需增量注入运行时环境**与**基于 Token 的头尾截断**。

**发给模型的真实结构：**
```text
instructions (system):
  基础系统提示（编码行为规范、工具与安全原则）

tools: [shell, apply_patch, view_image, MCP...]   <-- 确定性顺序

messages: [
  developer: "从项目根到 cwd 拼接的 AGENTS.md 内容",
  user: "<environment_context> cwd, shell, OS, sandbox 模式, 审批策略 </environment_context>",
  user: "用户的第一句话",
  assistant: [ reasoning, function_call ],
  tool: "截断后的工具输出（超过上限时保留头+尾，中间省略）",
  ...
  // 仅当权限 / 沙箱 / 分支中途真实发生变化时，才在当前位置追加增量：
  user: "<environment_context> sandbox 已切换为 ... </environment_context>",
  ...
]
```

**关键做法：**
- **环境基线只发一次，变了才发增量**：开局冻结一次环境快照，后续未变则 0 token 零重复，既省空间又不打碎历史前缀缓存。
- **头尾保留截断（`TruncationPolicy`）**：命令日志或大响应超限时，头部标明原始规模，正文保留**开头 + 结尾**、省略中间（编译与测试报错栈通常在末尾）。
- **压缩保留近期用户原话（`build_compacted_history`）**：压缩时专门保留近期原始用户诉求并重新挂载基础环境基线，防止长工具输出把用户约束挤进模糊摘要。

---

### 3. OpenCode（分层 System + 自适应窗口预算 + 先 Prune 后 Compact）

OpenCode 在**窗口可用空间计算**和**旧工具输出批量清理**上直接务实。

**发给模型的真实结构：**
```text
system: [
  1. 模型对应的基础提示词
  2. 项目和全局 AGENTS.md + Skills 索引
  3. 环境信息
]

tools: [read, edit, write, bash, grep, glob, MCP...]

messages: [
  user / assistant / tool_result ...
  // 被 prune 过的旧 tool_result，发送时内容替换为短占位符：
  // "[Old tool result content cleared]"
]
```

**关键做法：**
- **清晰窗口预算公式**：`可用输入空间 = 模型总窗口 - 最大输出预留 - 安全缓冲`。
- **落盘并引导局部检索（`truncation.ts`）**：超限输出落盘后明确提示模型使用 `grep` 或 `read(offset, limit)` 分页查看，避免整块重读。
- **先 Prune（零 LLM）再 Compact（有损总结）**：
  - **Prune**：从末尾倒数保护近期热窗口与 `SKILL.md` 读取结果；更早的工具输出累计可回收量达到最小门槛才一次性批量替换为占位符（原始记录仍保留供 UI 查阅）。*社区实践教训（`#16285`）*：写死 `40k / 20k` 固定常量在 32k 小模型与 1M 大模型上均会失灵，必须采用「按可用窗口比例计算 + 上下限 `clamp` 兜底」。
  - **Compact**：Prune 后仍超硬线时，保留近期原文尾部，将更早历史交由模型生成结构化摘要。

---

### 4. Pi（`pi-mono`：不可变对话树 + 单一纯投影函数 + 双段摘要）

Pi 是 `rpi` 会话树模型的早期参考对象，优势在于**不可变树与单一投影管线**。

**发给模型的真实结构：**
```text
磁盘存储（不可变树，支持分叉与 checkout）：
  Entry 1 (user) -> Entry 2 (assistant) -> Entry 3 (toolResult)
                 -> Entry 4 (compaction: summary + firstKeptEntryId) -> Entry 5 ...

每次发模型前执行单一纯函数 buildSessionContext(当前活跃分支)：
  system: 基础提示 + AGENTS.md + Skills 目录
  tools:  当前注册工具
  messages: [
    (若存在 compaction) 摘要消息,
    firstKeptEntryId 到当前分支 head 的所有保留消息
  ]
```

**核心借鉴与局限：**
- **可取之处**：
  - 原始历史永不覆写删除，单一纯函数统筹构建（在 `rpi` 中演进为在线/离线同源的 `build_session_context`）；
  - 截断原语克制清晰，仅区分“保留开头（文件/搜索）”与“保留头尾（命令/通用输出）”；
  - **长任务中途双段切分**（Pi 称 `Split-Turn`，对应 `rpi` 领域模型中的 **`Split-Run`**）：单个长任务执行多步中途爆窗时，分别提炼「更早已完成任务摘要」与「当前活跃任务前半段进展摘要」再合并，并由代码确定性提取已读/已改文件列表（`WorkingSet`），避免历史背景与当前未竟任务搅浑。
- **局限**：缺少零 LLM 的 Prune 层，工具输出堆积后只能直接触发有损总结；缺少动态环境增量注入与 Cache-Safe 前缀复用总结。

---

### 5. 两条跨框架行业共识（Manus & Factory AI）

- **Manus（KV-Cache 命中率第一优先级 + 可逆外置记忆）**：Coding Agent 输入/输出 Token 比常高达 100:1，**KV-Cache 命中率直接决定推理成本（~10x 价差）与首字延迟（TTFT）**；优先将大输出可逆外置到文件系统并保留引用指针，仅在可逆瘦身不足时才启动有损 LLM 总结。
- **Factory AI（锚定增量总结，Anchored Iterative Summarization）**：真实长编码会话评测表明，自由发挥重写摘要每经历一代压缩都会丢失用户约束与文件路径；必须采用**固定必填章节模板**，每次压缩只将新滑出保留窗的历史增量合入既有章节，严禁擦除未完成约束。

---

### 4 家主流 Harness 横向对比与 `rpi` 取舍

| 维度 | Claude Code | Codex (`codex-rs`) | OpenCode | Pi (`pi-mono`) | **`rpi` 收敛方案** |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **动态环境位置** | `messages` 内 `<system-reminder>` | `messages` 内 `<environment_context>`（变化才发） | 拼进 `system` | 基本无动态环境 | **窗口起点冻结 `<environment_context>` + 变化才发 `<environment_delta>`** |
| **项目规范 (`AGENTS.md`)** | 根 + 子目录按需注入 | 根到 `cwd` 拼接 | 根到 `cwd` + 子目录按需 | 根到 `cwd` 拼进 `system` | **祖先链入静态 `SystemBlock` + 子目录首次触达冻结 `Artifact` 按需注入** |
| **大工具输出** | 两级预算（单条+单步聚合）+ 外置文件 | 头尾截断 + 规模诊断头 | 截断落盘 + 指引局部读取 | 头/尾截断落盘 | **两阶段两级预算（单条 32KB/400行 + 单步聚合 96KB）+ `ArtifactStore` + `read("artifact://...")` 闭环** |
| **零 LLM 清理（Prune）** | 冷缓存清理 + 服务端 Context Editing | 较弱 | 保护近期 + 批量替换 | 无 | **双路径：可选 Anthropic 服务端清理 / 默认缓存感知两梯队（`Superseded` 优先）批量 Prune** |
| **总结压缩（Compact）** | Cache-Safe 复用前缀 + 压后水合 + 防震荡熔断 | 服务端或本地 + 保近期用户原话 | 保近期 + 总结旧历史 | 树节点 + 双段摘要 + 自动文件集 | **Cache-Safe 快慢双路径 + Factory 5 节锚定增量 + `Split-Run` 双段 + 自动 `WorkingSet` 与受控水合** |
| **历史与观测结构** | 线性日志 | 线性项数组 | 数据库 Message + Parts | 不可变对话树 | **Schema v4 不可变 `HistoryNode` 树 + 正交 `ContextPruned` + 在线/离线单一 `build_session_context` 同源观测** |

---

## 二、`rpi` 现状源码审计（`rpi-session` v4 落地后的 6 处真实缺口）

`crates/rpi-session`（Schema v4 单会话目录、`ArtifactStore`、4 变体 `HistoryNode`、15 种 `LogEvent`、以及控制面 `/artifacts` 端点）已在 `48db5a1` 落地，持久化数据结构基本就绪。但逐行核对当前工作区源码，上下文构建、治理执行与控制面观测链路仍存在 **6 处明确短板与真实 Bug**：

1. **`rpi-ai` 缺少分段 System、缓存提示与溢出错误分类，且 Anthropic 用量累加存在隐藏 Bug**：
   - [`crates/rpi-ai/src/context.rs`](../../crates/rpi-ai/src/context.rs) 仍是扁平 `system_prompt: Option<String>`，无 Anthropic `cache_control`、OpenAI `prompt_cache_key` 或工具 JSON Schema 确定性键序；[`crates/rpi-ai/src/model.rs`](../../crates/rpi-ai/src/model.rs) 窗口字段仍为 `Option<u32>`（与协议层 `Option<u64>` 位宽不一）；[`crates/rpi-ai/src/transform/mod.rs`](../../crates/rpi-ai/src/transform/mod.rs) 静默剥离历史思考块且无报告输出；[`crates/rpi-ai/src/error.rs`](../../crates/rpi-ai/src/error.rs) 缺少 `StreamErrorKind::ContextOverflow`。
   - [`crates/rpi-ai/src/api/anthropic.rs`](../../crates/rpi-ai/src/api/anthropic.rs)（第 150 行）计算 `usage.input_tokens` 时要求 `ordinary_input`、`cache_read_tokens`、`cache_write_tokens` 三者同时为 `Some` 才求和，在未开启缓存或兼容网关省略缓存字段时直接退化为 `None`，导致步前 Provider Token 实测锚点失效。
2. **`system_prompt` 裸字符串一锅炖、混入动态路径与过时文案，且环境快照/增量未接线**：
   - [`crates/rpi-harness/src/prompt.rs`](../../crates/rpi-harness/src/prompt.rs) 把基础提示（内插了会话 `cwd` 且仍硬编码过时的 `"cwd is not a sandbox"`）、`AGENTS.md` 与 Skills 目录全拼成一个裸 `String`；
   - `SessionOwner` 尚未写入 `LogEvent::EnvironmentSnapshot`、`UserNode.env_delta` 或 `ToolResultNode.discovered_instructions`，[`crates/rpi-harness/src/projection.rs`](../../crates/rpi-harness/src/projection.rs) 也未投影 `<environment_context>` / `<environment_delta>` / `<nested_instructions>` 与 `CompactionNode.working_set`。
3. **工具输出截断遗漏 MCP / Extension、散落 `/tmp`、写盘时序早于截断，且模型缺少 `Artifact` 回读闭环**：
   - [`crates/rpi-harness/src/tools/output.rs`](../../crates/rpi-harness/src/tools/output.rs) 仅覆盖内置工具且将截断文件写入 `/tmp/rpi-output-*`；[`crates/rpi-harness/src/mcp/mod.rs`](../../crates/rpi-harness/src/mcp/mod.rs) 与 Extension 工具返回大文本直接灌入上下文，且无单步并行聚合上限；
   - [`crates/rpi-agent/src/loop.rs`](../../crates/rpi-agent/src/loop.rs) 在 `after_tool_call` 之前先提交 `ToolResultStage::Raw`（触发 `SessionOwner` 落盘 `ToolSettledEvent`），且单工具 `after_tool_call` 在 `FuturesUnordered` 中乱序并发执行，无法直接对同一步全部并行工具按体积排序做聚合折叠；
   - `ArtifactStore` 目前仅有面向前端的 HTTP 读取端点，内置 `read` 工具与 `rpi-policy` 尚未支持 `artifact://art_*` 会话内安全只读回读。
4. **压缩机制停留在旧 JSON 字节模型，缺少 Prune 层且不支持 `Split-Run`**：
   - [`crates/rpi-harness/src/compaction.rs`](../../crates/rpi-harness/src/compaction.rs)、[`crates/rpi-harness/src/policy.rs`](../../crates/rpi-harness/src/policy.rs) 与 [`crates/rpi-config/src/host.rs`](../../crates/rpi-config/src/host.rs) 仍依赖旧字节字段 `context_budget` 判断预算（忽略 `system`、`tools`、外置图片与模型真实窗口容量），无 Prune 层，切分边界不支持长 `Run` 中途 `Split-Run`，且直接把未缩略的原始历史发给总结模型，极易触发总结请求自身超限。
5. **Schema v4 治理槽位未真实回填，且 `head_before` 取值时机晚了一步**：
   - [`crates/rpi-harness/src/session/owner.rs`](../../crates/rpi-harness/src/session/owner.rs) 提交 `ToolResultNode` 时仍硬编码 `truncated: false, original_bytes: None, original_lines: None, target_path: None, discovered_instructions: Vec::new()`；
   - `commit_step_completed` 在步骤**结束后**才读取 `self.state().tree().head()` 填入 `head_before`（实际记成了步后 `head`），且 `context: Option<StepContextSummary>` 恒为 `None`。
6. **控制面缺少同源上下文接口，跨 Crate 枚举归属待收口，前端被迫用正则猜 Token**：
   - 后端尚无 `GET /v1/sessions/{sessionId}/context`、`POST /v1/sessions/{sessionId}/prune` 与 `context.pruned` 事件；`BudgetSource` 与 `PruneReason` 目前定义在 `rpi-session` 而非共享协议层 `rpi-protocol`；
   - [`apps/rpi-desktop/ui/src/analytics/contextMetrics.ts`](../../apps/rpi-desktop/ui/src/analytics/contextMetrics.ts)（1,400+ 行）被迫在前端自行用正则估算 CJK/ASCII Token 并猜测提示词体积，与真实送模请求存在双轨漂移。
