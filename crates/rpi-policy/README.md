# rpi-policy

零 UI / 零 TOML 依赖的纯内存 Rust 权限策略、路径/Shell AST 安全规范化、OS 沙箱与脱敏诊断内核，服务于 `rpi-config`、`rpi-harness`、`rpi-server`、`rpi-client` 与 `rpi-cli`。

## 核心模块

| 模块 | 职责 |
| :--- | :--- |
| `model` | 统一领域模型：3 档 `PermissionMode`（`read_only` / `auto` / `full_access`）、`SandboxMode`、`PolicyDecision`、`RiskLevel`、`ConfigTier`、`WorkspaceTrust`、`ServerTrust`、`McpAnnotations`、`ToolAction`、`EvaluationResult`、`DecisionTrace` |
| `config` | 纯内存策略 Schema（`PolicyFile`、`PermissionsSection`、`SandboxConfig`、`RuleConfig`）与多层 `PolicySnapshot::from_layers` 预编译（不读写磁盘或解析 TOML；文件发现、持久化与 Trust 存储统一在 `rpi-config`） |
| `normalizer` | 祖先优先防软链路径规范化、敏感路径清单与会话内只读 `artifact://art_*` URI 校验（`is_valid_artifact_uri`，非 `read` 或非法格式 Fail-Closed）；有界递归下降 POSIX/Bash AST 解析（复合命令、重定向合成写、包装器剥离、危险 Flag、`Ambiguous` 降级） |
| `engine` | 无状态确定性求值器（`Deny` 硬红线 → `(tier_rank, priority, Ask > Allow)` 竞争 → Mode × Action 回退矩阵 → 沙箱低打扰联动）与 `RuleSuggester`（含高危命令禁止宽泛持久化黑名单） |
| `sandbox` | `SandboxProfile` 编译器与敏感环境变量脱敏、macOS Seatbelt（`sandbox-exec`）后端、Linux `bwrap` 探测与组装、`SandboxViolation` 分类 |
| `session_store` & `risk` | 会话内动态授权规则库与 UI 风险徽章推导 |
| `audit` | 线性时间凭据脱敏（`redact_secrets`）、遮蔽规则冲突检测与 `/permissions` 诊断视图 |
| `error` | 集中管理的全部错误类型（`PolicyConfigError`、`NormalizeError`、`SandboxError`） |

## 离线诊断 CLI

```sh
# 统一查看已加载的 config.toml 层级、脱敏生效配置、沙箱可用性与被遮蔽规则冲突
cargo run -p rpi-cli -- doctor --trust

# 模拟单次工具/Shell 调用并查看完整 DecisionTrace
cargo run -p rpi-cli -- doctor check --cmd "git status && rm -rf /" --trust
```

## 安全不变量

1. **Fail-Closed**：Shell 解析异常或无审批通道时永不静默放行。
2. **Deny 至上**：任意有效层级的 `Deny` 优先于 `Allow` 与 `full_access`。
3. **Workspace Trust 门禁**：未信任工作区直接整份跳过 `.rpi/config.toml`。
4. **Hints ≠ Permissions**：未受信 MCP Server 的 `readOnlyHint` 不可作为免审放行依据。
