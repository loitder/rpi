# 长上下文治理架构设计（Long-Context Strategy）

> 本文是 [01-context-design.md](./01-context-design.md) 的配套架构设计文档，聚焦**长会话场景下的第一性原则、四层正交治理模型、自适应预算感知机制与跨操作不变量**。统一领域概念映射、10-Crate 模块边界、数据格式与代码瘦身清单见 [01-context-design.md](./01-context-design.md)，Schema v4 会话持久化规范见 [../session-management/README.md](../session-management/README.md)。

---

## 一、设计哲学与核心不变量

Coding Agent 在长会话中同时面对四个本质矛盾：**工具输出极易在单步内瞬间爆窗**、**Prompt Cache 极度惧怕改写历史前缀**、**LLM 总结必然有损且容易丢约束**、**不同模型的窗口容量横跨 32k 到 1M（相差 30 倍）**。

整个长上下文治理体系建立在 **4 条第一性原则** 之上（全仓严格使用 `Session → Run → Step → HistoryNode / Item / Artifact` 词汇，禁用二义性 `Turn`）：

1. **真相源与投影视图严格分离（不可变对话树 + 单一构建函数）**
   - 原始对话节点（`HistoryNode`）永远只追加、不删除、不覆写。
   - 一切外置卸载、旧输出清理（`ContextPruned`）、摘要折叠（`CompactionNode`），本质上都是追加非破坏性的治理元数据；每次发给模型的 `rpi_ai::Context` 与对外观测的 `SessionContextView` 都由唯一的 `build_session_context` 从同一份 `SessionState` + `ArtifactStore` 确定性构建——天然支撑 `fork`、`checkout` 与零漂移观测。
2. **可逆优先，有损最后（信息保真梯度）**
   - 将大文本外置进 `ArtifactStore` 并保留 `artifact://art_*` 回读指针是**可逆的**（模型随时可按行回读）；调用 LLM 生成摘要是**视图有损的**。
   - 系统严格按「Layer 1 入口卸载 → Layer 2 无损瘦身 → Layer 3 有损折叠 → Layer 4 溢出兜底与熔断」逐级介入，能靠可逆手段腾出空间的，绝不提前触发有损总结。
3. **与 KV-Cache 协同，而非对抗**
   - Coding Agent 输入/输出 Token 比常高达 100:1，Prompt Cache 命中率直接决定成本（~10x 价差）与首字延迟。
   - 客户端改动任意早期消息都会击穿其后整段缓存，因此治理必须**缓存感知**：日常只追加不改前缀；清理旧输出仅在「高净收益 / 缓存已过 TTL 自然变冷 / 逼近压缩硬线」时一次性批量执行；常规总结优先复用主会话热缓存前缀。
4. **保底防失忆，有界防震荡**
   - 压缩绝不把整段对话一锅端成自由文本：永远保留近期原文尾部、由代码确定性提取 `WorkingSet`，并在压后按受控预算水合窗口环境基线与子目录规范。
   - 当上下文物理上无法继续降压时，立即触发硬熔断并返回结构化区块占比诊断（`ErrorCode::ContextOverflow`），绝不陷入压缩死循环，也绝不静默丢弃用户输入。

---

## 二、四层正交治理模型全景

长上下文治理按职责拆为 **4 个正交层级**，各层只解决一类问题、互不越界：

```mermaid
flowchart TB
    L1["Layer 1 · 入口卸载（Tool Output Offloading）<br/>问题：单条超大输出或单 Step 并行多工具瞬间爆窗<br/>手段：两阶段两级预算拦截 + Artifact 外置 + read artifact:// 回读闭环"]
    L2["Layer 2 · 无损瘦身（Cache-Aware Pruning）<br/>问题：旧工具输出随 Step 数线性堆积<br/>手段：可选服务端清理 / 默认缓存感知两梯队批量折叠"]
    L3["Layer 3 · 有损折叠（Anchored Compaction）<br/>问题：有效对话净长度逼近窗口上限<br/>手段：Cache-Safe 5 节锚定增量摘要 + Split-Run 双段 + 压后受控水合"]
    L4["Layer 4 · 异常兜底与熔断（Overflow Recovery & Circuit Breaker）<br/>问题：未知窗口、估算偏差或静态块过大导致撞窗<br/>手段：两级有界降压重试（不耗 maxSteps）+ 连续无效压缩硬熔断"]

    L1 -->|"每 Step 工具返回落盘前"| L2
    L2 -->|"Step 送模前：超 65% 软线"| L3
    L3 -->|"Step 送模前：仍超 85% 硬线"| L4
    L4 -.->|"Provider 报 ContextOverflow 时兜底"| L2
```

| 层级 | 解决的本质问题 | 介入时机 | 调 LLM？ | 是否可逆？ | 对 Prompt Cache 的影响 |
| :--- | :--- | :--- | :---: | :---: | :--- |
| **Layer 1 · 入口卸载** | 挡住单条超大输出与单 `Step` 并行多工具的瞬时膨胀 | 工具返回提交 `ToolSettled` / `ToolResultNode` 前 | 否 | **可逆**（原文存 `ArtifactStore`） | 零扰动（入库前定型，后续只追加） |
| **Layer 2 · 无损瘦身** | 回收历史中已被覆盖（`Superseded`）或陈旧（`Aged`）的工具输出 | `Step` 送模前超软线（65%）或手动 `/prune` | 否 | **可逆**（动态输出保留 `artifact://` 指针） | 日常零扰动；仅在冷缓存或高收益（`>= prune_min_reclaim`）时批量清回 50% 目标线 |
| **Layer 3 · 有损折叠** | 将漫长历史收敛为结构化交接上下文 | Prune 后仍超硬线（85%）或手动 `/compact` | 是 | **视图有损**（磁盘原始 `HistoryNode` 完整保留） | 快路径复用热前缀吃满缓存；压缩后建立全新前缀缓存 |
| **Layer 4 · 兜底熔断** | 兜底未声明窗口模型超限与防压缩死循环 | 捕获 `StreamErrorKind::ContextOverflow` / 压后无效 | 按需 | 有界降级 | 保护系统可用性与推理成本上限 |

---

## 三、窗口预算与 Token 感知模型

要让四层治理精准协同，系统必须先确定两个基础事实：**「各层水位线如何随模型窗口自适应缩放？」** 与 **「每步发请求前如何准确预知当前输入 Token？」**。

### 1. 四个核心预算区间的语义

把模型总窗口与当前有效窗口对话按「最旧 → 最新」摊开，所有治理判断只围绕 **4 个直观区间** 运转：

```text
【总窗口切分】
|<--------------------------- 模型总窗口 (例如 128k) -------------------------->|
|<=============== 可用输入空间 usable_input (107k) ===============>| 12.8k |  8k  |
                                                                 ↑安全缓冲 ↑模型输出预留

【Layer 2 无损瘦身 (Prune)】
最旧 --------------------------------------------------------------------> 最新
[Step 1 read] [Step 4 bash] [Step 9 grep] ... | [Step 22 read] [Step 24 bash 报错] [当前]
|<---------- 候选区：允许清理 ---------->|<-------- 热保护区：绝不能清 -------->|
   (累计可腾出 >= 最小回收门槛才动手)          |<------- Prune 保护窗 (21.4k) ----->|

【Layer 3 有损折叠 (Compact)】
最旧 --------------------------------------------------------------------> 最新
[Step 1] [Step 2] ... [Step 28] [Step 29] | [Step 30] [Step 31] [Step 32 最新节点]
|<------- 交给模型总结成 ~2k 摘要 ------->|<------- 原文一字不动保留 ------->|
                                         |<----- 压缩尾部保留 (16.1k) ----->|
```

| 区间 / 参数 | 一句话语义 | 架构作用 |
| :--- | :--- | :--- |
| **安全缓冲** (`safety_reserve`) | 总窗口末尾预留的防撞缓冲区 | 吸收本地增量估算偏差与步内波动，防止误判水位直接撞墙报错 |
| **Prune 保护窗** (`prune_protect`) | 对话末尾近期热保护区，绝不清理 | 保护模型正在阅读的代码与刚跑出的报错，避免“刚读完就被清掉导致重复重读” |
| **最小回收门槛** (`prune_min_reclaim`) | 保护窗外累计可净腾出的最小空间门槛 | 权衡“省空间”与“重建缓存”的代价，收益足够大才一次性清透 |
| **压缩尾部保留** (`compact_keep`) | 压缩时末尾原样保留、不参与总结的原文长度 | 保留最近精确上下文（符号名、行号、报错栈），防止模型压完瞬间失忆 |

### 2. 自适应窗口公式（按比例计算 + 上下限 `clamp` 兜底）

写死固定常量在 32k 小模型上会超出整个窗口，纯百分比在 1M 大模型上又会护住过多陈旧日志稀释注意力。因此 4 个区间缺省采用 **`(窗口 × 比例).clamp(保底, 封顶)`** 自动计算（同时支持 `[context]` 配置显式覆盖）：

```text
effective_reserve = (context_window * 0.10).clamp(4_000, 20_000)
usable_input      = context_window.saturating_sub(max_output_tokens + effective_reserve)

prune_protect     = (usable_input * 0.20).clamp(8_000, 40_000)
prune_min_reclaim = (usable_input * 0.12).clamp(4_000, 20_000)
compact_keep      = (usable_input * 0.15).clamp(6_000, 24_000)
```

| 模型总窗口（输出预留 8k，32k 按 4k） | 可用输入 `usable_input` | 安全缓冲 `10% [4k..20k]` | Prune 保护窗 `20% [8k..40k]` | 最小回收门槛 `12% [4k..20k]` | 压缩尾部保留 `15% [6k..24k]` |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **32k 小模型** | `24k` | `4k` *(保底)* | `8k` *(保底)* | `4k` *(保底)* | `6k` *(保底)* |
| **128k 主力模型** | `107.2k` | `12.8k` *(按比例)* | `21.4k` *(按比例)* | `12.8k` *(按比例)* | `16.1k` *(按比例)* |
| **200k 主力模型** | `171.8k` | `20k` *(封顶)* | `34.4k` *(按比例)* | `20k` *(封顶)* | `24k` *(封顶)* |
| **1M 超大模型** | `972k` | `20k` *(封顶)* | `40k` *(封顶)* | `20k` *(封顶)* | `24k` *(封顶)* |

> **未知窗口降级（`context_window: None`）**：若自定义模型未声明 `context_window`，`usable_input` 为 `None`——主动比例水位线（Layer 2 自动 Prune / Layer 3 自动 Compact）自动关闭，入口卸载（Layer 1）、手动 `/prune` / `/compact` 与超限恢复熔断（Layer 4）全程照常生效。

### 3. 步前双源 Token 感知（`LastStepTelemetry` 实测锚点 + 本步增量估算）

单靠上步 API `usage` 慢半拍，单靠本地估算整段历史误差可达 ±15%。因此采用**上步实测锚点 + 本步增量估算**的双源模型（`BudgetSource`）：

```text
示例：
  Step 5 结束，Provider 精确回报 input_tokens = 50,000（记入 LastStepTelemetry）
  Step 5 产出 1 个 AssistantNode + 1 个 ToolResultNode -> 本地仅估算这两条新增 ≈ 1,200 tokens
  Step 6 送模前：预计输入 = 50,000 + 1,200 = 51,200 tokens（BudgetSource::ProviderAnchored）
```

- **命中实测锚点（`BudgetSource::ProviderAnchored`）**：当 `SessionState::last_step_telemetry()` 存在有效 `usage.input_tokens`，且满足 ① 本步未切换 `model_id`、② 静态 `System + Tools` 的 `prefix_hash` 未变、③ `last_step_telemetry.head_before` 仍是当前 `head` 的祖先且其后未发生新的 `ContextPruned`、`CompactionNode` 或反向 `checkout` 时，直接取「上步实测 `input_tokens` + 上步 `head_before` 之后新增节点的本地估算值」。
- **回退全量估算（`BudgetSource::Estimated`）**：上述任一锚定条件不成立时，对当前完整的 `System + Tools + Messages` 执行全量本地估算，待本步完成后由新的 `StepCompleted` 自动重新锚定。
- **确定性本地估算规则**（零外部词表依赖）：
  - UTF-8 文本：CJK/全角字符按 `1.5 字符/token`、其余 ASCII/代码字符按 `3.5 字符/token` 向上取整（非空至少 `1 token`）；
  - 外置图片（`StoredPart::Image`）：统一按 `1,600 tokens / 张` 保守计费（绝不读取或按 base64 字节长度估算）；
  - 每条消息附加 `4 tokens` 结构信封开销。

---

## 四、各层治理策略与输入输出推演

---

### Layer 1 · 入口卸载（Tool Output Offloading）

> **核心思路**：在所有工具（Builtin / Extension / MCP）返回结果落盘与进入对话树前设置两阶段统一闸口，挡住单条大输出与单 `Step` 并行多工具的瞬时膨胀；完整原文原子存入当前会话 `ArtifactStore`，模型按需通过 `read("artifact://art_*")` 分页回读。

#### 具体策略

1. **流式内存保护与二进制分流**
   - `bash` 等命令流式读取硬上限 **`16 MiB`**，达到即停止读取并标记截断，从根源杜绝子进程海量输出冲垮宿主内存；
   - 图片或二进制非文本返回直接原子写入 `ArtifactStore`，上下文中仅保留单行 `[binary output saved as artifact://<id> (media_type=..., <bytes> bytes)]` 引用。

2. **阶段 A · 单条输出截断（`ToolResultStage::Raw` 落盘前执行，上限：`32 KB` 或 `400 行`）**
   - 在工具适配出口（`ToolSettledEvent` 落盘**之前**，并在 Extension `after_tool_call` 后复核）执行单条检查，杜绝未截断的数 MB 原始输出写入 `events.jsonl`。
   - 任意单条文本超过 `32,768 字节` 或 `400 行` 时触发截断（预留 `256 字节` 写提示行，正文预算 `32,512 字节`）：
     - **保留开头（`read` / `grep` / `find` / `ls`）**：从第 1 行起正序保留完整行直至触达字节或行数上限（单行超长在 UTF-8 字符边界截断）；
     - **保留头 40% + 尾 60%（`bash`、MCP 及其他工具）**：开头最多 `160 行`（40% 字节预算），结尾最多 `240 行`（60% 字节预算），中间插入省略统计与回读指引。
   - **原文去向**：`read` 目标文件本就在工作区磁盘，**不写冗余 `Artifact`**，直接指引原路径与续读 `offset`；其余所有工具先将完整原文原子写入 `ArtifactStore`，在提示与 `ToolResultNode.artifact_id` 中记录 `art_*`。

3. **阶段 B · 单 `Step` 并行多工具聚合收口（`after_tool_batch` 汇合后执行，单步总上限：`96 KB`）**
   - 同一步（`Step`）并行调用多个工具时，各工具在 `FuturesUnordered` 中乱序完成；待整批工具全部返回后，在 `AgentHooks::after_tool_batch`（`ToolResultStage::Final` 与 `HistoryNode::ToolResult` 顺序提交前）汇总本步全部工具结果体积。
   - 若本步结果总字节超过 `98,304 字节`（`96 KB`），按**单条当前字节数从大到小**（相同大小按调用顺序），依次将超过 `4 KB` 的条目折叠为「前 `2 KB` 完整行预览 + 外置指针」（尚未落盘的非 `read` 输出先写 `ArtifactStore`，`read` 保留原文件路径），一旦本步总字节降回 `<= 96 KB`（或已无 `> 4 KB` 条目）立即停止。

4. **安全回读闭环与子目录 `AGENTS.md` 冻结发现**
   - **会话内安全回读**：`rpi-policy` 仅允许内置 `read` 工具将严格匹配 `^artifact://art_[A-Za-z0-9_-]+$` 的 URI 判定为安全只读（其他工具或非法 URI 一律 Fail-Closed）；`rpi-harness` 内置 `read` 绑定**当前会话** `ArtifactStore::read_lines` 按 1-based `offset`/`limit` 返回原文行，零跨会话越权、零宿主绝对路径暴露。
   - **子目录 `AGENTS.md` 发现**：成功 `read`/`edit`/`write` 工作区子目录文件时，沿 `cwd` 向下到目标父目录逐级扫描尚未在当前压缩周期注入过的 `AGENTS.md`，将其原文原子写入 `ArtifactStore`，以 `DiscoveredInstruction { path, sha256, artifact_id }` 记入 `ToolResultNode.discovered_instructions` 并随该工具结果附带一次。

#### Layer 1 处理结果示例

**① 非文本载荷分流**（MCP 返回 `184,320 B` `image/png` 截图 → 写入 `artifacts/art_0002.png`）：
```text
[binary output saved as artifact://art_0002 (media_type=image/png, 184,320 bytes)]
```

**② 单条截断 · 保留开头（`read` 读 1,240 行 / 46.8 KB 工作区文件，不写冗余 Artifact）**：
```text
1: use std::collections::HashMap;
2: use crate::session::state::SessionState;
... (正序保留第 1 ~ 400 行，共 15,210 B) ...
400:     pub fn head(&self) -> Option<&ItemId> {

... [truncated: showing lines 1-400 of 1,240 (15.2 KB / 46.8 KB); remaining lines 401-1240 on disk] ...
... [hint: use read(path="crates/rpi-harness/src/session/owner.rs", offset=401, limit=200) to continue] ...
```

**③ 单条截断 · 保留头 40% + 尾 60%（`bash` 跑 `cargo test` 输出 1,648 行 / 118.4 KB → 写 `art_0007.txt`）**：
```text
   Compiling rpi-harness v0.1.0 (/Users/dev/rpi/crates/rpi-harness)
   Compiling rpi-server v0.1.0 (/Users/dev/rpi/crates/rpi-server)
   ... (头 40%：保留第 1 ~ 160 行，11.4 KB) ...

... [truncated: omitted 1,248 lines (89.2 KB); full output saved as artifact://art_0007] ...
... [hint: use read(path="artifact://art_0007", offset=161, limit=200) to inspect omitted lines] ...

error[E0502]: cannot borrow `self.state` as mutable because it is also borrowed as immutable
   --> crates/rpi-harness/src/session/owner.rs:412:9
   ... (尾 60%：保留第 1,409 ~ 1,648 行，17.8 KB，完整保留末尾报错栈) ...
```
> 模型随后调用 `read(path="artifact://art_0007", offset=820, limit=80)` 时，直接读取当前会话 `art_0007.txt` 第 820–899 行，形成完整可逆闭环。

**④ 单 `Step` 并行聚合收口**（同一步并行 5 次调用，单条均 `<= 32 KB`，但整批汇合总计 `131,928 B > 98,304 B`）：

| 调用序 | 工具 | 阶段 A 后体积 | 阶段 B（`after_tool_batch` 按体积降序折叠） | 收口后 |
| :---: | :--- | :---: | :--- | :---: |
| `#1` | `grep` | `32,400 B` | 第 1 大 → 写 `art_0011`，折为前 2 KB 预览 + 指针（总计降为 `101,768 B`，仍超限） | `2,240 B` |
| `#3` | `mcp__github__list_prs` | `31,000 B` | 第 2 大 → 写 `art_0012`，折为前 2 KB 预览 + 指针（总计降为 `72,998 B <= 98,304 B`） | `2,230 B` |
| `#2` | `read(owner.rs)` | `29,800 B` | 已达标 → **停止，原样保留** | `29,800 B` |
| `#4` | `read(state.rs)` | `25,728 B` | 停止，原样保留 | `25,728 B` |
| `#5` | `ls` | `13,000 B` | 停止，原样保留 | `13,000 B` |
| **合计** | — | **`131,928 B`** *(超 96 KB)* | 仅折叠最大的前 2 条 | **`72,998 B`** *(达标)* |

被折叠条目 `#1` 落盘进 `ToolResultNode.content` 的文本：
```text
crates/rpi-harness/src/session/owner.rs:42: pub struct SessionOwner {
... (保留前 2,048 B 完整行预览) ...

... [step-budget folded: original 32,400 bytes saved as artifact://art_0011; use read(path="artifact://art_0011", offset=1, limit=200)] ...
```

**⑤ 子目录 `AGENTS.md` 首次冻结注入**（`read("crates/rpi-harness/src/session/owner.rs")` 成功时写入 `art_0003.txt` 并附带一次；同一压缩周期内再次访问该子目录附带 `0 B`）：
```xml
<nested_instructions path="crates/rpi-harness/AGENTS.md" artifact="artifact://art_0003">
修改 session owner 必须保证先 sync_data 再发事件...
</nested_instructions>
```

---

### Layer 2 · 无损瘦身（Cache-Aware Pruning）

> **核心思路**：长会话中 70%–85% 的 Token 来自历史工具输出，其中大量旧读取已被后续修改覆盖。由于改写早期消息会重建该点之后的缓存，Layer 2 严禁“每步零星删一点”，坚持**日常只追加不动前缀，满足划算门禁时一次性从 65% 软线清回 50% 目标线**（留出 15% 滞回缓冲带，让后续多步持续命中新缓存）。

Layer 2 提供 **路径 A / 路径 B 两条互斥机制**：

| 对比维度 | 路径 A · 服务端 Context Editing（可选，默认关闭） | 路径 B · 客户端缓存感知批量 Prune（默认主力） |
| :--- | :--- | :--- |
| **执行主体** | 客户端原样发送 `messages` + `context_management.edits` 声明，由 Anthropic 服务端推理前裁剪 | `rpi` 在 `Step` 送模前批量生成 `LogEvent::ContextPruned`，`build_session_context` 投影为可逆占位符 |
| **适用范围** | 仅原生 Anthropic Messages 端点（显式开启 `provider_context_editing = true` 时启用） | 全模型与全网关通用（Anthropic / OpenAI / DeepSeek / 本地模型） |
| **缓存协同方式** | 未达阈值零扰动；触发步通过 `clear_at_least` 保证单次批量回收摊薄缓存重建 | 未达门禁零扰动；靠 `prune_min_reclaim` 与冷缓存 TTL 门禁摊薄或免除缓存代价 |
| **核心取舍** | 精确分词 + 可清理带签名历史 `thinking` 块；但不感知文件覆盖关系、无本地 `artifact://` 指针 | **优先清理已被修改覆盖的旧代码读取（防旧内容误导）** + `artifact://` 可逆回读 + `checkout` 回退自动失效 |

#### 路径 A：服务端清理（仅 `provider_context_editing = true` 且目标为原生 Anthropic 端点时启用）
- 客户端不追加 `ContextPruned`，在请求顶层透传 `context_management.edits`（达到 `usable_input * 0.65` 触发、保留最近 `6` 个工具结果、单次至少清理 `prune_min_reclaim` tokens，同时仅保留最近 `2` 个 Anthropic `thinking_turns`）；启用路径 A 时跳过路径 B 自动触发。

#### 路径 B：通用客户端批量 Prune（全模型默认主力）

1. **自动触发门禁（同时满足水位与划算条件）**
   - `auto_prune = true`、模型 `context_window` 已知、且步前当前输入达到 `usable_input * 0.65` 后，还须满足以下 **3 个条件之一** 才执行：
     1. **高净收益**：候选区累计可净回收 Token `>= prune_min_reclaim`；
     2. **缓存已冷**：距 `LastStepTelemetry.completed_at` 已超过 `cache_ttl_seconds`（默认 `300s`，上游缓存已自然过期，重建零额外损失），且可净回收 `>= 2,000 tokens`；
     3. **临近压缩硬线**：当前占用已达 `usable_input * 0.80`（即将触碰 85% 有损压缩），且可净回收 `>= 2,000 tokens`。

2. **五条硬保护规则（命中任一即跳过）**
   - **规则 1 · 近期热保护区**：从 `head` 倒数累计落在 `prune_protect` 以内，或属于最近 `2` 个已完成 `Step` 的 `ToolResultNode`；
   - **规则 2 · 近期错误输出**：当前活跃 `Run` 或最近 `5` 个已完成 `Step` 内 `is_error == true` 的报错结果；
   - **规则 3 · 微小输出**：`content.len() < 500` 字节的短结果（折成占位符几乎无净收益）；
   - **规则 4 · 已剪枝节点**：已在 `SessionState::effective_prunes()` 中的节点；
   - **规则 5 · 活跃技能定义**：`target_path` 匹配 `*/SKILL.md` 的读取结果（属于持续生效的工作流规范）。

3. **两梯队优先级与 50% 滞回停止线**
   - **第一梯队 · 已过时（`PruneReason::Superseded`，最先清理）**：
     - 旧 `read` 节点，若其后存在针对同一规范化 `target_path` 的成功 `edit` / `write`，或存在覆盖相同行范围的更新 `read`；
     - 其后存在相同工具与完全一致参数的更新 `ls` / `find` / `grep` 结果。
   - **第二梯队 · 陈旧大输出（`PruneReason::Aged`，按需补清）**：其余未受保护的候选 `ToolResultNode`。
   - **扫描顺序与停止条件**：第一梯队内部按**从旧到新**依次选中，若仍高于目标线再按**从旧到新**扫描第二梯队；每选中一条即扣减其净回收 Token，**一旦预计总输入降至 `usable_input * 0.50` 立即停止**（手动 `/prune` 使用 `PruneReason::Manual`，按请求参数清理不受 65% 触发门槛限制）。

4. **无损外置与正交记账**
   - 被选中的非 `read` 节点若 `artifact_id.is_none()`，先将其完整 `content` 原子写入 `ArtifactStore` 取得 `art_*`；`read` 节点不写冗余附件。
   - 向 `SessionLog` 提交正交 `LogEvent::ContextPruned { anchor_node_id: head, trigger, targets }` 并广播 `ServerEventPayload::ContextPruned`：原始 `ToolResultNode` 一字不改；若用户后续 `checkout` 回退到 `anchor_node_id` 之前，该剪枝记录自动失效；同时重置 `ProviderAnchored` 基线以便下步重新实测锚定。

#### Layer 2 处理结果示例

**① 路径 A · 原生 Anthropic 服务端清理请求顶层片段**（200k 模型：`usable_input = 171,808`，`65%` 触发线 = `111,675`，`prune_min_reclaim = 20,000`）：
```json
"context_management": {
  "edits": [
    {
      "type": "clear_tool_uses_20250919",
      "trigger": { "type": "input_tokens", "value": 111675 },
      "keep": { "type": "tool_uses", "value": 6 },
      "clear_at_least": { "type": "input_tokens", "value": 20000 }
    },
    {
      "type": "clear_thinking_20251015",
      "keep": { "type": "thinking_turns", "value": 2 }
    }
  ]
}
```

**② 路径 B · 客户端批量 Prune 输入 → 输出推演**（128k 模型：`usable_input = 107,000`，65% 软线 = `69,550`，50% 停止线 = `53,500`，`prune_protect = 21,400`，`prune_min_reclaim = 12,840`，触发前总输入 **`74,700 tokens`**）：

| 树节点 | 工具与原始规模 | 原 Token | 判定动作 | 命中规则 | 处置后 Token | 净回收 |
| :--- | :--- | :---: | :--- | :--- | :---: | :---: |
| `itm_0003` | `read(owner.rs:1-380)` (14.8 KB) | `4,236` | **Tier 1 清理** | 已被 `itm_0014` `edit(owner.rs)` 覆盖（`Superseded`），不写 Artifact | `36` | `4,200` |
| `itm_0006` | `read(.../SKILL.md)` (10.2 KB) | `2,900` | **保护跳过** | 规则 5：`*/SKILL.md` 永不清理 | `2,900` | `0` |
| `itm_0009` | `bash(cargo test)` (29.1 KB) | `8,400` | **Tier 2 清理** | 陈旧动态输出（`Aged`），先落盘 `art_0004.txt` | `42` | `8,358` |
| `itm_0012` | `grep(SessionState)` (31.2 KB) | `9,200` | **Tier 2 清理** | 陈旧动态输出（`Aged`），落盘 `art_0005.txt`；至此降至 `52,982 <= 53,500` **停止** | `40` | `9,160` |
| `itm_0015` | `read(state.rs)` (22.0 KB) | `6,200` | **未触及** | 已达 50% 目标线提前停止，保留热缓存前缀 | `6,200` | `0` |
| `itm_0019` | `bash(cargo test)` *(isError=true, 近 5 Step)* | `4,100` | **保护跳过** | 规则 2：近期报错保护 | `4,100` | `0` |
| `itm_0021` | `read(approval.rs)` *(近 2 Step / 保护窗内)* | `5,300` | **保护跳过** | 规则 1：位于 `prune_protect` 热保护窗内 | `5,300` | `0` |

确定性结果：
1. **输入水位**：`74,700` → **`52,982 tokens`**（单次净回收 `21,718 tokens >= 12,840`）。
2. **`events.jsonl` 追加的正交剪枝事件**：
   ```json
   {"schemaVersion":4,"recordSeq":"28","timestamp":"2026-12-20T02:03:12Z","type":"context_pruned","anchorNodeId":"itm_0021","trigger":"auto","targets":[{"nodeId":"itm_0003","callId":"toolu_01","reason":"superseded","savedTokens":4200},{"nodeId":"itm_0009","callId":"toolu_05","reason":"aged","artifactId":"art_0004","savedTokens":8358},{"nodeId":"itm_0012","callId":"toolu_08","reason":"aged","artifactId":"art_0005","savedTokens":9160}]}
   ```

---

### Layer 3 · 有损折叠（Anchored Compaction）

> **核心思路**：当无损 Prune 后有效窗口仍达到 85% 硬线时，将较早历史浓缩为结构化交接摘要节点 `CompactionNode`，但**严格保留近期原文尾部**、**由代码确定性提取 `WorkingSet`**，并在压后自动水合环境基线与冻结的子目录规范，既大幅降压又杜绝“压完失忆”。

#### 具体策略

1. **触发条件**：`auto_compact = true`、模型 `context_window` 已知、本 `Run` 自动压缩熔断器未打开，且 Layer 2 评估后当前输入仍 `>= usable_input * 0.85`（或用户在 `idle` 态显式调用 `/compact`）。

2. **合法切分边界选择（严守 `SessionTree` 配对不变量，原生支持 `Split-Run`）**
   - **树拓扑硬约束**（与 `rpi-session::validate_compaction_against_effective` 严格一致）：
     - `retained_from` 必须是压缩前有效路径 `effective`（长度 `N >= 2`）上已存在的 `User` 或 `Assistant` 节点（下标 `1 <= retained_idx < N`），`summarized_through` 必须紧邻其前（`effective[retained_idx - 1]`）；
     - 切分点之前严禁存在未收齐 `ToolResult` 的悬挂 `ToolCall`（`pending_calls_in_slice(&effective[..retained_idx]).is_empty()`）；
     - 新生成的 `CompactionNode` 以压缩前 `head` 为 `parent_id` 追加到树尾。
   - **切分点优先级**：
     1. 在「`effective[retained_idx..]` 尾部累计 Token `<= compact_keep`」的候选边界中，优先选**最早的一个合法 `User` 节点**（跨 `Run` / 用户输入边界切分，`is_split_run = false`）；
     2. 若当前活跃 `Run` 自身已超过 `compact_keep`、尾部预算内不存在 `User` 节点，则在同一预算范围内选**最早的一个合法 `Assistant` 节点**，自动进入 **`Split-Run` 模式**（单个长 `Run` 中途切分，`is_split_run = true`）；
     3. 若最后一步（单个 `Assistant` + 其 `ToolResult` 批次）自身就超过 `compact_keep`，退一步取**最后一个合法切分点**（至少保留末尾完整一步原文，满足树非空保留约束）；
     4. 若有效路径不足 2 个完整边界（无合法切分点），安全放弃本次压缩，绝不破坏工具调用配对。

3. **代码确定性提取 `WorkingSet`（不依赖 LLM 记忆）**
   - 扫描被折叠区间节点并合并前序 `CompactionNode.working_set`，按最近活跃倒序去重生成 4 类清单：
     - `modified_files`（成功 `edit` / `write` 的路径，上限 `30`）；
     - `read_files`（读过但未修改的路径，上限 `30`）；
     - `active_skills`（已展开或读取过 `SKILL.md` 的技能名）；
     - `nested_instructions`（发现过的子目录 `AGENTS.md` 路径列表）。

4. **生成摘要的快 / 慢双路径**
   - **快路径（Cache-Safe 热前缀复用，常规首选）**：在非溢出恢复、未指定自定义 `retainedFromItemId`、且「当前送模输入 + `1,024` 总结指令开销 + 总结输出上限（`min(4_096, max_output_tokens)`）`<= context_window`」时启用。直接复用主会话完全相同的 `System + Tools + Messages[..retained_idx]` 前缀（保留主会话 `Tools` 声明字节不动以命中第 2 缓存断点，通过系统级禁止工具指令约束纯文本输出），直接命中 ~90% 热缓存。
   - **慢路径（独立预缩略 + 分块滚动，超窗兜底）**：快路径空间不足、模型意外尝试调工具或处于 Layer 4 溢出恢复时自动切换，在无 `Tools` 的独立请求中执行：
     1. *预缩略清洗*：剥离所有 `thinking` 块；外置图片替换为 `"[image: <media_type>]"`；超过 `4 KB` 的工具结果按头 40% + 尾 60% 压平至 `2 KB`；
     2. *分块滚动*：清洗后若仍超 `usable_input * 0.60`，沿合法边界切分为每块 `<= 50%` 的子区间，逐块增量滚动合入摘要。

5. **Factory 固定 5 节增量模板、`Split-Run` 双段与落盘前硬校验**
   - **固定 5 节模板**（若前序已有 `CompactionNode`，将新滑出窗口的历史增量合入既有 5 节，严禁抹除未完成约束）：
     `1. Goal & User Constraints` / `2. Completed Work & Key Decisions` / `3. Files & Symbols` / `4. Verified Results & Open Errors` / `5. Current Task & Next Steps`。
   - **`Split-Run` 双段提炼**：当 `is_split_run == true` 时，将被折叠区间按当前活跃 `Run` 的起始 `UserNode` 拆为「更早历史」与「当前 `Run` 前半段已执行步骤」，在 `5. Current Task & Next Steps` 中显式锚定当前活跃 `Run` 的用户原始诉求与前半段进展，杜绝历史已完成任务与当前未竟任务混淆。
   - **提交前硬校验**：总结响应必须正常结束（`StopReason::Stop`）、去除空白后正文非空、且零 `ToolCall`；任一不满足即丢弃，绝不向 `SessionLog` 提交半成品 `CompactionNode`。

6. **压后送模的 4 块固定水合顺序（Post-Compaction Rehydration）**
   1. `<compaction_checkpoint>`（5 节延续摘要 + 代码提取的 `WorkingSet`）；
   2. **该 `CompactionNode` 落盘时刻冻结的 `<environment_context>`**（刷新压缩点处的 `cwd` / 分支 / 权限 / 沙箱基线；若压缩**之后**的步骤再发生环境变更，仍通过后续 `UserNode.env_delta` 追加 `<environment_delta>`，绝不回改此基线块！）；
   3. **冻结的子目录 `AGENTS.md` 水合**：对 `WorkingSet.nested_instructions` 中的路径，从当前活跃分支祖先链的 `ToolResultNode.discovered_instructions` 反查冻结 `artifact_id` 并自 `ArtifactStore` 读取原文（按最近发现倒序填充，总水合预算上限 `4,096 tokens`，超出项仅输出 `<nested_instructions path="..." artifact="artifact://..." omitted="budget_exceeded" />` 路径索引；零宿主工作区读盘，保证离线 `GET /context` 与 `fork` 100% 字节级一致）；
   4. 原样一字不动保留的近期尾部节点序列（`retained_from..=head`）。

#### Layer 3 处理结果示例

**① `Split-Run` 切分边界选择推演**（128k 模型：`compact_keep = 16,100 tokens`，当前总输入 `92,400 tokens` 超 85% 硬线 `90,950`；当前活跃 `run_0008` 自 `itm_0024` 起已累积 `38,000 tokens > 16,100`）：
```text
压缩前有效路径（静态 System+Tools 3.2k，历史 89.2k，合计 92.4k，当前 head = itm_0043）：
[itm_0001 User] ... [itm_0024 User (run_0008 起点)] ... [itm_0037 ToolResult] | [itm_0038 Assistant] [itm_0039 ToolResult] ... [itm_0043 ToolResult]
|<---- 更早历史 (51.2k) ---->|<--------- 当前 Run 前半段 (23.2k) --------->|<------------- 原文保留尾部 (14.8k <= 16.1k) ------------->|
                                                                           ↑
                                                      切分点选在 itm_0038 前（itm_0037 已闭合前一步全部工具调用）
                                                      尾部 16.1k 内无 User 节点 -> 命中最早合法 Assistant 边界，启用 Split-Run
                                                      追加新压缩节点 itm_0044 (parentId = itm_0043, summarizedThrough = itm_0037, retainedFrom = itm_0038)
```

**② 慢路径预缩略清洗对照**：

| 原始节点内容 | 慢路径送总结模型前的缩略结果 |
| :--- | :--- |
| `AssistantBlock::Thinking` (`1,400 tokens`) | **直接剥离**（`0 tokens`） |
| `StoredPart::Image { artifact_id: "art_0001", media_type: "image/png", .. }` | `"[image: image/png]"` |
| `ToolResultNode(bash, 28,400 B)` | 头 40% + 尾 60% 压平至 `2,048 B`：前 `819 B` + `"...[26.4 KB omitted]..."` + 后 `1,229 B` |

**③ 压缩后 `build_session_context` 产出的 4 块真实消息前缀**（总输入由 `92,400` → **`19,850 tokens`**，含静态 `System + Tools` `3,200` + 以下 4 块 `16,650`）：
```text
── 块 1：<compaction_checkpoint>（1,350 tokens）──
<compaction_checkpoint summarized_through="itm_0037" retained_from="itm_0038" split_run="true">
## Continuation Summary
### 1. Goal & User Constraints
- 排查并修复 `SessionOwner` 在并发审批与取消时的锁顺序问题；严格保持 `sync_data` 先于事件广播，禁止绕过审批屏障。
### 2. Completed Work & Key Decisions
- 已确认死锁发生在 `owner.rs:408` 等待 `approval` 通道时仍持有状态借用；决定在 `await` 之前释放内部可变借用。
### 3. Files & Symbols
- `crates/rpi-harness/src/session/owner.rs` (`Session::handle_approval`, `Session::accept_fact`)
- `crates/rpi-harness/src/session/approval.rs` (`Approvals::request`)
### 4. Verified Results & Open Errors
- `cargo test -p rpi-harness`：41/42 通过，仅 `approval_cancel_race` 超时失败。
### 5. Current Task & Next Steps
- **Current Active User Request (Split-Run)**: "把 handle_approval 的借用顺序修掉并补一个并发取消回归测试，确认全套测试通过。"
- **Run Prefix Progress**: 已完成 `owner.rs` 初版修改并运行第一轮单测，正定位 `approval_cancel_race` 残留超时。
- **Next**: 调整 `handle_approval` 释放顺序后重跑回归测试。

## Working State (Auto-Tracked)
- Modified files: crates/rpi-harness/src/session/owner.rs
- Read files: crates/rpi-harness/src/session/state.rs, crates/rpi-harness/src/session/approval.rs
- Active skills: rpi-rust-style (/Users/dev/rpi/.agents/skills/rpi-rust-style/SKILL.md)
- Nested instructions: crates/rpi-harness/AGENTS.md (artifact://art_0003)
</compaction_checkpoint>

── 块 2：压缩节点时刻冻结的 <environment_context>（120 tokens）──
<environment_context>
cwd: /Users/dev/rpi
os: macOS 15.3 (arm64)
shell: /bin/zsh
permission_mode: auto
sandbox: workspace-write (seatbelt)
git_branch: fix/owner-lock-order
</environment_context>

── 块 3：自 ArtifactStore 受控水合的子目录规范（380 tokens，总上限 4,096 tokens）──
<nested_instructions path="crates/rpi-harness/AGENTS.md" artifact="artifact://art_0003">
修改 session owner 必须保证先 sync_data 再发事件...
</nested_instructions>
<nested_instructions path="crates/rpi-server/AGENTS.md" artifact="artifact://art_0009" omitted="budget_exceeded" />

── 块 4：原文保留序列（14,800 tokens：itm_0038..=itm_0043 一字不动）──
[itm_0038 Assistant] -> [itm_0039 ToolResult(approval_cancel_race 报错原文)] -> ... -> [itm_0043 ToolResult]
```

---

### Layer 4 · 溢出兜底与硬熔断（Overflow Recovery & Circuit Breaker）

> **核心思路**：当自定义模型未配置 `context_window`、本地 Token 估算偏低、或 MCP 工具 Schema 本身过大导致请求撞窗时，绝不走普通网络退避重试，也绝不进入无限压缩死循环——通过 `rpi-agent` 步内重试闭环按「**第 1 级强力 Prune → 第 2 级强制慢路径 Compact → 仍不达标立即硬熔断**」最多有界抢救 2 次。

#### 具体策略

1. **统一错误识别与步内重试衔接**
   - `rpi-ai` 将各家 Provider 的上下文超长响应（HTTP `400` / `413` 或 SSE 流内 `context_length_exceeded` / `prompt is too long` 等）统一归类为 `StreamErrorKind::ContextOverflow`。
   - `rpi-harness` 在 `AgentHooks::retry_model` 中拦截 `ContextOverflow`：不走瞬态网络退避，而是触发紧急降压后返回 `ModelRetryDecision::Retry`，进入 `PreparingStep(Retry) -> prepare_request` 重新调用 `build_session_context`（步内重试保持同一 `stepIndex`，**不消耗 `Run.max_steps` 配额，绝不重放已执行工具**）。
2. **有效降压门槛**
   - 单次抢救必须同时满足「净回收 `>= max(8_000, usable_input * 10%)`（未知窗口时取 `8,000 tokens`）」且「降压后总输入 `<= 降压前的 90%`」，才判定为有效降压并发起重试；未达门槛直接升档或熔断，绝不重发必然再次失败的请求。
3. **单 `Step` 两级有界抢救（最多 2 次，该 `Step` 推理成功后计数清零）**
   - **第 1 级 · 强力 Prune**（`ContextTrigger::OverflowRecovery`）：忽略 65% 软线与防抖门禁，将保护窗减半（`prune_protect / 2`）、尽可能清理全部可清候选节点；满足有效降压门槛则落盘 `ContextPruned` 并重试当前 `Step`，否则不发请求直接升入第 2 级。
   - **第 2 级 · 强制慢路径 Compact**（`ContextTrigger::OverflowRecovery`）：将尾部保留减半（`compact_keep / 2`），强制走**慢路径**（预缩略 + 允许 `Split-Run`）生成摘要；满足有效降压门槛则落盘 `CompactionNode` 并重试当前 `Step`，否则立即打开熔断器报错结束。
   - **2 次抢救后仍报 `ContextOverflow`**：立即熔断，终止当前 `Run`。
4. **单 `Run` 防震荡熔断器（Thrashing Circuit Breaker）**
   - 同一 `Run` 内，若自动压缩连续 `2` 次失败或无效（压后占用仍 `>= 85%` 或未降至压前的 `90%` 以下），立即打开该 `Run` 的自动压缩熔断开关，后续 `Step` 禁止自动压缩；若再撞窗直接以结构化 `ErrorCode::ContextOverflow` 结算。

#### Layer 4 处理结果示例

**① 未知窗口模型撞窗自动恢复轨迹**（本地模型未配 `context_window`，实际窗口 `32,768`，发出 `36,400 tokens` 被拒）：
```text
Step 7 尝试 1 (36,400 tokens) ──▶ Provider 返回 HTTP 400 ("maximum context length is 32768")
                               ──▶ rpi-ai 归类为 StreamErrorKind::ContextOverflow

[第 1 级 · 强力 Prune]（prune_protect 减半，trigger = overflow_recovery）
  评估结果：36,400 -> 32,200 tokens（仅可回收 4,200 < 8,000 门槛）
  判定：降压不足 ──▶ 不落盘无效请求，直接升入第 2 级

[第 2 级 · 强制慢路径 Compact]（compact_keep 减半，走慢路径 Split-Run，trigger = overflow_recovery）
  执行结果：36,400 -> 14,800 tokens（净回收 21,600，降至原体积 40.7%）
  判定：满足有效降压 ──▶ 落盘 CompactionNode -> 返回 ModelRetryDecision::Retry（发 step.retrying）

Step 7 尝试 2 (14,800 tokens) ──▶ Provider 200 OK 正常流式返回（stepIndex 仍为 7，未额外消耗 maxSteps），成功后抢救计数清零
```

**② 静态块过大无法降压时的硬熔断错误载荷（严格对齐 `rpi-protocol::ApiErrorEnvelope`）**

例如挂载过多 MCP Server 仅 `Tools` Schema 就占 `29,400 tokens`，目标模型窗口仅 `32,768`；降压后仍为 `33,100 tokens` 触发硬熔断——异步 `Run` 结算为 `RunStatus::Failed`（以下 `error` 体写入 `Run.error` 并随 `run.completed` 广播；若是同步 `POST /v1/sessions/{sessionId}/compact` 触发，则直接以 HTTP `422` 返回该 `ApiErrorEnvelope`）：

```json
{
  "error": {
    "type": "invalid_request_error",
    "code": "context_overflow",
    "message": "Context remains over model limit after overflow recovery (2 attempts); circuit breaker opened.",
    "retryable": false,
    "details": {
      "modelId": "openai/local-32k",
      "contextWindow": 32768,
      "tokensBefore": 36400,
      "tokensAfter": 33100,
      "overflowAttempts": 2,
      "circuitOpen": true,
      "breakdown": {
        "system":     { "tokens": 2150,  "ratio": 0.065 },
        "tools":      { "tokens": 29400, "ratio": 0.888 },
        "compaction": { "tokens": 920,   "ratio": 0.028 },
        "history":    { "tokens": 630,   "ratio": 0.019 }
      },
      "hint": "Tool declarations alone consume 88.8% (29,400 tokens). Disable unused MCP servers or switch to a larger-window model."
    }
  }
}
```

---

## 五、端到端生命周期推演与跨操作不变量矩阵

### 1. 一条 45 步长会话的完整演进（128k 模型：`usable_input ≈ 107k`，软线 `~70k`，目标线 `~53.5k`，硬线 `~91k`）

| 演进节点 | 真实场景 | 介入层级与确定性行为 | 系统收益 |
| :--- | :--- | :--- | :--- |
| **Step 1** | 首个 `Run` 提交 + 读取 3 个源码文件 | 冻结窗口初始 `EnvironmentSnapshot`，消息只追加 | 建立 `System + Tools` 静态前缀缓存 |
| **Step 12** | 单次 `bash` 测试输出 `118.4 KB`（`1,648 行`） | **Layer 1（阶段 A 单条上限）**：头 40% + 尾 60% 截断并写入 `art_0007` | `~35k` 压至 `~3.2k`，末尾报错栈完整，可经 `read("artifact://art_0007")` 回读 |
| **Step 15** | 单 `Step` 并行调 5 个搜索/MCP 工具共 `131.9 KB` | **Layer 1（阶段 B 单步聚合上限）**：在 `after_tool_batch` 将最大 2 条折为 2KB 预览 | 防止单步并行调用瞬间灌入 `40k+ tokens` |
| **Step 21** | 输入达 `71k`（超 65%），缓存仍热且仅可回收 `7k` | **Layer 2 门禁主动跳过** | 保护 `66k` 热缓存不被低收益清理击穿 |
| **Step 26** | 输入达 `74.7k`，多处旧 `read` 已被后续 `edit` 覆盖 | **Layer 2 批量 Prune**：清回 `53.0k`，落盘 `ContextPruned` 并推送 `context.pruned` | 一次净腾出 `21.7k`，后续多步重新稳定命中缓存 |
| **Step 39** | 单个长重构 `Run` 连续执行达 `92.4k`（超 85%） | **Layer 3**：Cache-Safe 快路径 + `Split-Run` 双段 5 节摘要 + 压后 4 块水合 | 总结请求命中 90% 缓存，水位降回 `19.8k` 且不丢当前 `Run` 诉求 |
| **Step 42** | 切换未声明窗口的本地小模型撞窗报错 | **Layer 4**：`retry_model` 两级降压恢复后步内重试（不耗 `maxSteps`） | 平滑自愈；若静态块过大无法再降则硬熔断并给出占比诊断 |

### 2. 跨操作核心不变量矩阵

| 操作 / 边界场景 | 必须守住的系统不变量 |
| :--- | :--- |
| **切换分支（`checkout`）** | `anchorNodeId` 不在新活跃路径上的 `ContextPruned` 与不在新祖先链上的 `CompactionNode` 自动失效；`ProviderAnchored` 基线自动退回 `Estimated` 重新投影 |
| **会话分叉（`fork`）** | 完整继承目标分支祖先链、窗口基线与最新 `EnvironmentSnapshot`、有效 `ContextPruned` 以及全部引用 `Artifact`（冻结环境、子目录 `AGENTS.md`、外置输出、图片），父子目录完全隔离 |
| **空闲切换模型（`PATCH` / `open`）** | 追加新 `EnvironmentSnapshot` 更新 `System + Tools` 与新模型窗口预算，但**绝不回改**当前有效窗口起点已冻结的 `<environment_context>`；重置 Token 锚点并由 `transform_messages` 重新评估历史思考块保留/剥离 |
| **在线 vs 未加载离线 `GET /context`** | 已加载（`Memory` / `Draft` / `Persisted`）与未加载休眠（`loaded: false, storage: Persisted`）均执行同一个 `build_session_context`（离线经 `FrozenEnvironment` 与冻结 `Artifact` 无锁构建），`prefixHash` 与 `breakdown` 100% 一致 |
| **中途取消（`cancel`）** | Layer 3 总结请求与手动 `/compact` 异步子任务全程响应 `CancellationToken`；取消后丢弃未完成草稿，绝不写入半成品 `CompactionNode` |
| **审批挂起（`requires_action`）** | 绝不在存在未结算 `ToolCall` 或待决 `Approval` 的中间态执行 `checkout`、`prune` 或 `compact`；治理仅在 `idle` 或步前闭合边界介入 |
| **多模态多图会话** | 图片统一外置进 `ArtifactStore` 并按固定保守桶（`1,600 tokens/张`）计量；慢路径总结前替换为媒体类型文本占位符，原图二进制永久保留在 `artifacts/` 中 |
