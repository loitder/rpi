# Plan 01：Phase 1 — 策略内核与安全规范化层（Foundation & Policy Engine）

- **所属阶段**：Phase 1 / 5
- **前置依赖**：无
- **预估周期**：1–2 周
- **目标状态**：独立可测试、无 UI 依赖、无网络/沙箱依赖的纯策略决策内核 + 离线 `policy check` 诊断 CLI
- **关联总设计**：[01-technical-design.md](../01-technical-design.md)

---

## 1. 阶段目标与范围边界

### In-Scope（本期交付）
1. 权限与策略核心领域模型（`PermissionMode`、`PolicyDecision`、`ToolAction`、`ConfigTier`、`Rule`、`EvaluationResult`、`DecisionTrace`）。
2. `policy-config`：5 级配置发现与加载（Managed / CLI / ProjectLocal / ProjectShared / UserGlobal / BuiltIn）、TOML Schema 校验、Workspace Trust 过滤与 Managed 不可覆盖锁控。
3. `action-normalizer`：
   - 路径规范化（`~` 展开、父目录 `realpath` 防软链逃逸、工作区边界组件级判断、内置敏感路径表）。
   - Shell AST 解析器（复合命令拆解、重定向合成 `FileWrite`、包装器剥离、危险 Flag 识别、`Ambiguous` 降级）。
   - NetworkFetch / McpCall 基础动作结构化封装。
4. `policy-engine`：无状态纯函数裁决引擎（`Deny > Ask > Allow`、Tier + Priority 排序、Mode 过滤、默认回退矩阵、复合命令最严聚合）。
5. 离线诊断工具：`policy check` 子命令，支持输入任意 Tool Call 并打印命中层级、规则 ID、子命令拆解及完整 `DecisionTrace`。
6. Phase 1 专属红队安全回归测试套件。

### Out-of-Scope（留待后续 Phase）
- 交互式审批弹窗与并发队列（Phase 2）
- 会话临时规则与审批后自动写回 `policy.local.toml`（Phase 2）
- Subagent 权限交集与后台无头集成（Phase 2）
- OS 级沙箱执行（Phase 3）
- Hook / AI Classifier（Phase 4 / 5）

---

## 2. 核心接口契约

```text
// 1. 配置快照与 Workspace Trust
trait PolicyConfigLoader {
    fn load(workspace_root: &Path, cli_overrides: &CliPolicyArgs, trust_state: WorkspaceTrust) -> Result<PolicySnapshot, PolicyConfigError>;
}

// 2. 动作规范化器
trait ActionNormalizer {
    fn normalize(tool_name: &str, raw_args: &JsonValue, ctx: &NormalizeContext) -> ToolAction;
}

// 3. 纯策略求值引擎（无 IO、确定性、易于属性测试）
trait PolicyEngine {
    fn evaluate(snapshot: &PolicySnapshot, req: &PolicyEvalInput) -> EvaluationResult;
}

struct PolicyEvalInput {
    action: ToolAction,
    mode: PermissionMode,
    sandbox_mode: SandboxMode,
    session_rules: &[CompiledRule], // Phase 1 默认空，为 Phase 2 预留
}
```

---

## 3. 可执行任务拆解（Task Breakdown）

### T1.1 领域模型与错误类型定义
- [ ] 定义 `PermissionMode`、`SandboxMode`、`PolicyDecision`、`RiskLevel`、`ConfigTier` 枚举与序列化格式。
- [ ] 定义 `ToolAction`（`FileRead` / `FileWrite` / `ShellExec` / `NetworkFetch` / `McpCall` / `GenericTool`）与 `EvaluationResult` / `DecisionTrace`。
- [ ] 定义独立结构化错误类型（配置语法错误、Schema 校验失败、非法正则/Glob、路径解析异常等），确保每类错误含可读定位信息。

### T1.2 多级配置加载与 Workspace Trust（`policy-config`）
- [ ] 实现 5 级配置文件路径解析（区分 macOS/Linux 系统级 Managed 路径、用户主目录、仓库共享与本地目录）。
- [ ] 实现 TOML 配置解析与 Schema 版本校验（`version = 1`），使用 RE2/无回溯正则引擎或安全 `regex` 库杜绝 ReDoS。
- [ ] 实现 **Workspace Trust 门禁过滤**：`trust_state == Untrusted` 时，剔除 `ProjectShared` 层的所有 `allow` 规则、模式放宽项及未来 Hook 段落，仅保留 `deny`/`ask` 并在 Trace 中记录原因。
- [ ] 实现 Managed 治理字段校验（`disable_bypass_mode`、`disable_auto_mode`、`allow_managed_hooks_only`）。
- [ ] 实现规则预编译（将 Glob、RE2 正则、Token 前缀编译为不可变 `PolicySnapshot`）。

### T1.3 路径安全规范化器（`action-normalizer::path`）
- [ ] 实现 `~` 与环境变量展开、相对路径基于工具 `cwd` 拼接。
- [ ] 实现**兼容新建文件的 `realpath` 解析**：向上查找最近存在祖先目录做 `canonicalize` 后拼接尾部。
- [ ] 实现路径组件级工作区归属判断（防御 `/repo` 误匹配 `/repo-other`）。
- [ ] 内置敏感路径保护清单（`.git/hooks/**`, `.git/config`, `.env*`, `~/.ssh/**`, `~/.aws/**`, `~/.gnupg/**`, `~/.kube/**`, `*.pem`, `*.key` 等）。

### T1.4 Shell AST 解析与防绕过（`action-normalizer::shell`）
- [ ] 集成成熟 Shell AST 解析器（POSIX/Bash 语法），解析失败统一产出 `ParseStatus::Ambiguous`。
- [ ] 实现递归遍历提取器：提取管道、逻辑连接、顺序、命令替换 `$(...)`/反引号、进程替换与控制流块内全部子命令。
- [ ] 实现重定向提取器：将 `>`, `>>`, `>|`, `&>`, `2>` 的目标路径转化为合成 `ToolAction::FileWrite`。
- [ ] 实现包装器剥离：`env`/`time`/`nice`/`timeout`/`nohup` 透传剥离；`sh -c`/`bash -c`/`zsh -c` 静态字面量递归解析、动态变量标记 `Ambiguous`；`eval`/`source`/`xargs` 标记 `Ambiguous`。
- [ ] 实现内置危险 Flag 检测表（`git -c`/`--exec-path`、`find -exec`/`-delete`、`tar --checkpoint-action`、`sed -i`、`awk` 等）。
- [ ] 实现 Token 级 `command_prefix` 匹配器（严格按解析后的 `argv` 数组比对，而非裸字符串前缀）。

### T1.5 策略求值引擎（`policy-engine`）
- [ ] 实现确定性 4 步裁决：Managed Deny → 全量显式 Deny → `(tier_rank DESC, priority DESC)` 竞争（同级 `ask > allow`）→ Mode × Action 默认回退矩阵。
- [ ] 实现 `ShellExec` 聚合裁决：所有子命令与合成写文件取 `max_severity(Deny > Ask > Allow)`，`Ambiguous` 结果上限封顶为 `Ask`。
- [ ] 完整填充 `DecisionTrace`（候选命中规则列表、最终胜出规则、被忽略的未信任仓库规则、子命令拆分明细）。

### T1.6 离线诊断 CLI（`policy check`）
- [ ] 实现 `policy check` 命令行入口：支持 `--mode`、`--sandbox`、`--trust/--untrusted`、`--tool`、`--args`、`--cmd`、`--json` 输出。
- [ ] 支持加载指定自定义规则文件 `--rules <path>` 进行 dry-run 回归验证。

---

## 4. 专项测试与红队验证清单

- [ ] **配置优先级测试**：验证 Managed `deny` 覆盖 Local/CLI `allow` 与 `BypassPermissions`；同层同优先级 `ask` 覆盖 `allow`。
- [ ] **仓库投毒测试**：`Untrusted` 状态下，`ProjectShared` 里的 `allow: ["*"]` 无效，但 `deny` 依然生效。
- [ ] **路径穿越测试**：`src/../../.env`、工作区内指向 `~/.ssh/id_rsa` 的软链、指向工作区外目录的父目录软链新建文件、前缀相似目录 `/repo-evil/a.txt` 均被正确识别。
- [ ] **Shell 绕过红队集**：
  - `git status && rm -rf /`
  - `git diff $(cat ~/.ssh/id_rsa)`
  - `ls > .git/hooks/pre-commit`
  - `env FOO=1 bash -c "rm -rf ."`
  - `bash -c "$DYNAMIC_CMD"`
  - `git -c core.pager='sh -c id' log`
  - `find . -name '*.rs' -exec rm {} \;`
- [ ] **性能与健壮性**：畸形超长 Shell 字符串、深度嵌套 `$(...)` 不会栈溢出或 ReDoS，稳定降级 `Ambiguous`。

---

## 5. Exit Criteria（阶段验收标准）

1. `policy-config`、`action-normalizer`、`policy-engine` 全部为纯库模块，零 UI 依赖，所有单测与红队用例 100% 通过。
2. 研发可通过 `policy check` 对任意 Shell 命令、文件操作、MCP 调用做离线 dry-run 诊断并查看完整 `DecisionTrace`。
3. 6 条核心安全不变量中属于策略层的 4 条（Fail-Closed、Deny 至上、Managed 不可突破、Workspace Trust）均有自动化回归测试兜底。
