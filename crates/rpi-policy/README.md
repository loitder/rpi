# rpi-policy

零 UI 依赖的纯 Rust 权限策略、审批编排、OS 沙箱、可编程 Hook、AI 安全分类器（Guardian）与审计诊断内核，服务于 `rpi-harness`、`rpi-server`、`rpi-client` 与 `rpi-cli`。

完整设计与分期方案见 [权限与审批体系技术方案](../../docs/permission-approval/README.md)。

## 核心模块

| 模块 | 职责 |
| :--- | :--- |
| `model` | 统一领域模型：`PermissionMode`（6 模式单调收紧）、`SandboxMode`、`PolicyDecision`、`RiskLevel`、`ConfigTier`、`WorkspaceTrust`、`ServerTrust`、`McpAnnotations`、`ToolAction`、`EvaluationResult`、`DecisionTrace` |
| `config` | 5 级 TOML（`version = 1`）配置发现与编译、Workspace Trust 门禁、Managed 治理锁控、`policy.local.toml` 原子写回与本地信任存储 |
| `normalizer` | 祖先优先防软链路径规范化与敏感路径清单；有界递归下降 POSIX/Bash AST 解析（复合命令、重定向合成写、包装器剥离、危险 Flag、`Ambiguous` 降级） |
| `engine` | 无状态确定性 4 步求值器（`Deny` 硬红线 → `(tier_rank, priority, Ask > Allow)` 竞争 → Mode × Action 回退矩阵 → 沙箱低打扰联动）与 `RuleSuggester`（含高危命令禁止宽泛持久化黑名单） |
| `broker` | `ApprovalBroker` 并发队列与队首 Just-in-Time 重求值、`SessionRuleStore`、`ToolGuard`、`HeadlessTransport`、`AcpApprovalAdapter`、`SdkApprovalTransport`（`CanUseToolCallback`）、`SubagentPolicyScope` 单调收紧 |
| `sandbox` | `SandboxProfile` 编译器与敏感环境变量脱敏、macOS Seatbelt（`sandbox-exec`）后端、Linux `bwrap`/Landlock 探测与组装、`SandboxViolationClassifier` 与 `SandboxExecutor` 单次动态扩权 |
| `hooks` | `PreToolUse` / `PermissionRequest` 本地命令与 HTTP Webhook 执行器（超时强杀、字节上限、Fail-Closed、`ModifyInput` 强制重规范化与重求值） |
| `guardian` | `Auto` 模式 `SafetyClassifier` 异步接口、上下文隔离防注入 Prompt、严格 JSON Schema 解析、`HeuristicSafetyClassifier` 与置信度/超时/疑似注入护栏 |
| `audit` | 线性时间凭据脱敏（`redact_secrets`）、异步非阻塞 JSONL 审计日志（1:1 关联 `tool_call_id`）、遮蔽规则冲突检测与 `/permissions` 诊断视图 |
| `error` | 按 `rpi-rust-style` 集中管理的全部错误类型（`PolicyConfigError`、`NormalizeError`、`BrokerError`、`TransportError`、`PersistError`、`SandboxError`、`HookError`、`ClassifierError`、`AuditError`） |

## 离线诊断 CLI

```sh
# 模拟单次工具/Shell 调用并查看完整 DecisionTrace
cargo run -p rpi-cli -- policy check --cmd "git status && rm -rf /" --trust

# 检查 5 级合并配置、Managed 锁控与被高优先级遮蔽的冲突告警
cargo run -p rpi-cli -- policy inspect --trust
```

## 安全不变量

1. **Fail-Closed**：Shell 解析异常、Hook 超时崩溃、分类器不可用或无审批通道时永不静默放行。
2. **Deny 至上**：任意有效层级的 `Deny` 优先于 `Allow`、`PreToolUse` 返回的 allow 与 `BypassPermissions`。
3. **Managed 不可突破**：系统级 Managed 层的 `Deny` 与治理锁控（`disable_bypass_mode`、`disable_auto_mode`、`allow_managed_hooks_only`）不可被下层配置或 CLI 覆盖。
4. **Workspace Trust 门禁**：未信任工作区内 `.rpi/policy.toml` 的 `allow`、放宽配置与 Hook 不会自动生效。
5. **权限单调递减**：Subagent 严格受限于父级交集，后台子代理强制 `DontAsk`。
6. **Hints ≠ Permissions**：未受信 MCP Server 的 `readOnlyHint` 不可作为免审放行依据。
