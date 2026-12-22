# 上下文引擎核心代码设计、零兼容重构与瘦身规范

> 本文是 [01-context-design.md](./01-context-design.md)（领域契约与线格式）与 [02-long-context-strategy.md](./02-long-context-strategy.md)（四层治理策略与预算公式）的配套**代码架构与重构实施规范**。本文直接面向源码落地，给出跨 10 Crates + 双前端的**精确模块布局、Rust 核心类型与接口签名、关键执行时序修正、历史包袱彻底拆除方案，以及四阶段可执行重构计划**。

---

## 一、代码重构准则与全仓瘦身总账

本项目处于主动演进期，**不考虑任何历史兼容性问题**。所有代码设计与重构严格执行 [`AGENTS.md`](../../AGENTS.md) 与 [`rpi-rust-style`](../../.agents/skills/rpi-rust-style/SKILL.md) 的 5 条极简铁律：

1. **直接替换、零兼容残留**：严禁保留 `#[deprecated]`、`#[serde(alias = "...")]`、新旧双字段、新旧双函数或过渡垫片；旧字节预算模型、裸 `system_prompt: Option<String>` 与 `"rpi.input"` 偷渡信封一次性彻底拔除。
2. **克制扁平、拒绝透传空壳**：`rpi-harness` 上下文子系统收敛为 `src/context/{mod,build,budget,govern}.rs` **仅 4 个高内聚文件**，不拆碎片子目录，不造无二义实现的抽象 Trait。
3. **单一职责单点收口**：
   - 上下文拼装、步级摘要与在线/离线观测单点收口至 `rpi_harness::context::build_session_context`；
   - 工具 `call_id` 跨步去重与字符集合法化单点收口至 `rpi_ai::transform_messages`；
   - 全工具（Builtin / Extension / MCP）输出截断、单步并行聚合折叠与 `ArtifactStore` 落盘单点收口至 `context::govern` 两阶段出口。
4. **配置统一 `*Options`、错误集中 `src/error.rs`**：运行时组件仅接收注入的 `ContextOptions`（仅 `rpi-config` 读写 TOML）；新增错误变体集中放入所属 crate 的 `src/error.rs`。
5. **Owner 事件循环零长耗时阻塞**：自动压缩与手动 `/compact` 的 LLM 总结请求均在独立异步任务中执行并绑定 `CancellationToken`，绝不阻塞 `SessionOwner` 的状态查询、取消与事件分发。

### 全仓瘦身与重构文件级总账

| Crate / App | 直接删除的文件 / 历史包袱 | 重构或新增的核心模块 | 净瘦身收益 |
| :--- | :--- | :--- | :--- |
| **`rpi-protocol`** | `CreateSessionRequest.{context_budget, auto_compact}` | 新增 `src/context.rs`（`SessionContextView`、`BudgetSource`、`PruneReason`、`ToolOriginKind`、`PruneSession*`）；补 `ErrorCode::ContextOverflow` 与 `ServerEventPayload::ContextPruned` | 消灭跨层重复枚举，守住前端零 `rpi-session` 依赖红线 |
| **`rpi-ai`** | `Context.system_prompt: Option<String>`；`Model` 的 `u32` 窗口位宽；静默黑盒思考块剥离 | `Context { system: Vec<SystemBlock>, messages, tools, cache: CacheHints }`；单一 `transform_messages` 返回 `TransformedMessages`（含跨步 `call_id` 去重）；修 `anthropic.rs` `input_tokens` 退化 `None` Bug；增 `StreamErrorKind::ContextOverflow` | 单一幂等转换入口，彻底接管 ID 去重与 Schema 确定性规范化 |
| **`rpi-session`** | 私有重复 `BudgetSource` / `PruneReason`；`last_step_usage: Option<(ItemId, Usage)>`；单值 `latest_env` 覆盖基线隐患 | `DiscoveredInstruction.artifact_id`；`ModelWindowSnapshot.context_window: Option<u64>`；`SessionState` 维护 `(Sequence, EnvironmentSnapshot)` 列表（精确区分 `window_baseline_env` 与 `latest_env`）及 `LastStepTelemetry` | 零 `tokio`/`rpi-ai` 依赖下实现 `fork`、`checkout` 与离线 `GET /context` 100% 自包含 |
| **`rpi-policy`** | — | `DefaultActionNormalizer` 仅对 `read` 放行合法 `^artifact://art_[A-Za-z0-9_-]+$` 为会话内安全只读（其余工具或畸形 URI 一律 Fail-Closed） | ~25 行纯内存校验打通 `read("artifact://...")` 零弹窗安全闭环 |
| **`rpi-config`** | `DefaultsConfig`、`SessionDefaultsLayer`、`ResolvedSessionDefaults` 的 `context_budget` / `auto_compact` | `HostConfigFile` & `ProjectConfigFile` 新增 `[context]`（`ContextSectionConfig` → `ResolvedContextConfig`，含比例区间与 `16 MiB` 硬上界校验） | 彻底告别字节预算配置，四层合并逻辑清晰单一 |
| **`rpi-agent`** | `AgentContext` / `AgentOptions` 的裸 `system_prompt: Option<String>`；`drain_tools` 乱序提前提交 `Final` | `AgentContext` 持有 `Vec<SystemBlock>` + `CacheHints`；`AgentHooks::after_tool_batch` 在整批工具汇合后、`ToolResultStage::Final` 顺序提交前执行 | 零策略耦合支持单步并行多工具按体积降序折叠 |
| **`rpi-harness`** | **整文件删除 4 个模块**：`prompt.rs` (61L)、`projection.rs` (199L)、`compaction.rs` (199L)、`tools/output.rs` (167L)；**彻底拆除** `session/input.rs` 的 `"rpi.input"` 信封与全仓 `plain_*` 剥壳函数、`policy.rs::unique_history_ids`、7 个内置工具的 `max_output_bytes` 字段、`execution.rs` 的 `ContextSnapshot` / `CompactionCandidate` / `model_messages_bytes`、`tempfile` 正式依赖 | 新建 `src/context/{mod,build,budget,govern}.rs`；`ReadTool` 原生支持 `artifact://art_*` 分页回读；`ActiveRun` 使用轻量 `RunInputTracker` 关联输入；`SessionOwner` 步前冻结 `head_before` + `StepContextSummary`，手动 `/compact` 异步非阻塞化 | 拔除 v3 时代全部妥协补丁，调用链从 5 次跨通道往返压缩为 1 次步前准备 |
| **`rpi-server` / `rpi-client`** | `ServerConfig.{default_context_budget, default_auto_compact}` | `ServerConfig.default_context: ContextOptions`；在线/离线同源 `GET /context` 与 `POST /prune`；`LocalClient` / `HttpClient` 对称方法 | 在线活体与离线休眠会话共享同一构建函数，双传输 100% 等价 |
| **`apps/rpi-cli` / `apps/rpi-desktop`** | `apps/rpi-cli/src/command.rs` 全部 `#[allow(dead_code)]` 死字段；`apps/rpi-desktop/ui/src/analytics/contextMetrics.ts`（1,418 行）中的正则 Token 估算与提示词体积猜测 | CLI TUI 新增 `/context`、`/prune [tokens]`，升级 `/compact [--keep <item>] [instructions]` 自动总结；Desktop 直接消费 `SessionContextView` | 前端单文件预计净删 **~1,100 行** 双轨估算代码，彻底消灭前后端统计漂移 |

---

## 二、底层协议、推理与存储底座设计（Phase 1）

### 2.1 `crates/rpi-protocol`：新增 `src/context.rs` 与共享枚举上移

为避免 `src/api.rs` 膨胀失控，新建 `crates/rpi-protocol/src/context.rs` 并由 `lib.rs` 统一重导出。

> **序列化细节注意**：现有 `ToolOrigin` 使用 `#[serde(tag = "kind")]`（序列化为对象 `{"kind":"builtin"}`）。为保持 `SessionContextView` 中工具分组与节点视图的扁平清爽（`"origin": "builtin"`），在协议层定义扁平分类枚举 `ToolOriginKind`，并提供 `ToolOrigin::origin_kind(&self) -> ToolOriginKind` 确定性映射（自带 `Ord` 顺序：`Builtin < Extension < Mcp < Dynamic`）。

```rust
// crates/rpi-protocol/src/context.rs
use crate::{ArtifactId, InputDelivery, ItemId, Sequence, SessionId, ToolOrigin, TreeNodeKind};
use serde::{Deserialize, Serialize};

/// 步前输入 Token 计量来源（供 `rpi-session` 与对外 API 共用，消除重复定义）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BudgetSource {
    /// 以上一步 Provider 实测 `input_tokens` 为锚点，仅对本步新增节点做本地增量估算。
    ProviderAnchored,
    /// 对完整 `System + Tools + Messages` 执行纯本地确定性估算（首步或切模型/切分支/剪枝/压缩后）。
    Estimated,
}

/// 旧工具输出被 Prune 折叠的原因分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PruneReason {
    /// 同一路径已被后续 `edit` / `write` 或覆盖同范围的更新 `read` 取代。
    Superseded,
    /// 滑出近期热保护窗的陈旧大体积输出。
    Aged,
    /// 用户显式调用 `POST /prune` 或 `/prune` 手动清理。
    Manual,
}

/// 扁平化的工具来源分类（用于确定性排序与 `SessionContextView` 紧凑序列化）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolOriginKind {
    Builtin,
    Extension,
    Mcp,
    Dynamic,
}

impl ToolOrigin {
    #[must_use]
    pub const fn origin_kind(&self) -> ToolOriginKind {
        match self {
            Self::Builtin => ToolOriginKind::Builtin,
            Self::Extension { .. } => ToolOriginKind::Extension,
            Self::Mcp { .. } => ToolOriginKind::Mcp,
            Self::Dynamic => ToolOriginKind::Dynamic,
        }
    }
}

/// `GET /v1/sessions/{sessionId}/context` 返回的同源上下文观测视图。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionContextView {
    pub session_id: SessionId,
    pub loaded: bool,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_item_id: Option<ItemId>,
    pub record_seq: Sequence,
    pub prefix_hash: String,
    pub budget: ContextBudgetView,
    pub breakdown: ContextBreakdownView,
    pub system: Vec<SystemBlockView>,
    pub tools: ContextToolsView,
    pub nodes: Vec<ContextNodeView>,
}

/// 窗口容量、水位阈值与上一步缓存命中统计（未知窗口模型时容量与水位字段均为 `None`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextBudgetView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_reserve_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_input_tokens: Option<u64>,
    pub current_input_tokens: u64,
    pub source: BudgetSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_at_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_step_cache: Option<StepCacheStatsView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct StepCacheStatsView {
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub hit_rate: f64,
}

/// 12 细项 Token 分布，满足与 `StepCompletedEvent.context.breakdown` 的严格恒等聚合。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdownView {
    pub system_base: u64,
    pub instructions: u64,
    pub skills_catalog: u64,
    pub tools_builtin: u64,
    pub tools_extension: u64,
    pub tools_mcp: u64,
    pub compaction_summary: u64,
    pub runtime_context: u64,
    pub user_messages: u64,
    pub assistant_text: u64,
    pub assistant_thinking: u64,
    pub tool_results: u64,
}

impl ContextBreakdownView {
    #[must_use]
    pub const fn system_total(&self) -> u64 {
        self.system_base + self.instructions + self.skills_catalog
    }
    #[must_use]
    pub const fn tools_total(&self) -> u64 {
        self.tools_builtin + self.tools_extension + self.tools_mcp
    }
    #[must_use]
    pub const fn history_total(&self) -> u64 {
        self.compaction_summary
            + self.runtime_context
            + self.user_messages
            + self.assistant_text
            + self.assistant_thinking
            + self.tool_results
    }
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.system_total() + self.tools_total() + self.history_total()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SystemBlockKind {
    Base,
    AgentsMd,
    SkillsCatalog,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SystemBlockView {
    pub kind: SystemBlockKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    pub tokens: u64,
    pub bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_breakpoint: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextToolsView {
    pub total_count: usize,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_breakpoint: bool,
    pub groups: Vec<ContextToolGroupView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextToolGroupView {
    pub origin: ToolOriginKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    pub count: usize,
    pub tokens: u64,
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextNodeStatus {
    Full,
    Truncated,
    Pruned,
    Compacted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ThinkingStatus {
    None,
    Retained,
    Stripped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextNodeView {
    pub item_id: ItemId,
    pub node_kind: TreeNodeKind,
    pub status: ContextNodeStatus,
    pub tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<InputDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_status: Option<ThinkingStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ToolOriginKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_reason: Option<PruneReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_lines: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
}

/// `POST /v1/sessions/{sessionId}/prune` 请求体。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PruneSessionRequest {
    /// 可选覆盖近期保护窗口 Token 数（缺省使用当前模型自适应 `prune_protect`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_recent_tokens: Option<u64>,
}

/// `POST /v1/sessions/{sessionId}/prune` 响应体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PruneSessionResponse {
    pub pruned_count: usize,
    pub saved_tokens: u64,
    pub record_seq: Sequence,
}
```

同时在 `rpi-protocol` 完成 3 处外科手术：
- **`src/api.rs`**：直接删除 `CreateSessionRequest` 中的 `context_budget` 与 `auto_compact`；`ModelOptionsPatch.max_tokens` 升级为 `Option<u64>`（统一全仓 Token 位宽）。
- **`src/error.rs`**：`ErrorCode` 新增 `ContextOverflow`（`"context_overflow"`，`ErrorType::InvalidRequestError`，`default_retryable: false`，`default_http_status: 422`）。
- **`src/event.rs`**：`ServerEventPayload` 新增第 17 种事件：
  ```rust
  #[serde(rename = "context.pruned", rename_all = "camelCase")]
  ContextPruned {
      anchor_item_id: ItemId,
      trigger: crate::ContextTrigger,
      pruned_count: usize,
      saved_tokens: u64,
  },
  ```

---

### 2.2 `crates/rpi-ai`：分段 `SystemBlock`、缓存提示、跨步 ID 去重与 Bug 修复

#### 1. `src/context.rs`：直接替换裸 `system_prompt` 并内置 Schema 递归规范化

```rust
// crates/rpi-ai/src/context.rs
use crate::message::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 结构化静态系统提示分段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemBlock {
    pub text: String,
    /// Anthropic 适配器在该块上附加 `"cache_control": {"type": "ephemeral"}`。
    #[serde(default)]
    pub cache_breakpoint: bool,
}

impl SystemBlock {
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), cache_breakpoint: false }
    }

    #[must_use]
    pub fn with_cache_breakpoint(mut self, enabled: bool) -> Self {
        self.cache_breakpoint = enabled;
        self
    }
}

/// 原生 Anthropic 服务端 Context Editing 可选声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnthropicContextEditing {
    pub trigger_input_tokens: u64,
    pub keep_tool_uses: u32,
    pub clear_at_least_tokens: u64,
    pub keep_thinking_turns: u32,
}

/// 跨协议 Prompt Caching 与服务端裁剪提示（适配器按能力择优消费，不支持的字段静默忽略）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHints {
    /// 是否启用工具表末尾与历史尾部的显式缓存断点（Anthropic 3 断点策略）。
    pub cache_breakpoints: bool,
    /// OpenAI Chat / 兼容网关的稳定会话级路由键（如 `"rpi:ses_01J..."`）。
    pub prompt_cache_key: Option<String>,
    /// 可选原生 Anthropic 服务端 Context Editing 参数。
    pub anthropic_context_editing: Option<AnthropicContextEditing>,
}

/// 单次推理请求的完整无状态输入（零历史残留，直接移除旧 `system_prompt: Option<String>`）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    pub system: Vec<SystemBlock>,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    #[serde(default)]
    pub cache: CacheHints,
}

/// 递归将任意 JSON Schema 对象键按字典序重排（`serde_json::Map` 在无 `preserve_order` 时为 `BTreeMap`，
/// 但显式递归重建可确保无论上游 `schemars` 或 MCP JSON 如何构造，序列化字节 100% 稳定）。
#[must_use]
pub fn canonicalize_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = Vec::with_capacity(map.len());
            for (k, v) in map {
                sorted.push((k.clone(), canonicalize_json_value(v)));
            }
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json_value).collect()),
        other => other.clone(),
    }
}
```

#### 2. `src/transform/mod.rs`：单一幂等 `transform_messages` 内聚跨步 `call_id` 去重

**源码隐患消除**：现有 `transform_messages` 对跨步重复 `call.id` 直接报错（`!ids.insert(...)`），迫使 `rpi-harness/src/policy.rs` 额外维护了一套重复的 `unique_history_ids`（因为部分兼容网关跨步复用 `"call_0"`）。重构后将**单步内唯一性校验 + 跨步冲突确定性重命名 + 非法字符重映射 + 思考块回放报告**合并进单一函数：

```rust
// crates/rpi-ai/src/transform/mod.rs
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransformReport {
    /// 保留回放的思考块数量（同源 Anthropic）。
    pub thinking_retained_count: usize,
    /// 因跨模型或非 Anthropic 协议而被剥离的思考块数量。
    pub thinking_stripped_count: usize,
    /// 因跨步 ID 冲突或字符集不兼容而被重映射的 `tool_call_id` 数量。
    pub remapped_call_ids: usize,
    /// 剥离思考块后因内容为空而被整体省略的助手消息数量。
    pub dropped_empty_assistants: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransformedMessages {
    pub messages: Vec<Message>,
    pub report: TransformReport,
}

pub fn transform_messages(
    messages: &[Message],
    target: &ResolvedModel,
) -> Result<TransformedMessages, RequestError>
```
- **配对与去重算法（单遍按步分组）**：
  1. **同一步（同一条 `Message::Assistant`）内**出现空 `call.id`、空 `call.name` 或重复 `call.id` → 严格返回 `Err(RequestError::ToolHistory(...))`；
  2. 该步后续紧跟的 `Message::ToolResult` 按该步 `pending` 映射精确配对（缺结果、孤儿结果、同步重复结果一律报错）；
  3. **跨步**遇到先前步骤已使用过的 `call.id`，或 `!valid_id(&call.id, target.model.api)` → 由 `target_id(& format!("{step_idx}:{raw_id}"), &mut used_ids)` 生成全局唯一且符合目标协议字符集的替换 ID，同步改写该步 `ToolCall.id` 与配对 `ToolResult.tool_call_id`，并递增 `report.remapped_call_ids`；
  4. 借此**直接删除 `rpi-harness/src/policy.rs::unique_history_ids`**，保证全仓只有一处 ID 规范化逻辑。

#### 3. 适配器升级与 Bug 修复（`anthropic.rs` / `openai_chat.rs` / `error.rs`）

- **`anthropic.rs` 编码与 `input_tokens` 累加修复**：
  - `system`：过滤空文本块后编码为 `[{"type":"text","text":..., "cache_control"?: {"type":"ephemeral"}}]`；
  - `tools`：若 `request.context.cache.cache_breakpoints` 为 `true` 且工具非空，在**最后一个工具声明**上挂 `"cache_control": {"type": "ephemeral"}`（断点 2）；
  - `messages`：若 `cache_breakpoints` 为 `true` 且转换后 `messages` 非空，在**最后一条消息的最后一个非 `thinking`/`redacted_thinking` 内容块**上挂 `"cache_control": {"type": "ephemeral"}`（断点 3）；
  - `context_management`：当 `cache.anthropic_context_editing` 为 `Some(cfg)` 时，按规范编码 `clear_tool_uses_20250919` 与 `clear_thinking_20251015`；
  - **修复第 150 行 `usage.input_tokens` Bug**：
    ```rust
    // 修复前要求 ordinary_input / cache_read / cache_write 三者同时为 Some 才相加，
    // 导致未命中缓存或兼容网关省略 cache_* 字段时 input_tokens 直接退化为 None！
    // 修复后：只要上游返回了基础 input_tokens，即精确累加已知的缓存读/写分量：
    self.usage.input_tokens = match self.ordinary_input {
        Some(input) => Some(
            input
                .checked_add(self.usage.cache_read_tokens.unwrap_or(0))
                .and_then(|n| n.checked_add(self.usage.cache_write_tokens.unwrap_or(0)))
                .ok_or_else(protocol)?,
        ),
        None => None,
    };
    ```
- **`openai_chat.rs` 编码**：
  - 将非空 `request.context.system` 各段按 `"\n\n"` 拼接为首条 `system`（或 `developer`）消息；
  - 当 `request.context.cache.prompt_cache_key` 为 `Some(key)` 时，在请求 JSON 顶层写入 `"prompt_cache_key": key`。
- **`error.rs` & `transport.rs` 超窗错误统一识别**：
  - `StreamErrorKind` 新增 `ContextOverflow`；
  - 在 HTTP 非 2xx 响应体与 SSE 流内 `"error"` 事件解析处通过纯函数 `classify_provider_error(status: Option<u16>, body: &str) -> StreamErrorKind` 统一识别：
    - HTTP `413`；
    - 错误码精确命中 `"context_length_exceeded"` / `"prompt_too_long"`；
    - 或 HTTP `400` 且错误消息大小写不敏感匹配 `"prompt is too long"` / `"maximum context length"` / `"context_window_exceeded"` / `"input tokens exceed"` / `"too many tokens"`（同时排除 `"rate_limit"` / `"tpm"` 限流文案，严防将 TPM 速率限制误判为上下文爆窗！）。

---

### 2.3 `crates/rpi-session`：纯同步底座 3 处精准补强

保持 `crates/rpi-session/Cargo.toml` 零 `tokio` / 零 `rpi-ai` 依赖不变，仅做 3 处干净替换：

1. **复用协议层枚举 & 子目录规范附件纳入引用集**：
   - `record.rs` 删除本地 `BudgetSource` 与 `PruneReason`，直接 `pub use rpi_protocol::{BudgetSource, PruneReason};`；
   - `ModelWindowSnapshot` 改为 `{ pub id: String, pub context_window: Option<u64>, pub max_output_tokens: Option<u64> }`；
   - `node.rs` 的 `DiscoveredInstruction` 增加 `pub artifact_id: ArtifactId`，并在 `HistoryNode::referenced_artifacts()` 的 `NodeKind::ToolResult` 分支中遍历 `result.discovered_instructions` 收集全部 `artifact_id`（`fork` 与 `gc` 自动保护子目录 `AGENTS.md` 快照不丢失）。
2. **`SessionState` 窗口基线环境快照与步级遥测替换**：
   ```rust
   // crates/rpi-session/src/state.rs
   /// 替换旧的 `last_step_usage: Option<(ItemId, Usage)>`，提供双源 Token 锚定所需的完整不可变事实。
   #[derive(Debug, Clone, PartialEq, Eq)]
   pub struct LastStepTelemetry {
       /// 该步送模前的活跃分支 `head`（`None` 表示空树首步）。
       pub head_before: Option<ItemId>,
       /// 执行该步的模型配置 ID。
       pub model_id: String,
       /// Provider 回报的权威 Token 用量（含缓存读写）。
       pub usage: Usage,
       /// 步骤完成时间戳（用于 Layer 2 冷缓存 TTL 判定）。
       pub completed_at: Timestamp,
       /// 该步送模前记录的上下文摘要（含 `prefix_hash`）。
       pub context: Option<StepContextSummary>,
       /// 该 `StepCompleted` 记录的持久化序号。
       pub record_seq: Sequence,
   }
   ```
   - **窗口基线环境快照机制（零 Schema 膨胀、天然兼容多分支 `checkout`）**：
     - `SessionState` 将 `latest_env: Option<EnvironmentSnapshot>` 升级为 `env_snapshots: Vec<(Sequence, EnvironmentSnapshot)>`，并在插入 `HistoryNode` 与 `ContextPruned` 时记录 `node_seq: BTreeMap<ItemId, Sequence>` 与 `prune_seqs: Vec<(Sequence, ItemId)>`。
     - `state.latest_env() -> Option<&EnvironmentSnapshot>`：返回 `env_snapshots.last()`（代表当前最新绑定模型窗口与 `System + Tools`）。
     - `state.window_baseline_env() -> Option<&EnvironmentSnapshot>`：
       - 若当前活跃分支无有效 `CompactionNode`，返回 `env_snapshots.first()`（**会话开局首个快照**，后续切模型或重开会话绝不回改历史首条 `<environment_context>`！）；
       - 若当前活跃分支存在最新有效 `CompactionNode`（设其落盘序号为 `comp_seq`），返回满足 `seq <= comp_seq` 的最后一个 `EnvironmentSnapshot`（回退 `first()`）。即使跨多个带不同压缩点的分支反复 `checkout`，也能 O(log N) 确定性还原该分支压缩时刻的基线环境！
     - `resolve_fork_snapshot`：同时提取目标分支的 `baseline_env` 与 `latest_env`（若相同则只写一条），将两者的 `snapshot_artifact_id` 一并加入 `referenced_artifacts`。

---

## 三、策略归一化、配置收敛与循环批次钩子（Phase 2）

### 3.1 `crates/rpi-policy`：会话内 `artifact://` 安全只读归一化

保持 `rpi-policy` 零 `rpi-protocol` / 零 `rpi-session` 依赖，在 `crates/rpi-policy/src/normalizer/mod.rs` 顶部增加 15 行严格校验函数：

```rust
// crates/rpi-policy/src/normalizer/mod.rs
/// 严格匹配 `^artifact://art_[A-Za-z0-9_-]+$`（禁止路径分隔符、`..`、查询串或空后缀）。
#[must_use]
pub fn is_valid_artifact_uri(raw: &str) -> bool {
    let Some(suffix) = raw.strip_prefix("artifact://art_") else {
        return false;
    };
    !suffix.is_empty()
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
```
在 `DefaultActionNormalizer::normalize` 中，**在普通文件系统路径归一化之前**优先拦截 `artifact://` 前缀：
- 当 `raw_path.starts_with("artifact://")` 时：
  - **仅当** `matches!(canonical_name.as_str(), "read" | "file_read") && is_valid_artifact_uri(&raw_path)`：返回 `ToolAction::FileRead { raw_path, canonical_path: PathBuf::from(&raw_path), in_workspace: true, is_sensitive: false, resolved: true }`（在 `read_only` / `auto` / `full_access` 三档下均作为工作区内安全只读零打扰放行，同时仍可被显式 `Deny` 规则匹配拦截）；
  - **其他任何情况**（如 `write`/`edit`/`grep`/`find`/`ls` 传入 `artifact://`，或 `artifact://art_../secret` 等畸形 URI）：一律返回 `in_workspace: false, is_sensitive: true, resolved: false`，触发策略引擎 Fail-Closed 拒绝或高危拦截！

---

### 3.2 `crates/rpi-config`：`[context]` 配置节与硬安全上界

1. **彻底删除旧字段**：从 `DefaultsConfig`、`SessionDefaultsLayer`、`ResolvedSessionDefaults`、`merge_defaults` 中删除 `context_budget` 与 `auto_compact`；`ProviderEntryConfig.{context_window, max_tokens}` 升级为 `Option<u64>`。
2. **新增 `ContextSectionConfig` 与 `ResolvedContextConfig`**：
   - 同时挂载于 `HostConfigFile.context` 与 `ProjectConfigFile.context`（`#[serde(default)]` + `#[serde(deny_unknown_fields)]`）；
   - 在 `WorkspaceConfig::resolve` 中与 `[defaults]` 同步执行四层合并（`Untrusted` 工作区**整份跳过** `.rpi/config.toml`，绝不读取未信任仓库的上下文阈值）；
   - 加载期执行 `ContextSectionConfig::validate()` 硬门禁：
     - `tool_output_max_bytes`: `[1_024, 16 * 1024 * 1024]`（默认 `32_768`）；
     - `tool_output_max_lines`: `[16, 50_000]`（默认 `400`）；
     - `step_tool_output_max_bytes`: `[tool_output_max_bytes, 16 * 1024 * 1024]`（默认 `98_304`）；
     - `prune_trigger_ratio`、`compact_trigger_ratio`: `(0.10, 0.98)` 且必须满足 `prune_trigger_ratio < compact_trigger_ratio`（默认 `0.65 < 0.85`）；
     - 非法值直接在 `HostConfigFile::load` / `ProjectConfigFile::load` 返回 `ConfigError::Validation` 拒绝启动，杜绝运行期算术下溢或 OOM。

---

### 3.3 `crates/rpi-agent`：分段 `AgentContext` 与 `after_tool_batch` 汇合时序重构

#### 1. `AgentContext` / `AgentOptions` 直接切换分段结构
移除 `system_prompt: Option<String>` 及 `with_system_prompt` / `system_prompt()`，直接替换为：
```rust
// crates/rpi-agent/src/types.rs
#[derive(Debug, Clone, Default)]
pub struct AgentContext {
    pub(crate) system: Vec<rpi_ai::SystemBlock>,
    pub(crate) cache: rpi_ai::CacheHints,
    pub(crate) messages: Vec<AgentMessage>,
    pub(crate) tools: Vec<RegisteredTool>,
}
// 提供直观构建器：with_system(Vec<SystemBlock>), with_cache_hints(CacheHints), system(&self) -> &[SystemBlock], cache_hints(&self) -> &CacheHints
```

#### 2. `AgentHooks::after_tool_batch` 与 `loop.rs` 关键汇合时序修正

**源码时序缺陷修正**：现有 `crates/rpi-agent/src/loop.rs` 在 `drain_tools` 的 `tokio::select!` 分支中，每当单个工具 `FinishedTool` 从 `FuturesUnordered` 乱序弹出，就**立即**调用 `self.finish_tool(...)` 提交 `ExecutionFact::ToolResult { stage: ToolResultStage::Final }` 并广播 `ToolExecutionEnd`。若保持该时序，整批汇合前部分工具的 `Final` 结果早已落盘，无法再做单步 `96 KB` 按体积降序聚合折叠！

**清爽重构方案**（仅调整 `loop.rs` 的 `tools` / `drain_tools` ~30 行，保持四阶段状态机零膨胀）：

```mermaid
sequenceDiagram
    participant Loop as AgentLoopDriver (loop.rs)
    participant Tool as execute_tool (并发任务)
    participant Hooks as AgentHooks (rpi-harness)
    participant Sink as ExecutionSink (SessionOwner)

    Loop->>Tool: 并发/串行启动 N 个工具
    Tool->>Sink: commit(ToolStarted)
    Tool->>Tool: tool.execute() (内置 Stage A <= 32KB/400行 + 写 ArtifactStore)
    Tool->>Sink: commit(ToolResult { stage: Raw })
    Tool->>Hooks: after_tool_call() (Extension 后复核 Stage A)
    Tool-->>Loop: FinishedTool { index, result, error } (存入 results[index])
    Note over Loop: drain_tools 汇合完毕：整批 N 个工具全部就绪
    Loop->>Hooks: after_tool_batch(ToolBatchContext, Vec<AgentToolResult>)
    Note over Hooks: Stage B：单步总字节 > 96KB 时按体积降序折叠；<br/>提取 target_path & 首次发现子目录 AGENTS.md 冻结入 ArtifactStore
    Hooks-->>Loop: 收口后的 Vec<AgentToolResult>（长度必须等于 N）
    loop 按原始 calls[0..N] 调用顺序
        Loop->>Sink: commit(ToolResult { stage: Final })
        Loop->>Loop: emit(ToolExecutionEnd)
        Loop->>Sink: commit(Message(ToolResultMessage)) -> HistoryNode::ToolResult
    end
```

```rust
// crates/rpi-agent/src/hooks.rs
/// 整批工具执行完毕、按原始调用顺序汇合后的批次上下文。
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ToolBatchContext {
    /// 发起本批工具调用的助手消息。
    pub assistant: AssistantMessage,
    /// 与 `results` 下标 1:1 对应的已校验工具调用列表。
    pub calls: Vec<ToolCall>,
    /// 本批启动时的应用上下文快照。
    pub context: AgentContext,
}

pub trait AgentHooks: Send + Sync + std::fmt::Debug {
    // ... 既有钩子保持不变 ...

    /// 在单步全部工具（含被拦截/跳过的合成错误结果）汇合完成后、`ToolResultStage::Final`
    /// 与历史 `Message::ToolResult` 提交前调用，支持单步聚合预算收口。
    ///
    /// 返回的 `Vec<AgentToolResult>` 长度必须与 `context.calls.len()` 严格相等（不相等视作 `HookError`）。
    fn after_tool_batch(
        &self,
        _context: ToolBatchContext,
        results: Vec<AgentToolResult>,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentToolResult>, HookError>> {
        Box::pin(async move { Ok(results) })
    }
}
```
> **安全边界**：当批次中已发生 `AgentError`（如 `Subscriber` / `Commit` / `Hook` 致命错误）或 `cancellation.is_cancelled()` 时，跳过 `after_tool_batch`，直接按既有收集结果顺序结算配对，确保异常取消路径快速干净退出。

---

## 四、`rpi-harness` 核心重构与大瘦身设计（Phase 3）

`crates/rpi-harness` 是本次重构与瘦身的主战场。我们将散落在 8 个旧文件里的拼接、套壳、截断与字节压缩逻辑，一次性收敛为干净扁平的新架构。

### 4.1 模块树瘦身前后对照

```text
【重构前（散乱 + 历史妥协）】                 【重构后（扁平、单一真相源）】
crates/rpi-harness/src/                       crates/rpi-harness/src/
├── prompt.rs          (❌ 删除)              ├── context/
├── projection.rs      (❌ 删除)              │   ├── mod.rs     # ContextOptions, SessionContext, build_session_context, inspect_offline
├── compaction.rs      (❌ 删除)              │   ├── budget.rs  # WindowBudget(clamp), TokenEstimator, 双源锚定与 12 项拆解
├── tools/                                    │   ├── build.rs   # 4 块确定性构建、Schema 排序、压后 4 块受控水合、prefix_hash
│   ├── output.rs      (❌ 删除 /tmp 临时文件)│   └── govern.rs  # Layer 1(Stage A/B + AGENTS 发现) / Layer 2 Prune / Layer 3 Compact / Layer 4 Overflow
│   ├── files.rs       (✂️ 删 result 截断包装)├── tools/
│   └── {read,edit,write,bash,grep,find,ls}.rs│   ├── files.rs   # 仅保留 resolve + 16 MiB 有界 UTF-8 读取
│       (✂️ 全部删 max_output_bytes 参数)     │   ├── read.rs    # 原生支持工作区路径 + artifact://art_* 分页回读
├── session/                                  │   └── {edit,write,bash,grep,find,ls}.rs (纯执行器，零截断耦合)
│   ├── input.rs       (✂️ 删 "rpi.input" 信封)├── session/
│   ├── command.rs     (✂️ 删 Projection/Prompt)│   ├── input.rs   # 仅保留 Input 校验 + 图片 Artifact 存取 (~85 行)
│   └── owner.rs       (✂️ 步前冻结 & 异步压缩)│   ├── command.rs # Context / Prune / Compact 命令契约
├── policy.rs          (✂️ 删 plain_* & unique_ids)│   └── owner.rs   # 委托 context/*，非阻塞手动压缩，精确落盘 ToolResultNode 元数据
└── execution.rs       (✂️ 删旧字节与 3 次往返) ├── policy.rs      # 极简钩子编排：PrepareStep / Authorize / Stage B Batch / Overflow Retry
                                              └── execution.rs   # 精简 RunPort 与 ActiveRun::RunInputTracker
```

---

### 4.2 `src/context/` 四大模块核心结构与函数签名

#### 1. `context/mod.rs`：纯注入配置与同源构建总入口

```rust
// crates/rpi-harness/src/context/mod.rs
pub mod build;
pub mod budget;
pub mod govern;

use crate::SessionError;
use rpi_ai::{Context as AiContext, Model};
use rpi_protocol::{SessionContextView, ToolDeclaration};
use rpi_session::{ArtifactStore, FrozenEnvironment, LiveSessionOverlay, SessionState, StepContextSummary};

/// 注入 `WorkspaceOptions.context` 的纯内存上下文治理配置（零 TOML 依赖）。
#[derive(Debug, Clone, PartialEq)]
pub struct ContextOptions {
    pub prompt_caching: bool,
    pub provider_context_editing: bool,
    pub tool_output_max_bytes: usize,      // 默认 32_768 (32 KB)
    pub tool_output_max_lines: usize,      // 默认 400
    pub step_tool_output_max_bytes: usize, // 默认 98_304 (96 KB)
    pub auto_prune: bool,                  // 默认 true
    pub prune_trigger_ratio: f64,          // 默认 0.65
    pub prune_protect_recent_tokens: Option<u64>,
    pub prune_min_reclaim_tokens: Option<u64>,
    pub cache_ttl_seconds: u64,            // 默认 300
    pub auto_compact: bool,                // 默认 true
    pub compact_trigger_ratio: f64,        // 默认 0.85
    pub compact_keep_recent_tokens: Option<u64>,
    pub safety_reserve_tokens: Option<u64>,
}

impl Default for ContextOptions { /* 严格对齐 01-context-design.md 示例 6 默认值 */ }

/// 单次构建产出的同源三元组：送模请求、步级持久化摘要、控制面可观测视图。
#[derive(Debug, Clone)]
pub struct SessionContext {
    /// 已经过 `rpi_ai::transform_messages` 协议适配、可直接发给 `rpi_ai::Client` 的请求上下文。
    pub model_context: AiContext,
    /// 送模前冻结的步级摘要（随 `LogEvent::StepCompleted` 落盘）。
    pub step_summary: StepContextSummary,
    /// `GET /v1/sessions/{sessionId}/context` 直接返回的权威视图（零二次估算）。
    pub view: SessionContextView,
}

/// 构建输入源：在线活体直接借用内存 `FrozenEnvironment` 与目标 `Model`；
/// 离线未加载会话从 `latest_env.snapshot_artifact_id` 反序列化 `FrozenEnvironment` 并还原目标窗口信息。
pub struct BuildEnvironment<'a> {
    pub frozen: &'a FrozenEnvironment,
    pub target_model: &'a rpi_ai::transform::ResolvedModel,
    pub loaded: bool,
    pub options: &'a ContextOptions,
}

/// 全仓唯一上下文构建纯函数（在线送模、在线 `GET /context`、离线 `inspect_offline` 100% 共用）。
pub fn build_session_context(
    state: &SessionState,
    artifacts: &ArtifactStore,
    env: &BuildEnvironment<'_>,
) -> Result<SessionContext, SessionError>;

/// 面向未加载休眠会话的无锁离线观测入口（供 `rpi-server` 在 `spawn_blocking` 中调用）。
///
/// 不获取 `events.jsonl` 写锁、不读宿主工作区外部文件（所有 `AGENTS.md` 与工具表均取自 `artifacts/`）。
pub fn inspect_offline(
    state: &SessionState,
    artifacts: &ArtifactStore,
    options: &ContextOptions,
    fallback_model: Option<&Model>,
) -> Result<SessionContextView, SessionError>;
```

#### 2. `context/budget.rs`：自适应窗口公式与双源 Token 锚定

```rust
// crates/rpi-harness/src/context/budget.rs
use super::ContextOptions;
use rpi_protocol::{BudgetSource, ContextBreakdownView};
use rpi_session::{LastStepTelemetry, SessionState};

pub const IMAGE_TOKEN_BUCKET: u64 = 1_600;
pub const MESSAGE_ENVELOPE_TOKENS: u64 = 4;

/// 已知 `context_window` 模型计算出的自适应区间（未知窗口模型整体为 `None`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowBudget {
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub safety_reserve_tokens: u64,
    pub usable_input_tokens: u64,
    pub prune_at_tokens: u64,        // usable * prune_trigger_ratio (默认 65%)
    pub prune_target_tokens: u64,    // usable * 0.50 (15% 滞回停止线)
    pub prune_protect_tokens: u64,   // 显式覆盖 or (usable * 0.20).clamp(8_000, 40_000)
    pub prune_min_reclaim: u64,      // 显式覆盖 or (usable * 0.12).clamp(4_000, 20_000)
    pub compact_at_tokens: u64,      // usable * compact_trigger_ratio (默认 85%)
    pub compact_keep_tokens: u64,    // 显式覆盖 or (usable * 0.15).clamp(6_000, 24_000)
}

impl WindowBudget {
    #[must_use]
    pub fn compute(
        context_window: Option<u64>,
        max_output_tokens: Option<u64>,
        opts: &ContextOptions,
    ) -> Option<Self>;
}

/// 零外部词表依赖的确定性 UTF-8 Token 估算（CJK/全角 1.5 字符/token，其余 3.5 字符/token，向上取整）。
#[must_use]
pub fn estimate_text_tokens(text: &str) -> u64;

/// 校验 `state.last_step_telemetry()` 是否满足 4 项实测锚定不变量：
/// 1. `telemetry.usage.input_tokens` 为 `Some(measured)`；
/// 2. `telemetry.model_id == current_model_id` 且 `telemetry.context.prefix_hash == current_prefix_hash`；
/// 3. `telemetry.head_before` 是当前 `head` 的祖先（或 `None` 对应首步根祖先）；
/// 4. `telemetry.record_seq` 之后未发生新的 `ContextPruned`、`CompactionNode` 或 `BranchSelected`。
/// 满足则返回 `(measured + delta_tokens_after_head_before, BudgetSource::ProviderAnchored)`；
/// 否则返回 `(breakdown.total(), BudgetSource::Estimated)`。
#[must_use]
pub fn resolve_input_tokens(
    state: &SessionState,
    current_model_id: &str,
    current_prefix_hash: &str,
    breakdown: &ContextBreakdownView,
    per_node_estimated_tokens: &[(rpi_protocol::ItemId, u64)],
) -> (u64, BudgetSource);
```

#### 3. `context/build.rs`：4 块确定性拼装与缓存不变式

`build_session_context` 严格按以下 4 步单遍完成，绝不产生状态分叉：

1. **Block 1 · 静态 `Vec<SystemBlock>`**：
   - `SystemBlock[0]`（`Base`）：纯净 `rpi` 基础行为规范（**移除动态 `cwd.display()` 插值与已过时的 `"cwd is not a sandbox"` 文案**，引导模型从首条 `<environment_context>` 读取工作目录、权限与沙箱边界）；
   - `SystemBlock[1..=K]`（`AgentsMd`）：全局与祖先链每份 `InstructionEntry` 独立成块（`"# Project Instructions\n\n## Source: <path>\n<content>"`）；
   - `SystemBlock[last]`（`SkillsCatalog`，无 Skill 时则挂在最后一个非空 `SystemBlock` 上）：可用 Skill 名称、简介与路径列表；当 `prompt_caching == true` 时在最后一个 `SystemBlock` 标记 `cache_breakpoint = true`。
2. **Block 2 · 确定性 `Tools` 与 `prefix_hash`**：
   - 按 `(declaration.origin.origin_kind(), mcp_server_or_ext_name, declaration.name)` 严格排序；
   - 每个工具的 `parameters` 经 `rpi_ai::canonicalize_json_value` 递归排好字典序；
   - 对序列化后的 `(SystemBlocks, CanonicalTools)` 计算 SHA-256，生成 `"sha256:<16hex>"` 作为 `prefix_hash`。
3. **Block 3 & 4 · 活动分支消息投影与压后 4 块水合**：
   - 遍历 `state.tree().active_path()` 全路径节点以构建 `SessionContextView.nodes`：位于最新有效 `CompactionNode.retained_from` 之前的旧节点直接标记 `ContextNodeStatus::Compacted`（`tokens: 0`，不进入送模 `messages`）；
   - 若存在有效 `CompactionNode`：前置注入 ① `<compaction_checkpoint>` + ② `state.window_baseline_env()` 渲染的 `<environment_context>` + ③ 从祖先链 `DiscoveredInstruction.artifact_id` 读取并受 `4,096 tokens` 总预算约束的 `<nested_instructions>`；
   - 若无 `CompactionNode`：在首条 `User` 消息头部前置 `state.window_baseline_env()` 渲染的 `<environment_context>`；
   - 按序投影活跃节点：
     - `UserNode`：若 `env_delta.is_some()`，在文本前附带 `<environment_delta>`；外置 `StoredPart::Image` 从 `ArtifactStore` 读取二进制编码送模（计量按固定 `1,600 tokens`）；
     - `AssistantNode`：还原 `ModelOrigin`、文本、思考块与 `ToolCall`；
     - `ToolResultNode`：若命中 `state.effective_prunes()`，按 `PruneReason` 渲染单行可逆占位符（`Superseded` 指引 `read(path=...)`，`Aged`/`Manual` 指引 `read(path="artifact://art_*", offset=1, limit=200)`）；否则输出 `node.content` 并在首次发现子目录规范时附带 `<nested_instructions>`（同一有效窗口按规范化 `path` 去重，保证只注入一次）。
4. **目标协议转换与回填**：
   - 调用 `rpi_ai::transform_messages(&raw_messages, env.target_model)` 获取 `TransformedMessages { messages, report }`；
   - 根据 `report` 精确回填每个 `Assistant` 节点的 `thinking_status`（`Retained` vs `Stripped`）并扣除被剥离思考块的 Token，使 `breakdown`、`step_summary` 与最终送模 `AiContext` **100% 精确一致**。

#### 4. `context/govern.rs`：两阶段工具闸口与四层治理实现

##### （1）两阶段工具输出闸口与结构化元数据契约（`ToolOutputMeta`）
为彻底解决 `SessionOwner` 提交 `ToolResultNode` 时硬编码 `truncated: false, original_bytes: None, target_path: None` 的缺口，定义类型化内部元数据（存于 `AgentToolResult.details` 的保留命名空间 `"_rpi_meta"`，落盘前由 `SessionOwner` 解包填入 `ToolResultNode` 强类型字段并从用户可见 `details` 中剥离）：

```rust
// crates/rpi-harness/src/context/govern.rs
use rpi_protocol::ArtifactId;
use rpi_session::DiscoveredInstruction;
use serde::{Deserialize, Serialize};

/// 工具阶段 A -> 阶段 B -> SessionOwner 之间传递的强类型输出治理元数据。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ToolOutputMeta {
    pub truncated: bool,
    pub artifact_id: Option<ArtifactId>,
    pub original_bytes: Option<u64>,
    pub original_lines: Option<usize>,
    pub target_path: Option<String>,
    pub discovered_instructions: Vec<DiscoveredInstruction>,
}
```

- **阶段 A（`wrap_tool_for_stage_a`）**：
  - 在 `Session::build` 注册工具（涵盖 **Builtin + Extension + MCP** 全部 `RegisteredTool`）时统一包裹一层轻量执行器，并在 `SessionPolicy::after_tool_call`（Extension 钩子运行之后）二次幂等校验；
  - 因此在 `rpi-agent` 提交 `ToolResultStage::Raw`（写 `ToolSettledEvent`）**之前**，任何超过 `32 KB / 400 行` 的输出或非文本二进制载荷已被截断并原子写入 `ArtifactStore`（`read` 工作区文件不写冗余 `Artifact`），`events.jsonl` 永远不会被数 MB 原始日志撑爆！
- **阶段 B（`fold_step_tool_batch`）**：
  - 挂载于 `SessionPolicy::after_tool_batch`；
  - 汇总整批 `results` 的 `content.len()`：若超过 `step_tool_output_max_bytes`（`96 KB`），按当前字节数**降序**（同体积按调用下标升序）将 `> 4 KB` 条目依次折为「前 `2 KB` 完整行预览 + 回读指针」（尚未落盘的非 `read` 条目先写 `ArtifactStore`），直至总字节 `<= 96 KB`；
  - 同时按调用顺序提取规范化 `target_path`，对成功 `read`/`edit`/`write` 的工作区子目录扫描尚未在当前有效窗口出现过的 `AGENTS.md`，将其原文原子写入 `ArtifactStore` 并填入 `ToolOutputMeta.discovered_instructions`。

##### （2）Layer 2 / Layer 3 / Layer 4 核心状态机结构

```rust
// crates/rpi-harness/src/context/govern.rs

/// Layer 2 Prune 评估产物（零副作用纯计算 + 待写盘附件列表）。
pub(crate) struct PrunePlan {
    pub anchor_node_id: ItemId,
    pub trigger: ContextTrigger,
    /// 需要先原子落盘进 `ArtifactStore` 的陈旧非 `read` 节点原文 `(node_id, raw_content)`。
    pub pending_artifacts: Vec<(ItemId, String)>,
    pub targets: Vec<rpi_session::PruneTarget>,
    pub total_saved_tokens: u64,
}

/// Layer 3 Compact 切分与摘要计划（在 Run 任务或独立异步任务中执行 LLM 调用，不阻塞 Owner）。
pub(crate) struct CompactionPlan {
    pub trigger: ContextTrigger,
    pub is_split_run: bool,
    pub head_at_plan: ItemId,
    pub revision_at_plan: u64,
    pub summarized_through: ItemId,
    pub retained_from: ItemId,
    pub working_set: rpi_session::WorkingSet,
    pub previous_summary: Option<String>,
    pub tokens_before: u64,
    pub strategy: SummaryStrategy,
}

pub(crate) enum SummaryStrategy {
    /// 快路径：直接复用主会话 `System + Tools + Messages[..cutoff]` 热缓存前缀。
    CacheSafeFastPath { prefix_context: rpi_ai::Context },
    /// 慢路径：剥离 thinking、图片占位、>4KB 工具输出压至 2KB，超 60% 时分块滚动总结。
    PreShrunkSlowPath { chunks: Vec<Vec<rpi_ai::Message>> },
}

/// Layer 4 单次 Run 生命周期内的溢出抢救与防震荡熔断控制器。
#[derive(Debug, Default)]
pub(crate) struct OverflowController {
    /// 当前 Step 已执行的 `ContextOverflow` 步内抢救级别（0 = 未触发, 1 = 已强力 Prune, 2 = 已强制慢路径 Compact）。
    step_recovery_level: u8,
    /// 本次 Run 连续无效或失败的自动压缩计数（达到 2 即打开 `auto_compact_circuit_open`）。
    consecutive_ineffective_compacts: u8,
    pub auto_compact_circuit_open: bool,
}
```

---

### 4.3 三大历史技术债彻底拆除细节

#### 手术 1：彻底拆除 `"rpi.input"` 偷渡信封与全仓 `plain_*` 剥壳垫片

- **现状痛点**：`session/input.rs` 把每个用户输入塞进 `AgentMessage::Custom { kind: "rpi.input", data: InputEnvelope { ... } }` 送给 `rpi-agent`，导致 `policy.rs` 必须在每个 Hook 入口/出口反复调用 `plain_context`、`plain_step`、`plain_tool`、`plain_messages` 剥壳，一旦遗漏就会把内部信封暴露给 Extension 或报错。
- **清爽根治方案**：
  1. **删除** `InputEnvelope`、`DecodedInput`、`input_message`、`decode_input_envelope`、`plain_message`、`plain_messages` 以及 `policy.rs` 中的 `plain_context` / `plain_step` / `plain_tool`（**0 行保留**）。
  2. `submit()` 与 `enqueue()` 直接向 `rpi-agent` 投递最纯净的 `AgentMessage::Model(Message::User(UserMessage { content }))`！
  3. 在 `ActiveRun` 内维护一个仅 20 行的双队列跟踪器 `RunInputTracker`，严格镜像 `rpi-agent` 的出队优先级（首步 `Prompt` → `Steer` FIFO → `FollowUp` FIFO）：
     ```rust
     // crates/rpi-harness/src/execution.rs
     #[derive(Debug, Default)]
     pub(crate) struct RunInputTracker {
         high_priority: std::collections::VecDeque<String>, // Prompt & Steer input_ids
         follow_up: std::collections::VecDeque<String>,     // FollowUp input_ids
     }
     ```
  4. 当 `rpi-agent` 消费一条用户消息并回调 `CommitFact::Message(Message::User(_))` 时，`SessionOwner` 从 `active.input_tracker` 弹出对应的 `input_id`，直接在 `self.state().unconsumed_input(&input_id)` 中查出早已在 `RunAccepted` / `InputQueued` 落盘的 `StoredPart`（含图片 `ArtifactId`）与 `InputDelivery`，同时计算与上一次环境快照的 `EnvDelta`，直接生成强类型 `UserNode`！若是 Extension Hook 注入的合成 `Message::User`（队列为空），自然落盘为 `input_id: None, delivery: Prompt`。

#### 手术 2：7 个内置工具去 `max_output_bytes` 瘦身 + `read("artifact://...")` 原生闭环

1. **整文件删除 `crates/rpi-harness/src/tools/output.rs`**，从 `tools/mod.rs` 移除 `CapturedOutput` / `OutputCapture` 重导出，并将 `crates/rpi-harness/Cargo.toml` 中的 `tempfile` 移入 `[dev-dependencies]`。
2. **移除 7 个内置工具构造器中的 `max_output_bytes`**：
   - `EditTool::new(cwd)`、`WriteTool::new(cwd)`、`GrepTool::new(cwd)`、`FindTool::new(cwd)`、`LsTool::new(cwd)`、`BashTool::new(cwd, timeout)`；
   - `files.rs` 删除 `files::result()`，仅保留 `resolve()` 与 `16 MiB` 有界读取 `read()`；
   - `bash.rs` 用一个 30 行的纯内存有界缓冲 `BoundedStream`（硬上限 `16 MiB`，超限停止追加并标记 `stream_capped = true`，零 `/tmp` 文件 I/O）替代旧 `OutputCapture`，流式 `on_update` 实时推送保持不变；所有 `32 KB / 400 行` 的头尾截断与 `ArtifactStore` 外置统一交给 Stage A 出口完成！
3. **`ReadTool` 与 `permissions::Resource` 原生打通 `artifact://art_*`**：
   - `ReadTool::new(cwd: PathBuf, artifacts: ArtifactStore)`：
     - 当 `params.path.starts_with("artifact://")` 时，解析 `ArtifactId`（非法即返回 `ToolError`），通过 `spawn_blocking` 调用当前会话 `artifacts.read_lines(&artifact_id, offset, limit)`：
       - 若为二进制附件（`StoreError::NonTextArtifact`），返回清晰提示告知模型该附件为非文本媒体；
       - 若为文本附件，按与工作区文件一致的行号与 `[showing lines X-Y of TOTAL; continue with offset Z]` 格式返回分页内容！
   - `crates/rpi-harness/src/permissions/resource.rs`：在 `Resource::resolve` 中同步识别 `builtin && call.name == "read" && rpi_policy::is_valid_artifact_uri(path)`，直接返回 `Resource { target: None, scope: ApprovalScope::Path { path: path.to_owned() }, inside: true, readable: true, resolved: true }`，与 `rpi-policy` 双重一致。

#### 手术 3：`SessionOwner` / `SessionPolicy` 单步准备收口、修 `head_before` 与非阻塞手动压缩

1. **收敛配置字段**：删除 `WorkspaceOptions.{max_output_bytes, context_budget, auto_compact}`，统一替换为 `pub context: ContextOptions`。
2. **首次创建 / 切模型 / 切权限时自动冻结 `EnvironmentSnapshot`**：
   - `SessionOwner` 在会话初始化（`Draft` 态仅缓存在 `SessionLog` 内存零触盘，首次实质写入时随 `Header` 一并原子落盘）以及空闲切换模型/工具集变更时，将 `(base_system_prompt, instructions, skills, canonical_tools)` 写入 `ArtifactStore::write_json` 取得 `art_*`，并提交 `LogEvent::EnvironmentSnapshot`；
   - 运行中途切换权限模式（`Shift+Tab` / `PATCH /permissions`）或观测到 Git 分支变化时，不改写 `EnvironmentSnapshot`，而是在下一条 `UserNode` 记入 `EnvDelta`。
3. **步前单次准备取代 3 次跨通道往返 + 修复 `head_before` 时序**：
   - 删除 `execution.rs` 中的 `ContextSnapshot`、`CompactionCandidate`、`model_messages_bytes` 以及 `Request::{Context, Configure, Compact}`；
   - 替换为干净的步前治理与构建通道：
     1. `Request::PrepareStep { run_id, step_index, force_overflow_level: Option<u8>, reply }`：
        - `SessionOwner` 在同一原子临界区内评估 Layer 2 Prune（满足门禁则直接落盘 `LogEvent::ContextPruned` 并广播 `context.pruned`）；
        - 若需触发 Layer 3 Compact（自动超 85% 硬线或 Layer 4 第 2 级恢复），返回 `PrepareStepOutcome::NeedCompaction(Box<CompactionPlan>)` 交由 `ActiveRun` 任务异步调用总结模型，完成后经 `Request::CommitCompaction` 校验 `revision` 并落盘 `CompactionNode`（同时广播 `ItemCompleted(Item::Compaction)`）；
        - 最终调用 `build_session_context` 生成 `SessionContext`，**在此时刻（送模前！）将 `(self.state().tree().head().cloned(), compiled.step_summary)` 存入 `active.prepared_step`**，向 `ActiveRun` 返回 `PrepareStepOutcome::Ready(AgentContext)`；
     2. 当该步推理与工具批次结束触发 `commit_step_completed` 时，直接 `active.prepared_step.take()` 取出真实的步前 `head_before` 与 `StepContextSummary` 写入 `LogEvent::StepCompleted`！
4. **非阻塞手动 `POST /compact`**：
   - `Session` 增加 `compacting: Option<CancellationToken>`（`status()` 在 `compacting.is_some()` 时同样拒绝并发 `Submit` / `Checkout` / `Prune` / `Compact` 返回 `409 session_busy`，但 `GET /context`、`GET /tree`、`GET /items` 等只读命令零阻塞立即响应！）；
   - 当 `Command::Compact` 未提供现成 `summary` 时，`SessionOwner` 构造 `CompactionPlan`，派生受 `compacting` token 管控的独立总结 future，通过内部结果通道回投 `SessionOwner::serve` 的 `tokio::select!` 完成 `CompactionNode` 校验落盘与 `oneshot` 应答；会话关闭时自动触发 `compacting.cancel()` 干净退出。

---

## 五、控制面、SDK 与双前端瘦身收口（Phase 4）

### 5.1 `rpi-server` 与 `rpi-client` 对称暴露

1. **`crates/rpi-server`**：
   - `ServerConfig` 删除 `default_context_budget` 与 `default_auto_compact`，替换为 `pub default_context: rpi_harness::ContextOptions`（`bootstrap.rs` 从 `WorkspaceConfig` 解析的 `ResolvedContextConfig` 直接转换注入）；
   - `ServerCore` 新增两个核心方法并挂载到 `http/routes/sessions.rs` 与 `http/openapi.rs`：
     - `GET /v1/sessions/{sessionId}/context` → `ServerCore::get_session_context(&self, session_id: &SessionId) -> Result<SessionContextView, ServerError>`：
       - **已加载会话**：直调 `handle.context_view().await`；
       - **未加载持久化会话**：不启动 `SessionOwner`、不抢 `.jsonl` 写锁，在 `spawn_blocking` 中调用 `store.read_state(&id)` + `store.artifacts(&id)` + `rpi_harness::context::inspect_offline(...)`，产出与在线态 100% 同构的 `SessionContextView`！
     - `POST /v1/sessions/{sessionId}/prune` → `ServerCore::prune_session(&self, session_id: &SessionId, req: PruneSessionRequest) -> Result<PruneSessionResponse, ServerError>`（未加载会话自动按需加载或提示，忙时返回 `409 session_busy`）。
2. **`crates/rpi-client`**：
   - `Client` / `LocalClient` / `HttpClient` 对称新增：
     - `pub async fn get_session_context(&self, session_id: &SessionId) -> Result<SessionContextView, ClientError>`
     - `pub async fn prune_session(&self, session_id: &SessionId, req: PruneSessionRequest) -> Result<PruneSessionResponse, ClientError>`
   - 新增集成契约测试验证 `LocalClient`、TCP `HttpClient` 与 Unix Socket `HttpClient` 在 `/context`、`/prune`、`context.pruned` 事件与 `ErrorCode::ContextOverflow` 上 100% 语义等价。

### 5.2 `apps/rpi-cli`：清理死代码与 TUI 斜杠命令升级

1. **清理 `apps/rpi-cli/src/command.rs` 死字段**：删除 `Outcome::{Started, Steering, Queued, Cancelled, Compacted}` 上全部 `#[allow(dead_code)]` 与无消费字段。
2. **TUI 斜杠命令清爽升级**：
   - 新增 `/context`：拉取 `client.get_session_context(&session_id)`，紧凑展示窗口水位条、缓存命中率、12 项分组占比与当前被截断/剪枝节点统计；
   - 新增 `/prune [protect_recent_tokens]`：触发零 LLM 历史工具输出清理，底栏静默回显回收 Token 数；
   - **升级 `/compact`**：移除旧版“强制手写 `<ITEM_ID> <SUMMARY>`”的反人类签名，改为：
     - `/compact`：一键使用默认策略自动选切分点并由模型生成 5 节锚定摘要；
     - `/compact <focus_instructions...>`（或 `/compact --keep <item_id> [instructions...]`）：携带用户重点保留指示执行自动压缩。

### 5.3 `apps/rpi-desktop`：删除 ~1,100 行前端双轨估算代码

1. 重新运行 `./apps/rpi-desktop/scripts/gen-protocol.sh` 从 OpenAPI 3.1 自动派生 `SessionContextView`、`PruneSessionResponse` 与 `context.pruned` TypeScript 强类型（零手写协议类型）。
2. **`apps/rpi-desktop/ui/src/analytics/contextMetrics.ts`（现 1,418 行 → 目标 ~250 行）大瘦身**：
   - **彻底删除**：`CJK_REGEX`、`estimateTextTokens`、`estimateContentPartsTokens`、前端手拼 System/Tools 提示词体积猜测、前端模拟历史节点折叠等全部双轨估算逻辑；
   - **保留并简化**：仅保留颜色常量（`CATEGORY_COLORS`）、紧凑数字/百分比/时长格式化函数（`formatCompactTokens` 等），以及将后端 `GET /v1/sessions/{sessionId}/context` 返回的 `SessionContextView` 直接映射为 UI 图表 ViewModel 的纯投影函数；
   - Store 在收到 `step.completed`、`context.pruned`、`item.completed`（`compaction`）、切换分支或切换模型事件时按需刷新 `SessionContextView`，前后端数字从此 **100% 零误差同源**。

---

## 六、四阶段实施计划与验收门禁（Execution Plan）

实施阶段严格采用 `Leader + Subagent` 协同工作流，每完成一个 Phase 必须通过该阶段的编译、单测与**旧符号零残留审计**后再推进下一阶段。

### Phase 1：协议契约、`rpi-ai` 缓存/转换与 `rpi-session` 状态补强
- **改动范围**：`crates/rpi-protocol`、`crates/rpi-ai`、`crates/rpi-session`（同步适配受 `Context` / `Model` 签名变更影响的最小编译调用点）。
- **核心交付**：
  1. `rpi-protocol` 上线 `src/context.rs`、`ErrorCode::ContextOverflow`、`ServerEventPayload::ContextPruned`，删除 `CreateSessionRequest.{context_budget, auto_compact}`；
  2. `rpi-ai` 完成 `Vec<SystemBlock>` + `CacheHints`、`canonicalize_json_value`、`TransformedMessages`（含跨步 `call_id` 去重）、`StreamErrorKind::ContextOverflow`，修复 `anthropic.rs` `usage.input_tokens` 累加 Bug；
  3. `rpi-session` 完成 `DiscoveredInstruction.artifact_id`、`ModelWindowSnapshot.context_window: Option<u64>`、`window_baseline_env()` + `LastStepTelemetry` 替换 `last_step_usage`。
- **Phase 1 验收标准**：
  - `rg "system_prompt" crates/rpi-ai` 零命中；`rg "last_step_usage" crates/rpi-session` 零命中；
  - 新增单测覆盖：Anthropic 3 断点与缺缓存字段 `input_tokens` 求和、OpenAI `prompt_cache_key`、JSON Schema 乱序键规范化字节一致性、跨步重复 `call_id` 重映射、跨分支 `checkout` 与切模型下的 `window_baseline_env` 不变性、`fork` 携带双快照与子目录规范附件。

### Phase 2：`rpi-policy` 安全回读、`rpi-config` `[context]` 与 `rpi-agent` 批次钩子
- **改动范围**：`crates/rpi-policy`、`crates/rpi-config`、`crates/rpi-agent`。
- **核心交付**：
  1. `rpi-policy` 落地 `is_valid_artifact_uri`，仅对 `read` 放行合法会话内 `artifact://art_*`，其余 Fail-Closed；
  2. `rpi-config` 新增 `[context]` 四层合并与安全上界校验，彻底删除 `context_budget` / `auto_compact` 旧配置字段；
  3. `rpi-agent` 切换 `Vec<SystemBlock>` + `CacheHints`，重构 `loop.rs` 工具汇合时序并上线 `AgentHooks::after_tool_batch`。
- **Phase 2 验收标准**：
  - `rg "context_budget" crates/rpi-config crates/rpi-protocol` 零命中；
  - 红队单测验证 `write("artifact://art_0001")`、`grep("artifact://art_0001")`、`read("artifact://art_../etc/passwd")`、`read("artifact://")` 全部 Fail-Closed；
  - `rpi-agent` 状态机测试验证并行工具乱序完成时，`ToolResultStage::Raw` 实时提交、`after_tool_batch` 在整批汇合后触发、`ToolResultStage::Final` 与 `ToolExecutionEnd` 严格按原始调用顺序发出。

### Phase 3：`rpi-harness` 上下文引擎重写与历史包袱大清理
- **改动范围**：`crates/rpi-harness`。
- **核心交付**：
  1. 落地 `src/context/{mod,build,budget,govern}.rs` 与 `ReadTool` 的 `artifact://art_*` 分页回读；
  2. **整文件删除** `prompt.rs`、`projection.rs`、`compaction.rs`、`tools/output.rs`（`tempfile` 迁入 `dev-dependencies`）；
  3. **彻底拆除** `"rpi.input"` 信封、`plain_*` 剥壳函数、`unique_history_ids`、7 个内置工具的 `max_output_bytes` 参数与旧字节预算请求；
  4. `SessionOwner` 接通 `EnvironmentSnapshot` / `UserNode.env_delta`、步前冻结 `head_before` + `StepContextSummary`、完整回填 `ToolResultNode` 治理字段，以及非阻塞可取消的手动 `/compact`。
- **Phase 3 验收标准**：
  - `prompt.rs`、`projection.rs`、`compaction.rs`、`tools/output.rs` 物理不存在；`rg "rpi\.input|plain_message|unique_history_ids|rpi-output-" crates/rpi-harness` **零命中**；
  - 集成测试全绿：单条 `32 KB / 400 行` 头尾截断 + `read("artifact://...")` 回读、单步并行 5 工具超 `96 KB` 按体积降序折叠、子目录 `AGENTS.md` 首次发现冻结与同窗口去重、Layer 2 `Superseded`/`Aged` 批量 Prune 至 50% 目标线与 `checkout` 自动失效、Layer 3 Cache-Safe 快路径 + `Split-Run` 双段 5 节摘要 + 压后 4 块水合、Layer 4 未知窗口两级溢出抢救（不耗 `max_steps`）与连续 2 次无效压缩硬熔断。

### Phase 4：控制面、SDK、双前端瘦身与全量门禁收官
- **改动范围**：`crates/rpi-server`、`crates/rpi-client`、`apps/rpi-cli`、`apps/rpi-desktop`、`docs/`。
- **核心交付**：
  1. `rpi-server` & `rpi-client` 上线在线/离线同源 `GET /context`、`POST /prune` 与 `context.pruned` 事件广播；
  2. `apps/rpi-cli` 清理 `command.rs` 死代码，上线 `/context`、`/prune` 与自动总结版 `/compact`；
  3. `apps/rpi-desktop` 刷新 OpenAPI 生成类型，瘦身 `contextMetrics.ts` 删除全部前端正则 Token 估算；
  4. 清理过时过程稿（如 `docs/permission-approval/plans/`），将最终定稿契约同步收敛至 `docs/architecture.md`、`docs/api.md` 与相关 crate `README.md`。
- **全量收官门禁（与 `.github/workflows/rust.yml` 完全一致）**：
  ```sh
  cargo run -p rpi-cli --locked -- serve openapi --out /tmp/rpi-openapi.json
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
  cargo test --workspace --all-features --locked
  cargo test -p rpi-agent --example agent --locked
  RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features --locked
  ```
